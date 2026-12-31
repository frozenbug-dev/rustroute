//! Streaming PBF reads. Decoded blocks live only for the duration of a callback.
use anyhow::{Context, Result, ensure};
use osmpbf::{Blob, BlobDecode, BlobReader, Error, PrimitiveBlock};
use rayon::prelude::*;
use std::{
    io::{Read, Seek},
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
pub fn parallel<R: Send>(
    reader: impl Read + Seek + Send,
    progress: impl Fn(u64) + Sync,
    visit: impl Fn(&PrimitiveBlock) -> R + Sync,
) -> Result<Vec<R>, Error> {
    BlobReader::new_seekable(reader)?
        .par_bridge()
        .filter_map(|blob| {
            let result = blob.and_then(|blob| {
                if let Some(offset) = blob.offset() {
                    progress(offset.0);
                }
                data(&blob)
            });
            result.transpose().map(|block| block.map(|b| visit(&b)))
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
        let mut ordered_counts = Vec::new();
        ordered(PBF, |block| {
            ordered_counts.push(block.elements().count());
            Ok(())
        })
        .unwrap();
        assert_ne!(ordered_counts.len(), 0);
        let mut counts =
            parallel(Cursor::new(PBF), |_| {}, |block| block.elements().count()).unwrap();
        counts.sort_unstable();
        ordered_counts.sort_unstable();
        assert_eq!(counts, ordered_counts);
    }

    #[test]
    fn incomplete_input_fails() {
        assert!(ordered(&[][..], |_| Ok(())).is_err());
        let truncated = &PBF[..PBF.len() - 1];
        assert!(ordered(truncated, |_| Ok(())).is_err());
        assert!(parallel(Cursor::new(truncated), |_| {}, |_| ()).is_err());
    }
}
