//! Read both sides of an edit before deciding which roads need new segments.
use super::{Import, update::Patch};
use crate::Changes;
use anyhow::Result;
use reroute_osm::{Index, Keys, Kind, RULES, Snapshot};
use reroute_route_core::access::Tags;

fn speed_edits(
    old: &reroute_osm::Objects,
    batch: &Changes,
) -> Option<std::collections::BTreeMap<i64, reroute_route_core::access::Facts>> {
    if !batch.nodes.is_empty() || !batch.relations.is_empty() || batch.ways.is_empty() {
        return None;
    }
    batch
        .ways
        .iter()
        .map(|(&id, object)| {
            let prior = old.get(&(Kind::Way, id))?;
            let next = object.as_ref()?;
            let unchanged = prior.refs == next.refs
                && prior
                    .tags
                    .iter()
                    .filter(|(k, _)| *k != "maxspeed")
                    .eq(next.tags.iter().filter(|(k, _)| *k != "maxspeed"));
            unchanged.then(|| (id, Tags(&next.tags()).facts()))
        })
        .collect()
}

impl Patch {
    pub(super) fn indexed(
        &mut self,
        idx: &mut Index,
        history: &mut super::update::History<'_>,
        batch: Changes,
        import: &mut Import<'_>,
        previous: &mut reroute_route_core::Graph,
    ) -> Result<bool> {
        let edits = batch
            .entries()
            .map(|(k, _)| k)
            .filter(|(k, _)| *k != Kind::Node)
            .collect();
        let old = Snapshot {
            index: idx,
            changes: history.prior(),
        }
        .objects(&edits)?;
        // Rejoin incomplete extracts so a missing reference on an edited road
        // still fails before publication.
        if self.dirty.is_empty()
            && previous.diagnostics().missing_refs == 0
            && let Some(edits) = speed_edits(&old, &batch)
            && previous.patch_speed_limits(&edits)?
        {
            history.apply(batch);
            return Ok(true);
        }
        self.previous_rules = Some(crate::restriction::Edited::capture(&batch, &old));
        self.dirty.extend(batch.nodes.keys());
        for o in old.values().chain(batch.entries().filter_map(|(_, o)| o)) {
            self.dirty.extend(&o.refs);
            self.dirty.extend(
                o.members
                    .iter()
                    .filter_map(|(role, kind, id)| (role == "via" && kind == "node").then_some(id)),
            );
        }
        let changes = history.apply(batch);
        let dirty = self.dirty.iter().map(|&id| (Kind::Node, id)).collect();
        let mut snapshot = Snapshot {
            index: idx,
            changes,
        };
        let mut candidates: Keys = snapshot
            .parents(&dirty)?
            .into_iter()
            .filter(|(k, _)| *k == Kind::Way)
            .collect();
        candidates.extend(self.recut.iter().map(|&id| (Kind::Way, id)));
        let mut roads = Keys::new();
        // Keep way order stable across page layouts and bound decoded payloads.
        while !candidates.is_empty() {
            let keys = std::iter::from_fn(|| candidates.pop_first())
                .take(4096)
                .collect();
            for (key @ (_, id), w) in snapshot.objects(&keys)? {
                roads.insert(key);
                self.way(import, id, w.refs.iter().copied(), Tags(&w.tags()))?;
            }
        }
        let mut needed: Keys = self.needed.iter().map(|&id| (Kind::Node, id)).collect();
        while !needed.is_empty() {
            let keys = std::iter::from_fn(|| needed.pop_first())
                .take(16384)
                .collect();
            for ((_, id), n) in snapshot.objects(&keys)? {
                import.node(id, n.lat, n.lon, Tags(&n.tags()), true)?;
            }
        }
        self.rules(idx, changes, &roads, import)?;
        tracing::info!(
            blocks = idx.blocks_read,
            bytes = idx.bytes_read,
            "read indexed source"
        );
        Ok(false)
    }
    fn rules(
        &self,
        idx: &mut Index,
        changes: &dyn reroute_osm::Overlay,
        roads: &Keys,
        import: &mut Import<'_>,
    ) -> Result<()> {
        // Even unchanged relations determine via nodes, import diagnostics and
        // the order of the published rules (base first, then overlay).
        let mut context = idx.context(RULES)?;
        let mut extras = Vec::new();
        let mut collect = |(key @ (kind, id), object): reroute_osm::Record| {
            match kind {
                Kind::Node => context.nodes.remove(&id),
                Kind::Way => context.ways.remove(&id),
                Kind::Relation => context.relations.remove(&id),
            };
            if let Some(o) = object {
                let relevant = match kind {
                    Kind::Node => o
                        .tags
                        .iter()
                        .any(|(k, v)| k.ends_with(":conditional") || v == "delivery"),
                    Kind::Way => o.tags.keys().any(|k| k.ends_with(":conditional")),
                    Kind::Relation => o.tags.get("type").is_some_and(|v| {
                        matches!(v.as_str(), "restriction" | "connectivity")
                            || v.starts_with("restriction:")
                    }),
                };
                if relevant {
                    extras.push((key, o));
                }
            }
        };
        if let Some(reader) = changes.indexed() {
            reader.fingerprint_with(idx.source(), collect)?;
        } else {
            for row in changes.records()? {
                collect(row?);
            }
        }
        let base = context
            .entries()
            .filter_map(|(key, o)| o.map(|obj| (key, obj)));
        for ((kind, id), o) in base.chain(extras.iter().map(|(key, obj)| (*key, obj))) {
            let pairs = o.tags();
            let tags = Tags(&pairs);
            match kind {
                Kind::Node if !self.needed.contains(&id) => {
                    import.node(id, o.lat, o.lon, tags, false)?;
                }
                Kind::Way
                    if !roads.contains(&(kind, id))
                        && (tags.get("highway").is_some() || tags.ferry())
                        && tags.conditional() =>
                {
                    import.builder.diagnostics.conditional_objects += 1;
                }
                Kind::Relation => import.relation(id, o.members(), tags),
                _ => {}
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use reroute_osm::{Object, Objects};

    #[test]
    fn speed_edits_require_unchanged_references_and_other_tags() {
        let mut road = Object {
            refs: vec![1, 2, 3],
            tags: [("highway".into(), "primary".into())].into(),
            ..Object::default()
        };
        let old = Objects::from([((Kind::Way, 7), road.clone())]);
        let eligible = |way: &Object| {
            let batch = Changes {
                ways: [(7, Some(way.clone()))].into(),
                ..Changes::default()
            };
            speed_edits(&old, &batch).is_some()
        };
        road.tags.insert("maxspeed".into(), "50".into());
        assert!(eligible(&road));
        road.refs.reverse();
        assert!(!eligible(&road));
        road.refs.reverse();
        road.tags.insert("access".into(), "private".into());
        assert!(!eligible(&road));
    }
}
