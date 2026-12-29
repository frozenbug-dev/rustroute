//! Each gzip member is independently readable. The RR extra field describes
//! the member, so old multi-gzip readers can still stream the same records.
use super::{Compression, File, GzEncoder, Key, Kind, Record, Result, Seek, Write, ensure};
use crate::Keys;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::io::{Read, SeekFrom};

/// Bound the raw page except when one object alone exceeds this size.
const PAGE_BYTES: usize = 256 * 1024;
/// Limit the number of tombstones decoded by a point query.
const PAGE_ROWS: usize = 2048;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Page {
    pub(super) first: Key,
    pub(super) last: Key,
    children: [Option<(i64, i64)>; 3],
    pub(super) bytes: u64,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub(super) hash: String,
    #[serde(skip)]
    pub(super) offset: u64,
}
impl Page {
    pub fn checksum(&self) -> &str {
        &self.hash
    }
    pub(super) fn set_hash(&mut self, bytes: &[u8]) {
        self.hash = format!("{:x}", Sha256::digest(bytes));
        self.bytes = bytes.len() as u64;
    }

    pub(super) fn matches(&self, keys: &Keys) -> bool {
        keys.range(self.first..=self.last).next().is_some()
    }
    pub(super) fn references(&self, keys: &Keys) -> bool {
        [Kind::Node, Kind::Way, Kind::Relation]
            .into_iter()
            .zip(self.children)
            .any(|(kind, range)| {
                range.is_some_and(|(lo, hi)| keys.range((kind, lo)..=(kind, hi)).next().is_some())
            })
    }
    pub(super) fn end(&self) -> u64 {
        self.offset + self.bytes
    }
}

pub(super) fn encode(
    mut rows: impl Iterator<Item = Result<Record>>,
    mut emit: impl FnMut(Page, &[u8]) -> Result<()>,
) -> Result<()> {
    let mut next = rows.next().transpose()?;

    let mut raw = Vec::new();
    while let Some((first, _)) = &next {
        let mut page = Page {
            first: *first,
            last: *first,
            children: [None; 3],
            bytes: 0,
            offset: 0,
            hash: String::new(),
        };
        raw.clear();
        for _ in 0..PAGE_ROWS {
            let Some((key, obj)) = &next else { break };
            if key.0 != page.first.0 || raw.len() >= PAGE_BYTES {
                break;
            }
            page.last = *key;
            for (kind, id) in obj.iter().flat_map(crate::Object::children) {
                let range = page.children[kind as usize].get_or_insert((id, id));
                range.0 = range.0.min(id);
                range.1 = range.1.max(id);
            }
            serde_json::to_writer(&mut raw, &(key, obj))?;
            raw.push(b'\n');
            next = rows.next().transpose()?;
        }
        let mut gz = GzEncoder::new(Vec::new(), Compression::fast());
        gz.write_all(&raw)?;
        let mut member = gz.finish()?;
        // Size excludes the extra field itself to avoid a self-referential length.
        page.bytes = member.len() as u64;
        let meta = serde_json::to_vec(&page)?;
        let size = u16::try_from(meta.len() + 4)?;
        let mut writer = Vec::with_capacity(member.len() + meta.len() + 10);
        member[3] = 4; // RFC 1952 FEXTRA
        writer.write_all(&member[..10])?;
        writer.write_all(&(size + 4).to_le_bytes())?;
        writer.write_all(b"RR")?;
        writer.write_all(&size.to_le_bytes())?;
        writer.write_all(&crc32fast::hash(&meta).to_le_bytes())?;
        writer.write_all(&meta)?;
        writer.write_all(&member[10..])?;
        page.set_hash(&writer);
        emit(page, &writer)?;
    }
    Ok(())
}

pub(super) fn directory(file: &mut File) -> Result<Vec<Page>> {
    let len = file.metadata()?.len();
    let mut pages = Vec::<Page>::new();
    let mut offset = 0;
    while offset < len {
        file.seek(SeekFrom::Start(offset))?;
        let mut header = [0; 20];
        file.read_exact(&mut header)?;
        if offset == 0 && header[3] != 4 {
            break;
        }
        ensure!(
            header[..4] == [31, 139, 8, 4] && &header[12..14] == b"RR",
            "invalid change page"
        );
        let extra = usize::from(u16::from_le_bytes([header[10], header[11]]));
        ensure!(
            (8..=1024).contains(&extra)
                && extra == 4 + usize::from(u16::from_le_bytes([header[14], header[15]])),
            "invalid change page length"
        );
        let mut meta = vec![0; extra - 8];
        file.read_exact(&mut meta)?;
        ensure!(
            crc32fast::hash(&meta).to_le_bytes() == header[16..20],
            "damaged change page index"
        );
        let mut page: Page = serde_json::from_slice(&meta)?;
        ensure!(
            page.first <= page.last
                && pages.last().is_none_or(|p| p.last < page.first)
                && page.children.iter().flatten().all(|(lo, hi)| lo <= hi),
            "invalid change page ranges"
        );
        page.offset = offset;
        page.bytes = page
            .bytes
            .checked_add(2 + extra as u64)
            .filter(|&n| n <= len - offset && n >= 20 + extra as u64)
            .ok_or_else(|| std::io::Error::other("invalid change page size"))?;
        offset = page.end();
        pages.push(page);
    }
    file.rewind()?;
    Ok(pages)
}

pub(super) fn validate(pages: &mut [Page]) -> Result<u64> {
    let mut end = 0u64;
    let mut last = None;
    for page in pages {
        ensure!(
            page.first <= page.last
                && last.is_none_or(|k| k < page.first)
                && page.children.iter().flatten().all(|(lo, hi)| lo <= hi)
                && page.bytes >= 20
                && page.hash.len() == 64
                && page.hash.bytes().all(|b| b.is_ascii_hexdigit()),
            "invalid change directory"
        );
        last = Some(page.last);
        page.offset = end;
        end = end
            .checked_add(page.bytes)
            .ok_or_else(|| std::io::Error::other("change directory overflow"))?;
    }
    Ok(end)
}
