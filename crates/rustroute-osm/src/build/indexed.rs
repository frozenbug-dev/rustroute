//! Read both sides of an edit before deciding which roads need new segments.
use super::{Import, update::Patch};
use crate::Changes;
use anyhow::Result;
use reroute_engine::{Index, Keys, Kind, RULES, Snapshot};
use rustroute_core::access::Tags;

impl Patch {
    pub(super) fn indexed(
        &mut self,
        idx: &mut Index,
        changes: &mut Changes,
        batch: Changes,
        import: &mut Import<'_>,
    ) -> Result<()> {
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
        Ok(())
    }
}
