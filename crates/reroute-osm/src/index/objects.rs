//! Immutable companion to the reverse index. Each compressed page shares a PBF
//! block's ID ranges, so the existing directory also locates packed objects.
use super::{Block, Index, Span, append, number, pack, unpack, varint};
use crate::{Key, Keys, Kind, Object, key, owned};
use anyhow::{Context, Result, ensure};
use flate2::{Compression, read::DeflateDecoder, write::DeflateEncoder};
use osmpbf::BlobReader;
use rayon::prelude::*;
use sha2::{Digest, Sha256};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::Path;
use tempfile::NamedTempFile;

const MAGIC: &[u8; 8] = b"RROSM002";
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

fn encode(bytes: &[u8]) -> Result<Vec<u8>> {
    let block = BlobReader::new(bytes)
        .next()
        .context("missing block")??
        .to_primitiveblock()?;
    // Group coordinate and reference deltas separately so repeated ID and tag
    // patterns stay adjacent even when the geometry is noisy.
    let mut geometry = Vec::new();
    let mut raw = Vec::new();
    let (mut id, mut lat, mut lon, mut node) = (0, 0, 0, 0);
    for e in block.elements() {
        let k = key(&e);
        let o = owned(&e)?;
        delta(pack(k)?, &mut id, &mut raw);
        varint(o.version.map_or(0, |v| u64::from(v as u32) + 1), &mut raw);
        match k.0 {
            Kind::Node => {
                delta(i64::from(o.lat), &mut lat, &mut geometry);
                delta(i64::from(o.lon), &mut lon, &mut geometry);
                if let Some([a, b]) = o.precise_lat_lon {
                    raw.push(1);
                    varint(a as u64, &mut raw);
                    varint(b as u64, &mut raw);
                } else {
                    raw.push(0);
                }
            }
            Kind::Way => {
                varint(o.refs.len() as u64, &mut raw);
                for n in o.refs {
                    delta(n, &mut node, &mut geometry);
                }
            }
            Kind::Relation => {
                varint(o.members.len() as u64, &mut raw);
                for (role, kind, member) in o.members {
                    string(&role, &mut raw);
                    string(&kind, &mut raw);
                    varint(member as u64, &mut raw);
                }
            }
        }
        varint(o.tags.len() as u64, &mut raw);
        for (k, v) in o.tags {
            string(&k, &mut raw);
            string(&v, &mut raw);
        }
        ensure!(
            (raw.len() + geometry.len() + 4) as u64 <= PAGE_LIMIT,
            "oversized object page"
        );
    }
    let mut out = DeflateEncoder::new(Vec::new(), Compression::new(4));
    out.write_all(&(raw.len() as u32).to_le_bytes())?;
    out.write_all(&raw)?;
    out.write_all(&geometry)?;
    Ok(out.finish()?)
}

pub(super) fn select(bytes: &[u8], keys: &Keys) -> Result<Vec<(Key, Object)>> {
    let mut raw = Vec::new();
    DeflateDecoder::new(bytes)
        .take(PAGE_LIMIT + 1)
        .read_to_end(&mut raw)?;
    ensure!(raw.len() as u64 <= PAGE_LIMIT, "oversized object page");
    let (len, rest) = raw.split_at_checked(4).context("short object page")?;
    let (mut buf, mut geometry) = rest
        .split_at_checked(u32::from_le_bytes(len.try_into()?) as usize)
        .context("short object data")?;
    let mut result = Vec::new();
    let (mut id, mut lat, mut lon, mut node) = (0, 0, 0, 0);
    while !buf.is_empty() {
        let k = unpack(advance(&mut buf, &mut id)?);
        let wanted = keys.contains(&k);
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

impl Index {
    /// Convert a verified base to compressed object pages, retaining the existing index.
    pub fn pack_objects(pbf: &Path, index: &Path, target: &Path) -> Result<u64> {
        let mut idx = Self::open(pbf, index)?;
        ensure!(!idx.packed(), "expected original PBF");
        let parent = target
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        let mut tmp = NamedTempFile::new_in(parent)?;
        let out = tmp.as_file_mut();
        out.write_all(MAGIC)?;
        let mut directory = idx.dir.source.as_bytes().to_vec();
        let bounds = crate::pbf::header_bounds(pbf)?;
        directory.extend_from_slice(&serde_json::to_vec(&bounds.map(|b| b.map(f64::to_bits)))?);
        let mut digest = Sha256::new();
        let header = idx
            .dir
            .blocks
            .first()
            .map_or(idx.dir.bytes, |b| b.span.offset);
        idx.base.rewind()?;
        std::io::copy(&mut (&mut idx.base).take(header), &mut digest)?;
        for batch in idx.dir.blocks.chunks(32) {
            let mut input = Vec::new();
            for block in batch {
                let bytes = block.span.read(&mut idx.base)?;
                digest.update(&bytes);
                input.push(bytes);
            }
            let pages: Vec<_> = input.into_par_iter().map(|bytes| encode(&bytes)).collect();
            for page in pages {
                let span = append(out, &page?)?;
                directory.extend_from_slice(&u32::try_from(span.len)?.to_le_bytes());
                directory.extend_from_slice(&span.crc.to_le_bytes());
            }
        }
        ensure!(
            format!("{:x}", digest.finalize()) == idx.dir.source,
            "source checksum mismatch"
        );
        let footer = append(out, &directory)?;
        out.write_all(&footer.len.to_le_bytes())?;
        out.write_all(&footer.crc.to_le_bytes())?;
        out.sync_all()?;
        let size = out.metadata()?.len();
        tmp.persist_noclobber(target)?;
        File::open(parent)?.sync_all()?;
        Ok(size)
    }
}

#[derive(Debug)]
pub(super) struct Header {
    pub(super) bounds: Option<[f64; 4]>,
}

pub(super) fn open(file: &mut File, source: &str, blocks: &mut [Block]) -> Result<Option<Header>> {
    let mut magic = [0; 8];
    file.read_exact(&mut magic)?;
    if &magic != MAGIC {
        return Ok(None);
    }
    let end = file.seek(SeekFrom::End(-12))?;
    let mut trailer = [0; 12];
    file.read_exact(&mut trailer)?;
    let len = u64::from_le_bytes(trailer[..8].try_into()?);
    ensure!(
        (blocks.len() as u64 * 8 + 68..=blocks.len() as u64 * 8 + 512).contains(&len),
        "invalid object directory"
    );
    let footer = Span {
        offset: end.checked_sub(len).context("short object file")?,
        len,
        crc: u32::from_le_bytes(trailer[8..].try_into()?),
    };
    let dir = footer.read(file)?;
    let meta = dir
        .strip_prefix(source.as_bytes())
        .context("object store and index have different sources")?;
    let n = meta
        .len()
        .checked_sub(blocks.len() * 8)
        .context("missing object offsets")?;
    let (bounds, rows) = meta.split_at(n);
    let mut offset = 8;
    for (block, row) in blocks.iter_mut().zip(rows.as_chunks::<8>().0) {
        let len = u64::from(u32::from_le_bytes(row[..4].try_into()?));
        ensure!(len <= PAGE_LIMIT * 2, "oversized compressed page");
        block.span = Span {
            offset,
            len,
            crc: u32::from_le_bytes(row[4..].try_into()?),
        };
        offset += len;
    }
    ensure!(offset == footer.offset, "invalid object offsets");
    let bits: Option<[u64; 4]> = serde_json::from_slice(bounds)?;
    Ok(Some(Header {
        bounds: bits.map(|b| b.map(f64::from_bits)),
    }))
}
