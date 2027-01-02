//! Streaming PBF reads. Decoded blocks live only for the duration of a callback.
use anyhow::{Context, Result, ensure};
use osmpbf::{Blob, BlobDecode, BlobReader, ByteOffset, Error, PrimitiveBlock};
use rayon::prelude::*;
use std::{
    io::{Read, Seek},
    ops::RangeInclusive,
    path::Path,
};

fn data(blob: &Blob) -> Result<Option<PrimitiveBlock>, Error> {
    Ok(match blob.decode()? {
        BlobDecode::OsmData(block) => Some(block),
        _ => None,
    })
}

/// Visit a complete extract in file order. Graph construction requires a supported
/// header and rejects unrelated blocks after it.
pub fn ordered(
    input: impl Read + Send,
    mut visit: impl FnMut(&PrimitiveBlock) -> Result<()>,
) -> Result<()> {
    let mut blobs = BlobReader::new(input);
    let first = blobs.next().context("missing PBF header")??;
    let header = first.to_headerblock()?;
    for feature in header.required_features() {
        ensure!(
            matches!(
                feature.as_str(),
                "OsmSchema-V0.6" | "DenseNodes" | "LocationsOnWays" | "Sort.Type_then_ID"
            ),
            "unsupported PBF feature {feature}"
        );
    }
    for blob in blobs {
        let blob = blob?;
        let Some(block) = data(&blob)? else {
            anyhow::bail!("expected OSMData block")
        };
        visit(&block)?;
    }
    Ok(())
}

/// Geographic bounds advertised by the source, if present.
pub fn header_bounds(path: &Path) -> Result<Option<[f64; 4]>, Error> {
    for blob in BlobReader::from_path(path)? {
        if let BlobDecode::OsmHeader(header) = blob?.decode()? {
            return Ok(header.bbox().map(|b| [b.left, b.bottom, b.right, b.top]));
        }
    }
    Ok(None)
}

/// Process independent blocks concurrently. Results have no guaranteed order.
/// The caller controls buffering and page-cache advice on the input stream.
///
/// Reads the blocks that start at the offsets in `range`, which must begin at a block. `visit`
/// gets each with its offset.
pub fn parallel<R: Send>(
    reader: impl Read + Seek + Send,
    range: RangeInclusive<u64>,
    progress: impl Fn(u64) + Sync,
    visit: impl Fn(u64, &PrimitiveBlock) -> R + Sync,
) -> Result<Vec<R>, Error> {
    let mut blobs = BlobReader::new_seekable(reader)?;
    blobs.seek(ByteOffset(*range.start()))?;
    let offset = |blob: &Blob| blob.offset().map_or(0, |offset| offset.0);
    blobs
        .take_while(|blob| blob.as_ref().map_or(true, |b| offset(b) <= *range.end()))
        .par_bridge()
        .filter_map(|blob| {
            let result = blob.and_then(|blob| {
                let offset = offset(&blob);
                progress(offset);
                Ok(data(&blob)?.map(|block| (offset, block)))
            });
            result
                .transpose()
                .map(|block| block.map(|(offset, block)| visit(offset, &block)))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    const PBF: &[u8] = include_bytes!("../../reroute-cli/tests/fixtures/streets.osm.pbf");

    #[test]
    fn readers_agree_on_blocks() {
        // The fixture's only block twice, with blocks without elements around them.
        let data = PBF.windows(7).position(|w| w == b"OSMData").unwrap() - 6;
        let (header, data) = PBF.split_at(data);
        let empty = b"\0\0\0\x0b\x0a\x07OSMData\x18\x04\x0a\x02\x0a\0";
        let file = [header, empty, data, empty, data, empty].concat();

        let mut ordered_counts = Vec::new();
        ordered(&file[..], |block| {
            ordered_counts.push(block.elements().count());
            Ok(())
        })
        .unwrap();
        assert!(ordered_counts[1] > 0);
        assert_eq!(ordered_counts, [0, ordered_counts[1]].repeat(3)[..5]);
        let read = |range| {
            let visit = |offset, block: &PrimitiveBlock| (offset, block.elements().count());
            let mut blocks = parallel(Cursor::new(&file), range, |_| {}, visit).unwrap();
            blocks.sort_unstable();
            blocks
        };
        let blocks = read(0..=u64::MAX);
        let counts: Vec<_> = blocks.iter().map(|b| b.1).collect();
        assert_eq!(counts, ordered_counts);
        for (i, first) in blocks.iter().enumerate() {
            for (j, last) in blocks.iter().enumerate().skip(i) {
                assert_eq!(read(first.0..=last.0), blocks[i..=j]);
            }
        }
    }

    #[test]
    fn incomplete_input_fails() {
        assert!(ordered(&[][..], |_| Ok(())).is_err());
        let truncated = &PBF[..PBF.len() - 1];
        assert!(ordered(truncated, |_| Ok(())).is_err());
        assert!(parallel(Cursor::new(truncated), 0..=u64::MAX, |_| {}, |_, _| ()).is_err());
    }
}
