//! Tag sets of roads and barriers, stored once each. A set is a list of numbers of
//! `key=value` pairs, and identical pairs share one number. In a graph file all of it is read
//! in place, so opening a continent's names costs nothing.
use crate::table::Table;
use anyhow::{Context, Result};
use std::{
    collections::{BTreeMap, HashMap},
    path::Path,
};

/// Immutable tags in key order, on their own.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash, serde::Deserialize)]
#[serde(from = "BTreeMap<String, String>")]
pub struct Facts(Box<[(String, String)]>);

impl Facts {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn view(&self) -> FactsRef<'_> {
        FactsRef(Source::Own(&self.0))
    }

    pub fn get(&self, key: &str) -> Option<&str> {
        self.view().get(key)
    }
}

impl From<BTreeMap<String, String>> for Facts {
    fn from(tags: BTreeMap<String, String>) -> Self {
        Self(tags.into_iter().collect())
    }
}

impl FromIterator<(String, String)> for Facts {
    fn from_iter<I: IntoIterator<Item = (String, String)>>(iter: I) -> Self {
        // Preserve the sorted order and last value per key of the RR JSON records.
        Self::from(BTreeMap::from_iter(iter))
    }
}

impl<const N: usize> From<[(String, String); N]> for Facts {
    fn from(tags: [(String, String); N]) -> Self {
        tags.into_iter().collect()
    }
}

impl serde::Serialize for Facts {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.view().serialize(serializer)
    }
}

/// The tags of one road, wherever they are kept.
#[derive(Clone, Copy, Debug)]
pub struct FactsRef<'a>(Source<'a>);

#[derive(Clone, Copy, Debug)]
enum Source<'a> {
    Own(&'a [(String, String)]),
    Stored(&'a TagStore, &'a [u32]),
}

impl<'a> FactsRef<'a> {
    pub fn get(self, key: &str) -> Option<&'a str> {
        match self.0 {
            Source::Own(pairs) => pairs.iter().find(|p| p.0 == key).map(|p| p.1.as_str()),
            Source::Stored(store, ids) => ids.iter().find_map(|&id| {
                let value = store.pair(id).strip_prefix(key.as_bytes())?;
                text(value.strip_prefix(&[0])?).into()
            }),
        }
    }

    pub fn iter(self) -> impl ExactSizeIterator<Item = (&'a str, &'a str)> {
        let len = match self.0 {
            Source::Own(pairs) => pairs.len(),
            Source::Stored(_, ids) => ids.len(),
        };
        (0..len).map(move |i| match self.0 {
            Source::Own(pairs) => (pairs[i].0.as_str(), pairs[i].1.as_str()),
            Source::Stored(store, ids) => store.split_pair(ids[i]),
        })
    }

    pub fn keys(self) -> impl Iterator<Item = &'a str> {
        self.iter().map(|(k, _)| k)
    }

    pub fn to_owned(self) -> Facts {
        Facts(
            self.iter()
                .map(|(k, v)| (k.to_owned(), v.to_owned()))
                .collect(),
        )
    }
}

impl serde::Serialize for FactsRef<'_> {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_map(self.iter())
    }
}

/// Pairs are written from valid strings. A damaged file must not panic here.
fn text(bytes: &[u8]) -> &str {
    std::str::from_utf8(bytes).unwrap_or_default()
}

/// Many tag sets, numbered from 1. Zero means no tags.
#[derive(Debug, Default)]
pub(crate) struct TagStore {
    /// End of each set in `tags`.
    pub ends: Table<u32>,
    pub tags: Table<u32>,
    /// End of each pair in `bytes`. A pair is its key, a zero byte and its value.
    pub pair_ends: Table<u32>,
    pub bytes: Table<u8>,
    interner: Interner,
}

/// Needed only while sets are added.
#[derive(Debug, Default)]
struct Interner {
    pairs: HashMap<Box<[u8]>, u32>,
    sets: HashMap<Box<[u32]>, u32>,
}

fn joined(key: &str, value: &str) -> Vec<u8> {
    [key.as_bytes(), &[0], value.as_bytes()].concat()
}

fn range(ends: &[u32], i: usize) -> Option<std::ops::Range<usize>> {
    let end = *ends.get(i)? as usize;
    Some(i.checked_sub(1).map_or(0, |p| ends[p] as usize)..end)
}

impl TagStore {
    pub(crate) fn new_in(dir: Option<&Path>) -> Result<Self> {
        Ok(Self {
            ends: Table::new_in(dir)?,
            tags: Table::new_in(dir)?,
            pair_ends: Table::new_in(dir)?,
            bytes: Table::new_in(dir)?,
            interner: Interner::default(),
        })
    }

