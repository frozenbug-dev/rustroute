//! Reverse lookups for the immutable base.
use super::{Index, Key, Keys, bucket, cache::Cache, number, unpack};
use anyhow::Result;
use flate2::read::DeflateDecoder;
use std::io::Read;

pub(super) type Buckets = Cache<{ 4 << 20 }, { 1 << 17 }>;

impl Index {
    /// Cache unfiltered buckets. Nodes in a group share candidates, but each
    /// request must still check its exact node IDs and its own overlay.
    pub(super) fn visit_postings(&mut self, keys: &Keys, mut visit: impl FnMut(Key)) -> Result<()> {
        let mut wanted = keys
            .iter()
            .map(|&k| bucket(k, self.dir.group))
            .collect::<Result<Vec<_>>>()?;
        wanted.sort_unstable();
        wanted.dedup();
        wanted.retain(|&id| {
            let Some(data) = self.postings.get(id) else {
                return true;
            };
            for &value in data.as_chunks::<8>().0 {
                visit(unpack(i64::from_le_bytes(value)));
            }
            false
        });

        // Both streams are sorted. A bucket may straddle a page boundary,
        // so only finalize it on reaching a strictly greater child ID.
        let mut pending = wanted.as_slice();
        let mut parents = Vec::new();
        let mut finish = |id, values: &mut Vec<u8>| {
            if let Some(target) = self.postings.insert(id, values.len()) {
                target.copy_from_slice(values);
            }
            values.clear();
        };
        let mut pages = self.dir.pages.as_slice();
        let mut data = Vec::new();
        while let Some(&next) = pending.first() {
            let skip = pages.partition_point(|p| p.last < next);
            let Some((page, tail)) = pages[skip..].split_first() else {
                break;
            };
            pages = tail;
            while let Some((&id, rest)) = pending.split_first()
                && id < page.first
            {
                finish(id, &mut parents);
                pending = rest;
            }
            if pending.first().is_none_or(|&id| id > page.last) {
                continue;
            }
            let bytes = page.span.read(&mut self.file)?;
            self.posting_bytes_read += page.span.len;
            data.clear();
            DeflateDecoder::new(&bytes[..]).read_to_end(&mut data)?;
            let mut buf = &data[..];
            let (mut x, mut y) = (0, 0);
            while !buf.is_empty() {
                x += number(&mut buf)? as i64;
                let d = number(&mut buf)?;
                y += ((d >> 1) as i64) ^ -((d & 1) as i64);
                while let Some((&id, rest)) = pending.split_first()
                    && id < x
                {
                    finish(id, &mut parents);
                    pending = rest;
                }
                if pending.first() == Some(&x) {
                    visit(unpack(y));
                    // Retain one extra ID to signal overflow to the cache.
                    if parents.len() <= Buckets::MAX_ENTRY {
                        parents.extend_from_slice(&y.to_le_bytes());
                    }
                }
            }
        }
        for &id in pending {
            finish(id, &mut parents);
        }
        Ok(())
    }
}

#[test]
fn cache_keeps_all_pages_of_a_bucket_and_remembers_empty_lookups() -> Result<()> {
    use crate::index::{PAGE, pack, pages};
    use crate::{
        Kind,
        spill::{Sort, SpillStats},
    };
    use std::path::Path;
    let dir = tempfile::tempdir()?;
    let bundle = dir.path().join("source");
    let source =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../reroute-cli/tests/fixtures/streets.osm.pbf");
    Index::ingest(&source, &bundle, 1024, 1)?;
    let mut index = Index::bundle(&bundle)?;
    let mut sort = Sort::new(dir.path(), 1 << 20);
    let mut stats = SpillStats::default();
    let mut expected = Keys::new();
    for i in 1..=PAGE as i64 + 1 {
        let parent = (Kind::Way, i);
        expected.insert(parent);
        sort.push([pack((Kind::Node, 2))?, pack(parent)?], &mut stats)?;
    }
    let last = (Kind::Relation, 17);
    sort.push([pack((Kind::Node, 5))?, pack(last)?], &mut stats)?;
    index.file = tempfile::tempfile()?;
    index.dir.pages = pages(&mut index.file, sort, &mut stats)?.0;
    let nodes = Keys::from([
        (Kind::Node, 1),
        (Kind::Node, 2),
        (Kind::Node, 3),
        (Kind::Node, 6),
    ]);
    assert_eq!(index.parents(&nodes)?, expected);
    let bytes = index.posting_bytes_read;
    assert!(bytes > 0);
    assert_eq!(index.parents(&nodes)?, expected);
    assert_eq!(bytes, index.posting_bytes_read);
    assert_eq!(
        index.parents(&Keys::from([(Kind::Node, 5)]))?,
        Keys::from([last])
    );
    Ok(())
}
