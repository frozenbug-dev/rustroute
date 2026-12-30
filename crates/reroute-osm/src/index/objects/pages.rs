//! Version 3 keeps the full block CRC for scans. Its checksummed directory
//! also records each compressed part's ID range, end offset and CRC.
use super::{Encoder, PAGE_LIMIT, inflate, select_raw};
use crate::index::{Block, Span, pack, unpack};
use crate::{Key, Keys, Object};
use anyhow::{Context, Result, ensure};
use flate2::{Compression, write::DeflateEncoder};
use std::collections::BTreeMap;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};

pub(super) const MAGIC: &[u8; 8] = b"RROSM003";
const LEGACY: &[u8; 8] = b"RROSM002";
/// Uncompressed bytes per independently readable range, except for the
/// final object, which is always kept whole.
const TARGET: usize = 128 << 10;
const PART_BYTES: usize = 24;

#[derive(Debug)]
struct Part {
    first: i64,
    last: i64,
    end: u32,
    crc: u32,
}

#[derive(Default)]
pub(super) struct Encoded {
    pub(super) bytes: Vec<u8>,
    parts: Vec<Part>,
}

impl Encoded {
    pub(super) fn from_rows(rows: impl Iterator<Item = Result<(Key, Object)>>) -> Result<Self> {
        let mut out = Self::default();
        let mut page = Encoder::default();
        let mut bounds = None;
        let mut total = 0;
        for row in rows {
            let (key, object) = row?;
            let (lo, hi) = bounds.get_or_insert((key, key));
            *lo = (*lo).min(key);
            *hi = (*hi).max(key);
            page.push(key, &object)?;
            ensure!(
                total + page.len() as u64 <= PAGE_LIMIT,
                "oversized object page"
            );
            if page.len() >= TARGET {
                total += page.len() as u64;
                out.push(&page, bounds.take())?;
                page = Encoder::default();
            }
        }
        if bounds.is_some() || out.parts.is_empty() {
            out.push(&page, bounds)?;
        }
        Ok(out)
    }

    fn push(&mut self, page: &Encoder, bounds: Option<(Key, Key)>) -> Result<()> {
        let start = self.bytes.len();
        let mut writer = DeflateEncoder::new(&mut self.bytes, Compression::new(4));
        page.write(&mut writer)?;
        writer.finish()?;
        if let Some((lo, hi)) = bounds {
            self.parts.push(Part {
                first: pack(lo)?,
                last: pack(hi)?,
                end: u32::try_from(self.bytes.len())?,
                crc: crc32fast::hash(&self.bytes[start..]),
            });
        }
        Ok(())
    }

    pub(super) fn directory(&self, out: &mut Vec<u8>) -> Result<()> {
        // A whole block already has bounds and a checksum.
        let parts = if self.parts.len() > 1 {
            self.parts.as_slice()
        } else {
            &[]
        };
        out.extend_from_slice(&u16::try_from(parts.len())?.to_le_bytes());
        for p in parts {
            out.extend_from_slice(&p.first.to_le_bytes());
            out.extend_from_slice(&p.last.to_le_bytes());
            out.extend_from_slice(&p.end.to_le_bytes());
            out.extend_from_slice(&p.crc.to_le_bytes());
        }
        Ok(())
    }
}

#[derive(Debug)]
pub(in crate::index) struct Header {
    pub(in crate::index) bounds: Option<[f64; 4]>,
    split: BTreeMap<u64, Box<[Part]>>,
}

impl Header {
    pub(in crate::index) fn matching<'a>(
        header: Option<&'a Self>,
        span: &'a Span,
        keys: &'a Keys,
    ) -> impl Iterator<Item = Span> + 'a {
        let parts = header.and_then(|h| h.split.get(&span.offset));
        let whole = parts.is_none().then(|| span.clone());
        let mut start = 0;
        whole
            .into_iter()
            .chain(parts.into_iter().flatten().filter_map(move |part| {
                let offset = std::mem::replace(&mut start, part.end);
                keys.range(unpack(part.first)..=unpack(part.last))
                    .next()
                    .map(|_| Span {
                        offset: span.offset + u64::from(offset),
                        len: u64::from(part.end - offset),
                        crc: part.crc,
                    })
            }))
    }

    pub(in crate::index) fn verify_parts(&self, span: &Span, bytes: &[u8]) -> Result<()> {
        if let Some(parts) = self.split.get(&span.offset) {
            let mut start = 0;
            for part in parts {
                let end = part.end as usize;
                ensure!(
                    crc32fast::hash(&bytes[start..end]) == part.crc,
                    "damaged object part at {}",
                    span.offset + start as u64
                );
                start = end;
            }
        }
        Ok(())
    }

    pub(super) fn decode(&self, span: &Span, bytes: &[u8]) -> Result<Vec<(Key, Object)>> {
        let Some(parts) = self.split.get(&span.offset) else {
            return select_raw(&inflate(bytes)?, None);
        };
        let mut start = 0;
        let mut rows = Vec::new();
        let mut total = 0;
        for part in parts {
            let end = part.end as usize;
            let raw = inflate(&bytes[start..end])?;
            total += raw.len() as u64;
            ensure!(total <= PAGE_LIMIT, "oversized object page");
            rows.extend(select_raw(&raw, None)?);
            start = end;
        }
        Ok(rows)
    }
}