    pub(crate) fn len(&self) -> usize {
        self.ends.len()
    }

    /// The number of a set that was added before.
    pub(crate) fn find(&self, facts: &Facts) -> Option<u32> {
        let ids: Option<Vec<_>> = facts
            .0
            .iter()
            .map(|(k, v)| self.interner.pairs.get(joined(k, v).as_slice()).copied())
            .collect();
        self.interner.sets.get(ids?.as_slice()).copied()
    }

    pub(crate) fn add(&mut self, facts: &Facts) -> Result<u32> {
        let mut ids = Vec::with_capacity(facts.0.len());
        for (k, v) in &facts.0 {
            let pair = joined(k, v);
            let id = if let Some(&id) = self.interner.pairs.get(pair.as_slice()) {
                id
            } else {
                let id = u32::try_from(self.pair_ends.len())?;
                self.bytes.extend(&pair)?;
                let end = u32::try_from(self.bytes.len()).context("too much tag text")?;
                self.pair_ends.push(end)?;
                self.interner.pairs.insert(pair.into(), id);
                id
            };
            ids.push(id);
        }
        self.tags.extend(&ids)?;
        self.ends
            .push(u32::try_from(self.tags.len()).context("too many road tags")?)?;
        let set = u32::try_from(self.ends.len())?;
        self.interner.sets.entry(ids.into()).or_insert(set);
        Ok(set)
    }

    /// No more sets will be added.
    pub(crate) fn finish(&mut self) {
        self.interner = Interner::default();
    }

    pub(crate) fn get(&self, set: u32) -> Option<FactsRef<'_>> {
        let range = range(&self.ends, set.checked_sub(1)? as usize)?;
        Some(FactsRef(Source::Stored(self, &self.tags[range])))
    }

    pub(crate) fn iter(&self) -> impl Iterator<Item = FactsRef<'_>> {
        (1..=self.len() as u32).map(|set| self.get(set).expect("set in range"))
    }

    pub(super) fn numbers(&self, set: u32) -> &[u32] {
        &self.tags[range(&self.ends, set as usize - 1).expect("known class")]
    }

    pub(super) fn split_pair(&self, id: u32) -> (&str, &str) {
        let pair = self.pair(id);
        let split = pair.iter().position(|&b| b == 0).unwrap_or(pair.len());
        (
            text(&pair[..split]),
            text(pair.get(split + 1..).unwrap_or_default()),
        )
    }

    fn pair(&self, id: u32) -> &[u8] {
        range(&self.pair_ends, id as usize).map_or(&[], |r| &self.bytes[r])
    }
}

// A fresh edit usually requests only a few of millions of rows. These
// fingerprints skip most full hash lookups. A hit still compares every ID.
fn row_bucket(row: &[u32]) -> usize {
    let code = row.iter().fold(0_u32, |h, &id| h.rotate_left(5) ^ id);
    usize::from((code ^ (code >> 16)) as u16)
}

fn pair_bucket(pair: &[u8]) -> usize {
    ((pair.len() & 255) << 8) | usize::from(pair.last().copied().unwrap_or_default())
}

impl TagStore {
    /// Reuse the old compact rows while looking up the changed classes.
    /// The replacement graph must have its own mutable view of each table.
    pub(super) fn for_update(&self) -> Self {
        fn copy<T: bytemuck::Pod>(table: &Table<T>) -> Table<T> {
            table
                .share_mapping()
                .unwrap_or_else(|| table.to_vec().into())
        }
        Self {
            ends: copy(&self.ends),
            tags: copy(&self.tags),
            pair_ends: copy(&self.pair_ends),
            bytes: copy(&self.bytes),
            interner: Interner::default(),
        }
    }

    /// Splicing assigns pair IDs in first-use order, including after a class
    /// moves into a vacant slot. Restore that order numerically, without
    /// re-allocating strings or hashing every unchanged road name.
    pub(super) fn canonical_pairs(&mut self) -> Result<()> {
        let n = self.pair_ends.len();
        // A geometry-only edit or a simple append may leave every pair in
        // place. Delay allocating a permutation until the first displaced ID.
        let mut next = 0;
        let mut rows = self.tags.iter().copied().peekable();
        while let Some(id) = rows.next_if(|&id| id <= next) {
            if id == next {
                next += 1;
            }
        }
        if next as usize == n {
            return Ok(());
        }
        let mut ids = vec![u32::MAX; n];
        let mut order = Vec::with_capacity(n);
        for id in (0..next).chain(rows) {
            let new = &mut ids[id as usize];
            if *new == u32::MAX {
                *new = u32::try_from(order.len())?;
                order.push(id);
            }
        }
        let mut bytes = Vec::with_capacity(self.bytes.len());
        let mut ends = Vec::with_capacity(order.len());
        for id in order {
            bytes.extend_from_slice(self.pair(id));
            ends.push(u32::try_from(bytes.len())?);
        }
        self.tags = self.tags.iter().map(|&id| ids[id as usize]).collect();
        self.pair_ends = ends.into();
        self.bytes = bytes.into();
        Ok(())
    }

