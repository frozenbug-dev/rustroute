//! Seekable, immutable OSM source indexes and change overlays.
mod impact;
pub mod pbf;
pub use impact::{Geometry, Impact};
mod store;
pub use store::{Revision, Store};
mod changes;
mod index;
pub mod spill;
use anyhow::Result;
pub use changes::{Changes, Object};
pub use index::{Index, Report};
use osmpbf::{Element, RelMemberType};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum Kind {
    Node,
    Way,
    Relation,
}
pub type Key = (Kind, i64);
pub type Keys = BTreeSet<Key>;
pub type Objects = BTreeMap<Key, Object>;

impl Kind {
    fn member(t: &RelMemberType) -> Self {
        match t {
            RelMemberType::Node => Self::Node,
            RelMemberType::Way => Self::Way,
            RelMemberType::Relation => Self::Relation,
        }
    }
    fn name(self) -> &'static str {
        match self {
            Self::Node => "node",
            Self::Way => "way",
            Self::Relation => "relation",
        }
    }
}
fn key(e: &Element<'_>) -> Key {
    match e {
        Element::Node(n) => (Kind::Node, n.id()),
        Element::DenseNode(n) => (Kind::Node, n.id()),
        Element::Way(w) => (Kind::Way, w.id()),
        Element::Relation(r) => (Kind::Relation, r.id()),
    }
}
fn owned(e: &Element<'_>) -> Result<Object> {
    let mut o = Object::default();
    let tag = |(k, v): (&str, &str)| {
        o.tags.insert(k.to_owned(), v.to_owned());
    };
    match e {
        Element::Node(n) => {
            o.version = n.info().version();
            n.tags().for_each(tag);
            o.coordinates(n.nano_lat(), n.nano_lon());
        }
        Element::DenseNode(n) => {
            o.version = n.info().map(osmpbf::DenseNodeInfo::version);
            n.tags().for_each(tag);
            o.coordinates(n.nano_lat(), n.nano_lon());
        }
        Element::Way(w) => {
            o.version = w.info().version();
            o.refs.extend(w.refs());
            w.tags().for_each(tag);
        }
        Element::Relation(r) => {
            o.version = r.info().version();
            for m in r.members() {
                o.members.push((
                    m.role()?.to_owned(),
                    Kind::member(&m.member_type).name().to_owned(),
                    m.member_id,
                ));
            }
            r.tags().for_each(tag);
        }
    }
    Ok(o)
}
impl Object {
    pub fn children(&self) -> impl Iterator<Item = Key> + '_ {
        self.refs
            .iter()
            .map(|&id| (Kind::Node, id))
            .chain(self.members().map(|(_, ty, id)| (Kind::member(&ty), id)))
    }
}
impl Changes {
    pub fn entries(&self) -> impl Iterator<Item = (Key, Option<&Object>)> {
        [
            (Kind::Node, &self.nodes),
            (Kind::Way, &self.ways),
            (Kind::Relation, &self.relations),
        ]
        .into_iter()
        .flat_map(|(kind, map)| map.iter().map(move |(&id, o)| ((kind, id), o.as_ref())))
    }
    pub fn get(&self, (kind, id): Key) -> Option<&Option<Object>> {
        match kind {
            Kind::Node => &self.nodes,
            Kind::Way => &self.ways,
            Kind::Relation => &self.relations,
        }
        .get(&id)
    }
}

/// Borrows one immutable overlay for the lifetime of a query.
#[derive(Debug)]
pub struct Snapshot<'a> {
    pub index: &'a mut Index,
    pub changes: &'a Changes,
}
impl Snapshot<'_> {
    /// Stream selected objects, applying overlay replacements and tombstones.
    /// The order is unspecified across block layouts. Each ID must be unique in the PBF.
    pub fn visit(
        &mut self,
        mut keys: Keys,
        mut visit: impl FnMut(Key, Object) -> Result<()>,
    ) -> Result<()> {
        for (key, object) in self.changes.entries() {
            if keys.remove(&key)
                && let Some(object) = object
            {
                visit(key, object.clone())?;
            }
        }
        self.index.visit_many(&keys, visit)
    }

    pub fn objects(&mut self, keys: &Keys) -> Result<Objects> {
        let mut result = Objects::new();
        let mut base = Keys::new();
        for &k in keys {
            match self.changes.get(k) {
                Some(Some(o)) => {
                    result.insert(k, o.clone());
                }
                Some(None) => (),
                None => {
                    base.insert(k);
                }
            }
        }
        result.extend(self.index.objects(&base)?);
        Ok(result)
    }
    pub fn parents(&mut self, keys: &Keys) -> Result<Keys> {
        let mut result = self.index.parents(keys)?;
        result.retain(|&k| self.changes.get(k).is_none());
        for (k, o) in self.changes.entries() {
            if o.is_some_and(|o| o.children().any(|c| keys.contains(&c))) {
                result.insert(k);
            }
        }
        Ok(result)
    }
    pub fn ancestors(&mut self, keys: &Keys, limit: usize) -> Result<Keys> {
        anyhow::ensure!(keys.len() <= limit, "too many edits");
        let mut seen = keys.clone();
        let mut pending = keys.clone();
        while !pending.is_empty() {
            pending = self.parents(&pending)?;
            pending.retain(|&k| seen.insert(k));
            anyhow::ensure!(
                seen.len() <= limit,
                "parent expansion exceeds {limit} objects"
            );
        }
        Ok(seen)
    }
}

/// Extra tags used by consumers that resolve access and turn rules globally.
/// Keep this selection versioned so older indexes cannot silently omit new rules.
pub const RULES: &str = "access-and-turns-v1";
pub fn rules(e: &Element<'_>) -> bool {
    let special = |(k, v): (&str, &str)| k.ends_with(":conditional") || v == "delivery";
    match e {
        Element::Node(n) => n.tags().any(special),
        Element::DenseNode(n) => n.tags().any(special),
        Element::Way(w) => w.tags().any(|(k, _)| k.ends_with(":conditional")),
        Element::Relation(r) => r.tags().any(|(k, v)| {
            k == "type"
                && (matches!(v, "connectivity" | "restriction") || v.starts_with("restriction:"))
        }),
    }
}
