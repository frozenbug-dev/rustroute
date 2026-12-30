//! Immutable companion to the reverse index. Preserve PBF block boundaries for
//! scans, but compress smaller ID ranges independently for sparse updates.
mod pages;
use super::{Index, append, number, pack, unpack, varint};
use crate::{Key, Keys, Kind, Object, key, owned};
use anyhow::{Context, Result, ensure};
use flate2::read::DeflateDecoder;
use osmpbf::BlobReader;
use pages::{Encoded, MAGIC};
pub(super) use pages::{Header, open};
use rayon::prelude::*;
use sha2::{Digest, Sha256};
use std::fs::File;
use std::io::{Read, Seek, Write};
use std::path::Path;
use tempfile::NamedTempFile;

const PAGE_LIMIT: u64 = 128 << 20;

fn delta(value: i64, last: &mut i64, buf: &mut Vec<u8>) {
    let d = value.wrapping_sub(*last);
    varint(((d << 1) ^ (d >> 63)) as u64, buf);
    *last = value;
}
fn advance(buf: &mut &[u8], last: &mut i64) -> Result<i64> {
    let n = number(buf)?;
    *last = last.wrapping_add(((n >> 1) as i64) ^ -((n & 1) as i64));
    Ok(*last)
}
fn string(s: &str, buf: &mut Vec<u8>) {
    varint(s.len() as u64, buf);
    buf.extend_from_slice(s.as_bytes());
}
fn take<'a>(buf: &mut &'a [u8]) -> Result<&'a str> {
    let n = usize::try_from(number(buf)?)?;
    let (s, tail) = buf.split_at_checked(n).context("short object string")?;
    *buf = tail;
    Ok(std::str::from_utf8(s)?)
}

fn encode(bytes: &[u8]) -> Result<Encoded> {
    let block = BlobReader::new(bytes)
        .next()
        .context("missing block")??
        .to_primitiveblock()?;
    encode_block(&block)
}

#[derive(Debug, Default)]
struct Encoder {
    raw: Vec<u8>,
    geometry: Vec<u8>,
    id: i64,
    lat: i64,
    lon: i64,
    node: i64,
}

impl Encoder {
    fn push(&mut self, k: Key, o: &Object) -> Result<()> {
        let raw = &mut self.raw;
        let geometry = &mut self.geometry;
        delta(pack(k)?, &mut self.id, raw);
        varint(o.version.map_or(0, |v| u64::from(v as u32) + 1), raw);
        match k.0 {
            Kind::Node => {
                delta(i64::from(o.lat), &mut self.lat, geometry);
                delta(i64::from(o.lon), &mut self.lon, geometry);
                if let Some([a, b]) = o.precise_lat_lon {
                    raw.push(1);
                    varint(a as u64, raw);
                    varint(b as u64, raw);
                } else {
                    raw.push(0);
                }
            }
            Kind::Way => {
                varint(o.refs.len() as u64, raw);
                for &n in &o.refs {
                    delta(n, &mut self.node, geometry);
                }
            }
            Kind::Relation => {
                varint(o.members.len() as u64, raw);
                for (role, kind, member) in &o.members {
                    string(role, raw);
                    string(kind, raw);
                    varint(*member as u64, raw);
                }
            }
        }
        varint(o.tags.len() as u64, raw);
        for (k, v) in &o.tags {
            string(k, raw);
            string(v, raw);
        }
        Ok(())
    }

    fn len(&self) -> usize {
        4 + self.raw.len() + self.geometry.len()
    }

    fn write(&self, out: &mut impl Write) -> Result<()> {
        out.write_all(&(self.raw.len() as u32).to_le_bytes())?;
        out.write_all(&self.raw)?;
        out.write_all(&self.geometry)?;
        Ok(())
    }
}

fn encode_block(block: &osmpbf::PrimitiveBlock) -> Result<Encoded> {
    Encoded::from_rows(block.elements().map(|e| Ok((key(&e), owned(&e)?))))
}

pub(super) fn inflate(bytes: &[u8]) -> Result<Vec<u8>> {
    let mut raw = Vec::new();
    DeflateDecoder::new(bytes)
        .take(PAGE_LIMIT + 1)
        .read_to_end(&mut raw)?;
    ensure!(raw.len() as u64 <= PAGE_LIMIT, "oversized object page");
    Ok(raw)
}