    /// Translate a small set of new classes into the existing pair dictionary.
    /// Search once for all requested pairs instead of interning the entire extract.
    fn replacements(&mut self, fresh: &[Facts]) -> Result<Vec<Vec<u32>>> {
        let mut wanted: HashMap<_, _> = fresh
            .iter()
            .flat_map(|f| f.view().iter())
            .map(|(k, v)| (joined(k, v), None))
            .collect();
        let mut possible = vec![false; 1 << 16];
        for pair in wanted.keys() {
            possible[pair_bucket(pair)] = true;
        }
        let mut remaining = wanted.len();
        for i in 0..self.pair_ends.len() {
            if remaining == 0 {
                break;
            }
            let pair = self.pair(i as u32);
            if possible[pair_bucket(pair)]
                && let Some(slot) = wanted.get_mut(pair)
                && slot.is_none()
            {
                *slot = Some(i as u32);
                remaining -= 1;
            }
        }
        let mut rows = Vec::new();
        for facts in fresh {
            let mut ids = Vec::new();
            for (k, v) in facts.view().iter() {
                let pair = joined(k, v);
                let slot = wanted.get_mut(&pair).context("missing tag pair")?;
                if slot.is_none() {
                    *slot = Some(u32::try_from(self.pair_ends.len())?);
                    self.bytes.append_owned(&pair)?;
                    self.pair_ends
                        .append_owned(&[u32::try_from(self.bytes.len())?])?;
                }
                ids.push(slot.context("missing tag number")?);
            }
            rows.push(ids);
        }
        Ok(rows)
    }

