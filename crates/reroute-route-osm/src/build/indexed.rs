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
        changes: &mut Changes,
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
            changes,
        }
        .objects(&edits)?;
        // Rejoin incomplete extracts so a missing reference on an edited road
        // still fails before publication.
        if previous.diagnostics().missing_refs == 0
            && let Some(edits) = speed_edits(&old, &batch)
            && previous.patch_speed_limits(&edits)?
        {
            changes.merge(batch);
            return Ok(true);
        }
        self.dirty.extend(batch.nodes.keys());
        for o in old.values().chain(batch.entries().filter_map(|(_, o)| o)) {
            self.dirty.extend(&o.refs);
            self.dirty.extend(
                o.members
                    .iter()
                    .filter_map(|(role, kind, id)| (role == "via" && kind == "node").then_some(id)),
            );
        }
        changes.merge(batch);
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
        let roads = snapshot.objects(&candidates)?;
        for (&(_, id), w) in &roads {
            self.way(import, id, w.refs.iter().copied(), Tags(&w.tags()))?;
        }
        let needed = self.needed.iter().map(|&id| (Kind::Node, id)).collect();
        for ((_, id), n) in snapshot.objects(&needed)? {
            import.node(id, n.lat, n.lon, Tags(&n.tags()), true)?;
        }
        // These rules are re-resolved against the spliced graph, including unchanged roads.
        let context = idx.context(RULES)?;
        for (&id, n) in context
            .nodes
            .iter()
            .filter(|(id, _)| !changes.nodes.contains_key(id))
            .chain(&changes.nodes)
        {
            if !self.needed.contains(&id)
                && let Some(n) = n
            {
                import.node(id, n.lat, n.lon, Tags(&n.tags()), false)?;
            }
        }
        for (&id, w) in context
            .ways
            .iter()
            .filter(|(id, _)| !changes.ways.contains_key(id))
            .chain(&changes.ways)
        {
            if !roads.contains_key(&(Kind::Way, id))
                && let Some(w) = w
            {
                let pairs = w.tags();
                let tags = Tags(&pairs);
                if (tags.get("highway").is_some() || tags.ferry()) && tags.conditional() {
                    import.builder.diagnostics.conditional_objects += 1;
                }
            }
        }
        for (&id, r) in context
            .relations
            .iter()
            .filter(|(id, _)| !changes.relations.contains_key(id))
            .chain(&changes.relations)
        {
            if let Some(r) = r {
                import.relation(id, r.members(), Tags(&r.tags()));
            }
        }
        tracing::info!(
            blocks = idx.blocks_read,
            bytes = idx.bytes_read,
            "read indexed source"
        );
        Ok(false)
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