fn take<const N: usize>(data: &mut &[u8]) -> Result<[u8; N]> {
    let (b, rest) = data.split_first_chunk().context("short object directory")?;
    *data = rest;
    Ok(*b)
}

fn parts(data: &mut &[u8], len: u64, count: usize) -> Result<Box<[Part]>> {
    ensure!(
        count > 1
            && count <= (PAGE_LIMIT as usize / TARGET) + 1
            && data.len() >= count * PART_BYTES,
        "invalid object part count"
    );
    let mut previous = 0;
    let mut result = Vec::with_capacity(count);
    for _ in 0..count {
        let first = i64::from_le_bytes(take(data)?);
        let last = i64::from_le_bytes(take(data)?);
        let end = u32::from_le_bytes(take(data)?);
        let crc = u32::from_le_bytes(take(data)?);
        ensure!(
            pack(unpack(first))? == first
                && pack(unpack(last))? == last
                && unpack(first) <= unpack(last)
                && end > previous
                && u64::from(end) <= len,
            "invalid object part"
        );
        previous = end;
        result.push(Part {
            first,
            last,
            end,
            crc,
        });
    }
    ensure!(u64::from(previous) == len, "missing object part");
    Ok(result.into_boxed_slice())
}

pub(in crate::index) fn open(
    file: &mut File,
    source: &str,
    blocks: &mut [Block],
) -> Result<Option<Header>> {
    let mut magic = [0; 8];
    file.read_exact(&mut magic)?;
    if &magic != LEGACY && &magic != MAGIC {
        return Ok(None);
    }
    let legacy = &magic == LEGACY;
    let end = file.seek(SeekFrom::End(-12))?;
    let mut trailer = [0; 12];
    file.read_exact(&mut trailer)?;
    let len = u64::from_le_bytes(trailer[..8].try_into()?);
    let minimum = blocks.len() as u64 * 8 + 68;
    let ceiling = if legacy { minimum + 444 } else { 512 << 20 };
    ensure!(
        (minimum..=ceiling).contains(&len),
        "invalid object directory"
    );
    let footer = Span {
        offset: end.checked_sub(len).context("short object file")?,
        len,
        crc: u32::from_le_bytes(trailer[8..].try_into()?),
    };
    let dir = footer.read(file)?;
    let mut data = dir
        .strip_prefix(source.as_bytes())
        .context("object store and index have different sources")?;
    let n = if legacy {
        data.len()
            .checked_sub(blocks.len() * 8)
            .context("missing object offsets")?
    } else {
        usize::from(u16::from_le_bytes(take(&mut data)?))
    };
    let (bounds, mut data) = data.split_at_checked(n).context("missing object bounds")?;
    let bits: Option<[u64; 4]> = serde_json::from_slice(bounds)?;
    let mut split = BTreeMap::new();
    let mut offset = 8;
    for block in blocks {
        let len = u64::from(u32::from_le_bytes(take(&mut data)?));
        ensure!(
            len > 0 && len <= PAGE_LIMIT * 2,
            "invalid compressed page size"
        );
        block.span = Span {
            offset,
            len,
            crc: u32::from_le_bytes(take(&mut data)?),
        };
        if !legacy {
            let count = usize::from(u16::from_le_bytes(take(&mut data)?));
            if count != 0 {
                split.insert(offset, parts(&mut data, len, count)?);
            }
        }
        offset += len;
    }
    ensure!(
        data.is_empty() && offset == footer.offset,
        "invalid object offsets"
    );
    Ok(Some(Header {
        bounds: bits.map(|b| b.map(f64::from_bits)),
        split,
    }))
}

#[test]
fn legacy_directory_needs_no_part_table() -> Result<()> {
    use crate::{Kind, index::append};
    use std::io::Write;
    let key = (Kind::Node, 99);
    let node = Object {
        lon: 1234,
        lat: -1234,
        precise_lat_lon: Some([-123_405, 123_405]),
        ..Object::default()
    };
    let page = Encoded::from_rows(std::iter::once(Ok((key, node.clone()))))?;
    let mut file = tempfile::tempfile()?;
    file.write_all(LEGACY)?;
    let span = append(&mut file, &page.bytes)?;
    let source = "a".repeat(64);
    let mut directory = source.as_bytes().to_vec();
    directory.extend_from_slice(b"null");
    directory.extend_from_slice(&(span.len as u32).to_le_bytes());
    directory.extend_from_slice(&span.crc.to_le_bytes());
    let footer = append(&mut file, &directory)?;
    file.write_all(&footer.len.to_le_bytes())?;
    file.write_all(&footer.crc.to_le_bytes())?;
    file.rewind()?;
    let mut blocks = [Block {
        span: footer,
        ranges: [(99, 99), (1, 0), (1, 0)],
    }];
    let header = open(&mut file, &source, &mut blocks)?.unwrap();
    let span = &blocks[0].span;
    assert_eq!(
        header.decode(span, &span.read(&mut file)?)?,
        vec![(key, node)]
    );
    Ok(())
}