    /// Keep class numbers stable by filling vacated slots before appending.
    pub(super) fn patch_classes(
        &mut self,
        used: &[bool],
        fresh: &[Facts],
    ) -> Result<(Vec<u32>, Vec<u32>)> {
        let rows = self.replacements(fresh)?;
        let mut wanted = HashMap::new();
        let mut possible = vec![false; 1 << 16];
        for (i, row) in rows.iter().enumerate() {
            possible[row_bucket(row)] = true;
            wanted.entry(row.as_slice()).or_insert(i);
        }
        let mut after = vec![0; rows.len()];
        let mut vacant = Vec::new();
        let mut start = 0;
        for (i, &end) in self.ends.iter().enumerate() {
            let row = &self.tags[start..end as usize];
            if !wanted.is_empty()
                && possible[row_bucket(row)]
                && let Some(&j) = wanted.get(row)
            {
                after[j] = i as u32 + 1;
            } else if !used[i + 1] {
                vacant.push(i + 1);
            }
            start = end as usize;
        }
        let mut replacements = Vec::new();
        let mut vacant = vacant.into_iter();
        for (row, id) in rows.iter().zip(&mut after) {
            if *id != 0 {
                continue;
            }
            if let Some(slot) = vacant.next() {
                replacements.push((slot, row));
                *id = slot as u32;
            } else {
                self.tags.append_owned(row)?;
                self.ends.append_owned(&[u32::try_from(self.tags.len())?])?;
                *id = u32::try_from(self.len())?;
            }
        }
        let mut before: Vec<u32> = (0..=self.len() as u32).collect();
        if vacant.len() == 0
            && replacements
                .iter()
                .all(|(i, row)| range(&self.ends, i - 1).is_some_and(|r| r.len() == row.len()))
        {
            for (slot, row) in replacements {
                let at = range(&self.ends, slot - 1).context("missing class slot")?;
                self.tags.edit_range(at)?.copy_from_slice(row);
            }
        } else {
            // A merge or a different number of tags shifts class boundaries.
            // Copy numeric rows once, without re-interning strings or pairs.
            let mut tags = Vec::with_capacity(self.tags.len());
            let mut ends = Vec::with_capacity(self.ends.len());
            let mut replacements = replacements.into_iter().peekable();
            // Fill holes from the tail. Sliding all later classes down would
            // dirty millions of unrelated segment rows.
            let mut slots = before.clone();
            for id in vacant.rev() {
                slots.swap_remove(id);
            }
            for (id, &source) in slots.iter().enumerate().skip(1) {
                if let Some((_, row)) = replacements.next_if(|(slot, _)| *slot == id) {
                    tags.extend_from_slice(row);
                } else {
                    tags.extend_from_slice(
                        &self.tags
                            [range(&self.ends, source as usize - 1).context("missing class")?],
                    );
                }
                ends.push(u32::try_from(tags.len())?);
                before[source as usize] = u32::try_from(ends.len())?;
            }
            for id in &mut after {
                *id = before[*id as usize];
            }
            self.tags = tags.into();
            self.ends = ends.into();
        }
        Ok((before, after))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn facts(tags: &[(&str, &str)]) -> Facts {
        tags.iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect()
    }

    #[test]
    fn patched_classes_reuse_slots_and_remap_tail_rows_after_merges() {
        let mut store = TagStore::default();
        let original = ["A", "B", "C", "D", "E"].map(|v| facts(&[("name", v)]));
        for row in &original {
            store.add(row).unwrap();
        }
        store.finish();
        let changed = facts(&[("name", "A"), ("maxspeed", "50")]);
        let (before, after) = store
            .patch_classes(
                &[false, false, false, true, false, false],
                &[changed.clone(), original[4].clone()],
            )
            .unwrap();
        assert_eq!(store.len(), 3);
        assert_eq!(store.get(before[3]).unwrap().to_owned(), original[2]);
        assert_eq!(store.get(after[0]).unwrap().to_owned(), changed);
        assert_eq!(store.get(after[1]).unwrap().to_owned(), original[4]);
        let (_, added) = store
            .patch_classes(&[false, true, true, true], &original[..2])
            .unwrap();
        assert_eq!(added, [4, 5]);
        for (&id, row) in added.iter().zip(&original) {
            assert_eq!(store.get(id).unwrap().to_owned(), *row);
        }
    }

    #[test]
    fn canonical_pairs_drop_replaced_names_and_preserve_first_use_order() {
        let [a, b, c, d] = ["alpha", "bravo", "charlie", "delta"]
            .map(|v| facts(&[("highway", "primary"), ("name", v)]));
        let mut store = TagStore::default();
        for row in [&a, &b, &c] {
            store.add(row).unwrap();
        }
        store.finish();
        // Alpha and delta share a lookup bucket. The full value still has
        // to match before we can reuse the old pair number.
        store
            .patch_classes(&[false, true, false, true], std::slice::from_ref(&d))
            .unwrap();
        for expected in [vec![&a, &d, &c], vec![&a, &d]] {
            if expected.len() == 2 {
                store
                    .patch_classes(&[false, true, true, false], &[])
                    .unwrap();
            }
            store.canonical_pairs().unwrap();
            let mut reference = TagStore::default();
            for row in expected {
                reference.add(row).unwrap();
            }
            assert_eq!(&*store.tags, &*reference.tags);
            assert_eq!(&*store.pair_ends, &*reference.pair_ends);
            assert_eq!(&*store.bytes, &*reference.bytes);
        }
    }

    #[test]
    fn stored_tags_keep_rr_order_and_the_last_value_for_each_key() {
        let mut store = TagStore::default();
        let a = facts(&[("name", "Old"), ("highway", "primary"), ("name", "Main")]);
        let b = facts(&[("highway", "primary"), ("name:short", "High")]);
        assert_eq!(store.find(&a), None);
        assert_eq!((store.add(&a).unwrap(), store.add(&b).unwrap()), (1, 2));
        assert_eq!((store.find(&a), store.find(&b)), (Some(1), Some(2)));
        assert_eq!(store.pair_ends.len(), 3, "highway=primary is shared");
        let json = r#"{"highway":"primary","name":"Main"}"#;
        let stored = store.get(1).unwrap();
        assert_eq!(serde_json::to_string(&stored).unwrap(), json);
        assert_eq!(
            serde_json::from_str::<Facts>(json).unwrap(),
            stored.to_owned()
        );
        assert_eq!(stored.get("name"), Some("Main"));
        // A key must match whole, not as the start of a longer one.
        assert_eq!(store.get(2).unwrap().get("name"), None);
        assert_eq!(store.add(&Facts::new()).unwrap(), 3);
        assert_eq!(store.get(3).unwrap().iter().len(), 0);
        assert!(store.get(0).is_none() && store.get(4).is_none());
    }
}
