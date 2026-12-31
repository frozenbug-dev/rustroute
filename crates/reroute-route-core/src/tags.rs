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
            Source::Stored(store, ids) => {
                let pair = store.pair(ids[i]);
                let split = pair.iter().position(|&b| b == 0).unwrap_or(pair.len());
                (
                    text(&pair[..split]),
                    text(pair.get(split + 1..).unwrap_or_default()),
                )
            }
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

    fn pair(&self, id: u32) -> &[u8] {
        range(&self.pair_ends, id as usize).map_or(&[], |r| &self.bytes[r])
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