pub(super) fn select_raw(raw: &[u8], keys: Option<&Keys>) -> Result<Vec<(Key, Object)>> {
    let (len, rest) = raw.split_at_checked(4).context("short object page")?;
    let (mut buf, mut geometry) = rest
        .split_at_checked(u32::from_le_bytes(len.try_into()?) as usize)
        .context("short object data")?;
    let mut result = Vec::new();
    // Most parts contain thousands of increasing IDs and just a few hits.
    // Re-seek if a block is unsorted. Duplicate IDs must still be emitted.
    let mut previous = None;
    let mut requested = None;
    let (mut id, mut lat, mut lon, mut node) = (0, 0, 0, 0);
    while !buf.is_empty() {
        let k = unpack(advance(&mut buf, &mut id)?);
        let wanted = keys.is_none_or(|keys| {
            if previous.is_none_or(|p| k <= p) {
                requested = Some(keys.range(k..).peekable());
            }
            previous = Some(k);
            let it = requested.as_mut().expect("range starts with first object");
            while it.next_if(|&&key| key < k).is_some() {}
            it.peek().is_some_and(|&&key| key == k)
        });
        let mut o = Object {
            version: number(&mut buf)?.checked_sub(1).map(|v| v as i32),
            ..Object::default()
        };
        match k.0 {
            Kind::Node => {
                o.lat = i32::try_from(advance(&mut geometry, &mut lat)?)?;
                o.lon = i32::try_from(advance(&mut geometry, &mut lon)?)?;
                if number(&mut buf)? != 0 {
                    o.precise_lat_lon = Some([number(&mut buf)? as i64, number(&mut buf)? as i64]);
                }
            }
            Kind::Way => {
                for _ in 0..number(&mut buf)? {
                    let n = advance(&mut geometry, &mut node)?;
                    if wanted {
                        o.refs.push(n);
                    }
                }
            }
            Kind::Relation => {
                for _ in 0..number(&mut buf)? {
                    let role = take(&mut buf)?;
                    let kind = take(&mut buf)?;
                    let member = number(&mut buf)? as i64;
                    if wanted {
                        o.members.push((role.to_owned(), kind.to_owned(), member));
                    }
                }
            }
        }
        for _ in 0..number(&mut buf)? {
            let name = take(&mut buf)?;
            let value = take(&mut buf)?;
            if wanted {
                o.tags.insert(name.to_owned(), value.to_owned());
            }
        }
        if wanted {
            result.push((k, o));
        }
    }
    ensure!(geometry.is_empty(), "trailing geometry");
    Ok(result)
}

pub(super) struct Writer {
    file: File,
    rows: Vec<u8>,
    pub(super) bounds: Option<[f64; 4]>,
    pending: Vec<osmpbf::PrimitiveBlock>,
}

impl Writer {
    pub(super) fn new(mut file: File) -> Result<Self> {
        file.write_all(MAGIC)?;
        Ok(Self {
            file,
            rows: Vec::new(),
            bounds: None,
            pending: Vec::new(),
        })
    }
    pub(super) fn push(&mut self, block: osmpbf::PrimitiveBlock) -> Result<()> {
        self.pending.push(block);
        if self.pending.len() >= 8 {
            self.flush()?;
        }
        Ok(())
    }
    fn flush(&mut self) -> Result<()> {
        let pages: Vec<_> = self.pending.par_iter().map(encode_block).collect();
        self.pending.clear();
        for page in pages {
            self.append(&page?)?;
        }
        Ok(())
    }
    fn append(&mut self, page: &Encoded) -> Result<()> {
        let span = append(&mut self.file, &page.bytes)?;
        self.rows
            .extend_from_slice(&u32::try_from(span.len)?.to_le_bytes());
        self.rows.extend_from_slice(&span.crc.to_le_bytes());
        page.directory(&mut self.rows)?;
        Ok(())
    }
    pub(super) fn finish(mut self, source: &str) -> Result<u64> {
        self.flush()?;
        let mut directory = source.as_bytes().to_vec();
        let bounds = serde_json::to_vec(&self.bounds.map(|b| b.map(f64::to_bits)))?;
        directory.extend_from_slice(&u16::try_from(bounds.len())?.to_le_bytes());
        directory.extend_from_slice(&bounds);
        directory.extend_from_slice(&self.rows);
        let footer = append(&mut self.file, &directory)?;
        self.file.write_all(&footer.len.to_le_bytes())?;
        self.file.write_all(&footer.crc.to_le_bytes())?;
        self.file.sync_all()?;
        Ok(self.file.metadata()?.len())
    }
}

