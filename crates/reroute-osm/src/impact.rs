//! Reconstruct both sides of changed OSM geometry for downstream renderers.
use crate::{Index, Key, Keys, Kind, Objects, Overlay, Snapshot};
use anyhow::{Result, ensure};
use serde::Serialize;

#[derive(Debug, Serialize)]
pub struct Impact {
    /// Changed IDs and all their direct or transitive parents on either side.
    pub affected: Keys,
    pub before: Geometry,
    pub after: Geometry,
}
#[derive(Debug, Serialize)]
pub struct Geometry {
    /// Keyed objects include unchanged children needed to assemble lines and polygons.
    pub objects: Vec<(Key, crate::Object)>,
    /// An absent root may have been created or deleted. Missing members can signal clipping.
    pub absent: Keys,
}
impl Snapshot<'_> {
    fn geometry(&mut self, keys: &Keys, limit: usize, relations: &[String]) -> Result<Geometry> {
        let mut pending = keys.clone();
        let mut seen = keys.clone();
        let mut objects = Objects::new();
        let mut absent = Keys::new();
        while !pending.is_empty() {
            ensure!(
                seen.len() <= limit,
                "geometry expansion exceeds {limit} objects"
            );
            let found = self.objects(&pending)?;
            absent.extend(pending.iter().filter(|k| !found.contains_key(k)));
            pending.clear();
            for (&(kind, _), object) in &found {
                // Keep the relation itself available to inspect old and new tags.
                // A style that ignores this type does not need its member geometries.
                if kind == Kind::Relation
                    && !relations.is_empty()
                    && !object
                        .tags
                        .get("type")
                        .is_some_and(|ty| relations.contains(ty))
                {
                    continue;
                }
                for child in object.children() {
                    if seen.insert(child) {
                        ensure!(
                            seen.len() <= limit,
                            "geometry expansion exceeds {limit} objects"
                        );
                        pending.insert(child);
                    }
                }
            }
            objects.extend(found);
        }
        Ok(Geometry {
            objects: objects.into_iter().collect(),
            absent,
        })
    }
}
impl Index {
    /// Include parents that lost their last member and tiles that only lose features.
    /// A renderer must still expand style-dependent neighbours and buffered coverage.
    pub fn impact(
        &mut self,
        before: &dyn Overlay,
        after: &dyn Overlay,
        edited: &Keys,
        limit: usize,
        relations: &[String],
    ) -> Result<Impact> {
        ensure!(edited.len() <= limit, "too many edits");
        let mut affected = Keys::new();
        for changes in [before, after] {
            let mut view = Snapshot {
                index: self,
                changes,
            };
            let seen = view.ancestors(edited, limit)?;
            affected.extend(seen);
        }
        let before = Snapshot {
            index: self,
            changes: before,
        }
        .geometry(&affected, limit, relations)?;
        let after = Snapshot {
            index: self,
            changes: after,
        }
        .geometry(&affected, limit, relations)?;
        Ok(Impact {
            affected,
            before,
            after,
        })
    }
}
