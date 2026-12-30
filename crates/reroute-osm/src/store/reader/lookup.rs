//! Point queries and junction expansion revisit the same immutable pages for
//! many tile batches. Keep validated JSON slices and reverse references here.
//! Sequential scans, publication and verification still stream from disk.
use super::{Page, Reader, RunFile, apply_parents};
use crate::{Key, Keys, Object, Record};
use anyhow::{Result, ensure};
use flate2::read::MultiGzDecoder;
use std::collections::{BTreeMap, VecDeque};
use std::io::Read;
use std::sync::Arc;

/// Each pinned snapshot has its own budget. A single oversized object can
/// exceed the writer's page target, so stream large pages as before.
const LIMIT: usize = 64 << 20;
const LARGE: usize = 1 << 20;

#[derive(Debug)]
struct Lookup {
    raw: Box<[u8]>,
    // End offsets in the original JSON stream, in typed ID order.
    rows: Box<[(Key, usize)]>,
    // Each child can occur in multiple ways and relations.
    parents: Box<[(Key, usize)]>,
}

impl Lookup {
    fn load(file: &RunFile, page: &Page) -> Result<Option<Self>> {
        let bytes = file.source.load(page)?;
        let mut raw = Vec::new();
        MultiGzDecoder::new(&bytes[..])
            .take(LARGE as u64 + 1)
            .read_to_end(&mut raw)?;
        if raw.len() > LARGE {
            return Ok(None);
        }
        let mut rows = Vec::new();
        let mut parents = Vec::new();
        let mut stream = serde_json::Deserializer::from_slice(&raw).into_iter::<Record>();
        while let Some(row) = stream.next() {
            let (key, object) = row?;
            ensure!(
                rows.last().is_none_or(|&(prior, _)| prior < key),
                "unordered change page"
            );
            if let Some(o) = object {
                parents.extend(o.children().map(|child| (child, rows.len())));
            }
            rows.push((key, stream.byte_offset()));
        }
        ensure!(
            rows.first().map(|r| r.0) == Some(page.first)
                && rows.last().map(|r| r.0) == Some(page.last),
            "invalid change page bounds"
        );
        parents.sort_unstable();
        parents.dedup();
        Ok(Some(Self {
            raw: raw.into(),
            rows: rows.into(),
            parents: parents.into(),
        }))
    }

    fn bytes(&self) -> usize {
        self.raw.len() + size_of_val(&*self.rows) + size_of_val(&*self.parents)
    }

    fn select(
        &self,
        keys: &mut Keys,
        visit: &mut dyn FnMut(Key, Object) -> Result<()>,
    ) -> Result<()> {
        let mut start = 0;
        for &(key, end) in &self.rows {
            if keys.remove(&key) {
                let (_, obj): Record = serde_json::from_slice(&self.raw[start..end])?;
                if let Some(obj) = obj {
                    visit(key, obj)?;
                }
            }
            start = end;
        }
        Ok(())
    }

    fn update_parents(&self, keys: &Keys, result: &mut Keys) {
        // Remove superseded parents first, even on a page of tombstones.
        for &(key, _) in &self.rows {
            result.remove(&key);
        }
        let mut rows = &self.parents[..];
        while let Some(&(child, _)) = rows.first() {
            let Some(&next) = keys.range(child..).next() else {
                break;
            };
            rows = &rows[rows.partition_point(|r| r.0 < next)..];
            while let Some((&(k, i), rest)) = rows.split_first()
                && k == next
            {
                result.insert(self.rows[i].0);
                rows = rest;
            }
        }
    }
}

#[derive(Default, Debug)]
pub(super) struct Cache {
    entries: BTreeMap<(usize, usize), Arc<Lookup>>,
    order: VecDeque<(usize, usize)>,
    bytes: usize,
}

impl Cache {
    fn insert(&mut self, id: (usize, usize), page: Arc<Lookup>) {
        if self.entries.contains_key(&id) || page.bytes() > LIMIT {
            return;
        }
        while self.bytes + page.bytes() > LIMIT || self.entries.len() >= 1024 {
            let oldest = self.order.pop_front().expect("nonempty page cache");
            self.bytes -= self
                .entries
                .remove(&oldest)
                .expect("cached change page")
                .bytes();
        }
        self.bytes += page.bytes();
        self.order.push_back(id);
        self.entries.insert(id, page);
    }
}

impl Reader {
    fn lookup(&self, run: usize, index: usize) -> Result<Option<Arc<Lookup>>> {
        let cache = || self.lookup.lock().expect("change page cache poisoned");
        let id = (run, index);
        if let Some(hit) = cache().entries.get(&id) {
            return Ok(Some(hit.clone()));
        }
        let file = &self.files[run];
        let Some(decoded) = Lookup::load(file, &file.pages[index])? else {
            return Ok(None);
        };
        let page = Arc::new(decoded);
        cache().insert(id, page.clone());
        Ok(Some(page))
    }

    pub(super) fn select_rows(
        &self,
        keys: &mut Keys,
        visit: &mut dyn FnMut(Key, Object) -> Result<()>,
    ) -> Result<()> {
        // Newest first. Removing even deleted IDs prevents stale records from
        // older runs or the immutable base from reaching the callback.
        for (run, file) in self.files.iter().enumerate().rev() {
            if keys.is_empty() {
                break;
            }
            if file.pages.is_empty() {
                super::select(file.scan(|_| true)?, keys, visit)?;
            }
            for (index, page) in file.pages.iter().enumerate() {
                if page.matches(keys) {
                    if let Some(hit) = self.lookup(run, index)? {
                        hit.select(keys, visit)?;
                    } else {
                        super::select(file.rows(vec![index]), keys, visit)?;
                    }
                }
            }
        }
        Ok(())
    }

    pub(super) fn parents(&self, keys: &Keys, result: &mut Keys) -> Result<()> {
        for (run, file) in self.files.iter().enumerate() {
            if file.pages.is_empty() {
                apply_parents(file.scan(|_| true)?, keys, result)?;
            }
            for (index, page) in file.pages.iter().enumerate() {
                if page.references(keys) || page.matches(result) {
                    if let Some(hit) = self.lookup(run, index)? {
                        hit.update_parents(keys, result);
                    } else {
                        apply_parents(file.rows(vec![index]), keys, result)?;
                    }
                }
            }
        }
        Ok(())
    }
}
