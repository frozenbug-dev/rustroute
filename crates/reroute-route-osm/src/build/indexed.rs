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
        if previous.diagnostics().missing_refs == 0
            && let Some(edits) = speed_edits(&old, &batch)
            && previous.patch_speed_limits(&edits)?
        {
            history.apply(batch);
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
        let roads = snapshot.objects(&candidates)?;
        for (&(_, id), w) in &roads {
            self.way(import, id, w.refs.iter().copied(), Tags(&w.tags()))?;
        }
        let needed = self.needed.iter().map(|&id| (Kind::Node, id)).collect();
        for ((_, id), n) in snapshot.objects(&needed)? {
            import.node(id, n.lat, n.lon, Tags(&n.tags()), true)?;
        }
        // These rules are re-resolved against the spliced graph, including unchanged roads.
        let mut context = idx.context(RULES)?;
        for row in changes.records()? {
            let ((kind, id), _) = row?;
            match kind {
                Kind::Node => context.nodes.remove(&id),
                Kind::Way => context.ways.remove(&id),
                Kind::Relation => context.relations.remove(&id),
            };
        }
        let base = context.entries().map(|(key, o)| Ok((key, o.cloned())));
        for row in base.chain(changes.records()?) {
            let ((kind, id), Some(o)) = row? else {
                continue;
            };
            let pairs = o.tags();
            let tags = Tags(&pairs);
            match kind {
                Kind::Node if !self.needed.contains(&id) => {
                    import.node(id, o.lat, o.lon, tags, false)?;
                }
                Kind::Way
                    if !roads.contains_key(&(kind, id))
                        && (tags.get("highway").is_some() || tags.ferry())
                        && tags.conditional() =>
                {
                    import.builder.diagnostics.conditional_objects += 1;
                }
                Kind::Relation => import.relation(id, o.members(), tags),
                _ => {}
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