impl Index {
    /// Stream packed pages in source order. Decode a bounded batch in parallel and
    /// skip entire pages outside the requested kinds (especially the tile way pass).
    pub fn scan_objects<R: Send>(
        &mut self,
        kinds: &[Kind],
        map: impl Fn(u64, Vec<(Key, Object)>) -> Result<R> + Sync,
        mut visit: impl FnMut(R) -> Result<()>,
    ) -> Result<()> {
        let header = self.packed.as_ref().context("expected packed objects")?;
        let mut blocks = self.dir.blocks.iter().filter(|b| {
            kinds.iter().any(|&kind| {
                let (lo, hi) = b.ranges[kind as usize];
                lo <= hi
            })
        });
        loop {
            let input = blocks
                .by_ref()
                .take(16)
                .map(|b| Ok((&b.span, b.span.read(&mut self.base)?)))
                .collect::<Result<Vec<_>>>()?;
            if input.is_empty() {
                return Ok(());
            }
            let output: Vec<_> = input
                .into_par_iter()
                .map(|(span, bytes)| map(span.offset + span.len, header.decode(span, &bytes)?))
                .collect();
            for page in output {
                visit(page?)?;
            }
        }
    }
    /// Pack a PBF or repack an immutable object source, retaining its existing index.
    pub fn pack_objects(pbf: &Path, index: &Path, target: &Path) -> Result<u64> {
        let mut idx = Self::open(pbf, index)?;

        let parent = target
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        let tmp = NamedTempFile::new_in(parent)?;
        let mut writer = Writer::new(tmp.as_file().try_clone()?)?;
        if let Some(header) = &idx.packed {
            writer.bounds = header.bounds;
            for batch in idx.dir.blocks.chunks(8) {
                let input = batch
                    .iter()
                    .map(|b| Ok((&b.span, b.span.read(&mut idx.base)?)))
                    .collect::<Result<Vec<_>>>()?;
                let output: Vec<_> = input
                    .into_par_iter()
                    .map(|(span, bytes)| {
                        Encoded::from_rows(header.decode(span, &bytes)?.into_iter().map(Ok))
                    })
                    .collect();
                for page in output {
                    writer.append(&page?)?;
                }
            }
        } else {
            idx.pack_pbf(pbf, &mut writer)?;
        }
        let size = writer.finish(idx.source())?;
        tmp.persist_noclobber(target)?;
        File::open(parent)?.sync_all()?;
        Ok(size)
    }

    fn pack_pbf(&mut self, pbf: &Path, writer: &mut Writer) -> Result<()> {
        writer.bounds = crate::pbf::header_bounds(pbf)?;
        let mut digest = Sha256::new();
        let header = self
            .dir
            .blocks
            .first()
            .map_or(self.dir.bytes, |b| b.span.offset);
        self.base.rewind()?;
        std::io::copy(&mut (&mut self.base).take(header), &mut digest)?;
        for batch in self.dir.blocks.chunks(32) {
            let mut input = Vec::new();
            for block in batch {
                let bytes = block.span.read(&mut self.base)?;
                digest.update(&bytes);
                input.push(bytes);
            }
            let pages: Vec<_> = input.into_par_iter().map(|bytes| encode(&bytes)).collect();
            for page in pages {
                writer.append(&page?)?;
            }
        }
        ensure!(
            format!("{:x}", digest.finalize()) == self.dir.source,
            "source checksum mismatch"
        );
        Ok(())
    }
}

/// Keep only selected base rows once the much larger pages leave the decoded
/// cache. Old and new snapshots can share them because overlays are resolved
/// before this lookup. Each row is a self-contained, uncompressed object page.
#[derive(Debug, Default)]
pub(super) struct Records(super::cache::Cache<{ 16 << 20 }, { 1 << 18 }>);

impl Records {
    pub(super) fn get(&self, key: Key) -> Result<Option<Object>> {
        let Some(row) = pack(key).ok().and_then(|id| self.0.get(id)) else {
            return Ok(None);
        };
        let (_, object) = select_raw(row, None)?
            .pop()
            .context("missing cached object")?;
        Ok(Some(object))
    }

    pub(super) fn insert(&mut self, key: Key, object: &Object) -> Result<()> {
        let mut row = Encoder::default();
        row.push(key, object)?;
        if let Some(mut space) = self.0.insert(pack(key)?, row.len()) {
            row.write(&mut space)?;
        }
        Ok(())
    }
}

#[test]
fn sparse_selection_keeps_duplicates_and_unsorted_objects_in_source_order() -> Result<()> {
    let n = Kind::Node;
    let w = Kind::Way;
    let keys = Keys::from([(n, 2), (n, 5), (w, 2)]);
    let mut encoder = Encoder::default();
    for key in [
        (n, 1),
        (n, 2),
        (n, 3),
        (n, 5),
        (n, 5),
        (w, 2),
        (w, 1),
        (n, 2),
    ] {
        encoder.push(key, &Object::default())?;
    }
    let mut bytes = Vec::new();
    encoder.write(&mut bytes)?;
    let expected: Vec<_> = select_raw(&bytes, None)?
        .into_iter()
        .filter(|(k, _)| keys.contains(k))
        .collect();
    assert_eq!(select_raw(&bytes, Some(&keys))?, expected);
    Ok(())
}
