//! Summaries for road class and shape reuse. A way edit usually touches
//! only a handful of classes even on graphs with millions of distinct names.

use crate::Graph;
use anyhow::{Result, ensure};
use bytemuck::{Pod, Zeroable};
use std::{
    borrow::Cow,
    collections::BTreeMap,
    io::{Read, Write},
};

#[derive(Clone, Copy, Debug, Pod, Zeroable)]
#[repr(C)]
pub(super) struct Class {
    pub(super) first_way: i64,
    segments: u32,
    pub(super) group: u32,
}

impl Class {
    // Every live segment occupies at least two of the u32::MAX shape slots.
    // The top bit records that first_way is a lower bound, not an example.
    const LOWER_BOUND: u32 = 1 << 31;

    pub(super) fn count(&self) -> u32 {
        self.segments & !Self::LOWER_BOUND
    }

    pub(super) fn deferred(self) -> bool {
        self.segments & Self::LOWER_BOUND != 0
    }

    fn remove(&mut self, way: i64) {
        self.segments -= 1;
        if way == self.first_way {
            self.segments |= Self::LOWER_BOUND;
        }
    }

    fn add(&mut self, way: i64) {
        if way <= self.first_way {
            self.first_way = way;
            self.segments = self.count();
        }
        self.segments += 1;
    }
}

impl Default for Class {
    fn default() -> Self {
        Self {
            first_way: i64::MAX,
            segments: 0,
            group: 0,
        }
    }
}

#[derive(Clone, Debug)]
pub(super) struct Usage {
    live_points: u64,
    // Class zero is reserved for unclassified segments.
    pub(super) classes: Vec<Class>,
}

impl Usage {
    pub(super) fn build(graph: &Graph) -> Self {
        Self::from_rows(graph.segments(), graph.data.classes.len())
    }

    fn from_rows(segments: &[crate::Segment], class_count: usize) -> Self {
        let mut classes = vec![Class::default(); class_count + 1];
        let mut live_points = 0;
        for s in segments {
            if s.retired() {
                continue;
            }
            live_points += u64::from(s.span.last - s.span.first) + 1;
            let class = &mut classes[s.class as usize];
            class.add(s.span.way);
            class.group = s.group;
        }
        Self {
            live_points,
            classes,
        }
    }

    pub(super) fn read(file: &mut impl Read, graph: &Graph) -> Result<Self> {
        let mut bytes = [0; 8];
        file.read_exact(&mut bytes)?;
        let live_points = u64::from_le_bytes(bytes);
        let mut classes = vec![Class::zeroed(); graph.data.classes.len() + 1];
        file.read_exact(bytemuck::cast_slice_mut(&mut classes))?;
        let mut active = 0;
        for c in &classes {
            ensure!(
                c.group as usize <= graph.groups.len(),
                "invalid road class group"
            );
            active += u64::from(c.count());
        }
        ensure!(
            live_points <= graph.data.points.len() as u64
                && active <= graph.segments().len() as u64
                && 2 * active <= live_points,
            "invalid road class summary"
        );
        Ok(Self {
            live_points,
            classes,
        })
    }

    pub(super) fn write(&self, file: &mut impl Write) -> Result<()> {
        file.write_all(&self.live_points.to_le_bytes())?;
        file.write_all(bytemuck::cast_slice(&self.classes))?;
        Ok(())
    }
}

/// Statistics for the segments that survive the edit unchanged.
pub(super) struct Retained<'a> {
    recut: &'a [usize],
    original: Cow<'a, Usage>,
    touched: BTreeMap<u32, Class>,
    pub(super) used: Vec<bool>,
    pub(super) kept: u64,
}

/// Reassignments for surviving segments when a tail class or group
/// moves into an earlier hole.
pub(super) struct Plan {
    usage: Usage,
    groups: Vec<crate::policy_groups::Group>,
    moved: Vec<(usize, u32)>,
}

impl<'a> Retained<'a> {
    pub(super) fn new(old: &'a Graph, recut: &'a [usize]) -> Self {
        Self::from_rows(
            old.segments(),
            old.data.classes.len(),
            old.data.summaries.as_ref(),
            recut,
        )
    }

    // Only the touched classes need intermediate copies. The original and
    // final summaries can each be hundreds of megabytes on a planet graph.
    pub(super) fn from_rows(
        segments: &[crate::Segment],
        class_count: usize,
        cached: Option<&'a crate::incremental::Summaries>,
        recut: &'a [usize],
    ) -> Self {
        debug_assert!(recut.is_sorted());
        let original = cached.map_or_else(
            || {
                tracing::info!("rebuilding missing road class summary");
                Cow::Owned(Usage::from_rows(segments, class_count))
            },
            |summary| Cow::Borrowed(&summary.classes),
        );
        let mut kept = original.live_points;
        let mut used: Vec<_> = original.classes.iter().map(|c| c.count() != 0).collect();
        let mut touched = BTreeMap::new();
        for &i in recut {
            let s = &segments[i];
            kept -= u64::from(s.span.last - s.span.first) + 1;
            let c = touched
                .entry(s.class)
                .or_insert(original.classes[s.class as usize]);
            c.remove(s.span.way);
            used[s.class as usize] = c.count() != 0;
        }
        Self {
            recut,
            original,
            touched,
            used,
            kept,
        }
    }

    // A named street may be split into ways with very different OSM IDs.
    // Probe nearby segments in geographic order first. The exact count proves
    // we found every reference even when that street crosses cell boundaries.
    fn nearby(&self, old: &Graph, class: u32, budget: &mut usize) -> Option<Vec<usize>> {
        let start = self.first(class);
        let count = self.remaining(class) as usize;
        let anchor = old
            .way_rows(start)
            .find(|&i| old.segments()[i].class == class)?;
        let radius = 8192;
        let region = anchor.saturating_sub(radius)..(anchor + radius).min(old.segments().len());
        if region.len() > *budget || count > region.len() {
            return None;
        }
        *budget -= region.len();
        let rows: Vec<_> = region.filter(|&i| self.survives(old, i, class)).collect();
        (rows.len() == count).then_some(rows)
    }

    fn first(&self, class: u32) -> i64 {
        self.original.classes[class as usize].first_way
    }

    fn remaining(&self, class: u32) -> u32 {
        self.touched
            .get(&class)
            .unwrap_or(&self.original.classes[class as usize])
            .count()
    }

    fn survives(&self, old: &Graph, i: usize, class: u32) -> bool {
        let s = &old.segments()[i];
        !s.retired() && s.class == class && self.recut.binary_search(&i).is_err()
    }

    // For widespread classes the next example may be far away geographically,
    // but close in OSM order. Limit scattered reads across the whole update.
    fn successors<'g>(
        &'g self,
        old: &'g Graph,
        class: u32,
        budget: &'g mut usize,
    ) -> impl Iterator<Item = usize> + 'g {
        crate::rows_starting_at(
            old.segments(),
            old.way_order.as_ref(),
            self.first(class),
            |s| s.span.way,
        )
        .take_while(|_| {
            if *budget == 0 {
                return false;
            }
            *budget -= 1;
            true
        })
        .filter(move |&i| self.survives(old, i, class))
    }

    // A recut street may straddle a higher-level cell boundary. Try up to
    // four wider windows (48 MiB each) around its removed segments. Cover
    // the gaps in file order only if witnesses are still missing. A segment
    // must count exactly once, including where two windows would overlap.
    fn recover_examples(
        &self,
        old: &Graph,
        classes: &mut [Class],
        groups: &mut [crate::policy_groups::Group],
        mut missing: BTreeMap<u32, (u32, u32)>,
    ) -> Option<()> {
        if missing.is_empty() {
            return Some(());
        }
        let mut probes = Vec::new();
        let mut gaps = Vec::new();
        let mut end = 0;
        let radius = 1 << 19;
        for &i in self.recut {
            if i < end || !missing.contains_key(&old.segments()[i].class) {
                continue;
            }
            let start = end.max(i.saturating_sub(radius));
            gaps.push(end..start);
            end = (i + radius).min(old.segments().len());
            probes.push(start..end);
            if probes.len() == 4 {
                break;
            }
        }
        gaps.push(end..old.segments().len());
        for range in probes.into_iter().chain(gaps) {
            for i in range {
                let s = &old.segments()[i];
                if let Some((id, left)) = missing.get_mut(&s.class)
                    && !s.retired()
                    && self.recut.binary_search(&i).is_err()
                {
                    let c = &mut classes[*id as usize];
                    c.first_way = c.first_way.min(s.span.way);
                    *left -= 1;
                    if *left == 0 {
                        c.segments = c.count();
                        let group = &mut groups[c.group as usize - 1];
                        group.first_way = group.first_way.min(c.first_way);
                        missing.remove(&s.class);
                        if missing.is_empty() {
                            return Some(());
                        }
                    }
                }
            }
        }
        None
    }

    pub(super) fn plan(
        &self,
        old: &Graph,
        tags: &crate::tags::TagStore,
        before: &[u32],
        changes: impl Iterator<Item = (u32, i64)>,
        added_points: usize,
    ) -> Option<Plan> {
        let mut classes = vec![Class::default(); tags.len() + 1];
        for ((c, &id), &used) in self.original.classes.iter().zip(before).zip(&self.used) {
            if used {
                classes[id as usize] = *c;
            }
        }
        for (&id, &c) in &self.touched {
            if c.count() != 0 {
                classes[before[id as usize] as usize] = c;
            }
        }
        let mut inserted = BTreeMap::<u32, i64>::new();
        for (id, way) in changes {
            let c = &mut classes[id as usize];
            c.add(way);
            if c.deferred() {
                let first = inserted.entry(id).or_insert(way);
                *first = (*first).min(way);
            }
        }
        let mut budget = 65_536;
        let mut nearby = 1 << 20;
        let mut groups = crate::policy_groups::restore(tags, &mut classes, &old.groups, |i| {
            self.used.get(i) == Some(&true) && before[i] as usize == i
        });
        let mut moved = Vec::new();
        let mut pending = Vec::new();
        for (i, (c, &id)) in self.original.classes.iter().zip(before).enumerate().skip(1) {
            if !self.used[i] {
                continue;
            }
            let current = &classes[id as usize];
            if current.deferred() {
                pending.push((current.first_way, i as u32, id));
            }
            if id as usize == i && current.group == c.group {
                continue;
            }
            let c = self.touched.get(&(i as u32)).unwrap_or(c);
            let start = moved.len();
            if let Some(rows) = self.nearby(old, i as u32, &mut nearby) {
                moved.extend(rows.into_iter().map(|row| (row, id)));
            } else {
                moved.extend(
                    self.successors(old, i as u32, &mut budget)
                        .take(c.count() as usize)
                        .map(|row| (row, id)),
                );
            }
            if moved.len() - start != c.count() as usize {
                tracing::info!(
                    class = i,
                    refs = c.count(),
                    found = moved.len() - start,
                    "rebuilding road classes to relocate remaining references"
                );
                return None;
            }
        }
        // A group only needs one exact example. A class that lost its own
        // example cannot beat a known minimum below its lower bound. Recheck
        // deferred classes on every edit, including when another class moves
        // or vanishes, and never publish an unproved example.
        pending.sort_unstable();
        let mut missing = BTreeMap::new();
        for (lower, prior, id) in pending {
            let c = &mut classes[id as usize];
            let group = &mut groups[c.group as usize - 1];
            if lower >= group.first_way {
                continue;
            }
            let next = self
                .nearby(old, prior, &mut nearby)
                .and_then(|rows| rows.into_iter().min_by_key(|&i| old.segments()[i].span.way))
                .or_else(|| self.successors(old, prior, &mut budget).next());
            c.first_way = inserted.get(&id).copied().unwrap_or(i64::MAX);
            let Some(row) = next else {
                // Only the lowest way ID is missing. Keep the relocation
                // plan and find the remaining examples together.
                missing.insert(prior, (id, self.remaining(prior)));
                continue;
            };
            c.first_way = c.first_way.min(old.segments()[row].span.way);
            c.segments = c.count();
            group.first_way = group.first_way.min(c.first_way);
        }
        self.recover_examples(old, &mut classes, &mut groups, missing)?;
        let usage = Usage {
            live_points: self.kept + added_points as u64,
            classes,
        };
        Some(Plan {
            usage,
            groups,
            moved,
        })
    }
}

impl Plan {
    pub(super) fn apply(
        self,
        builder: &mut crate::GraphBuilder,
        changed: impl Iterator<Item = usize>,
    ) -> Result<()> {
        for (i, id) in self.moved {
            let s = &mut builder.segments.edit_range(i..i + 1)?[0];
            s.class = id;
            s.group = self.usage.classes[id as usize].group;
        }
        for i in changed {
            let class = builder.segments[i].class as usize;
            let group = self.usage.classes[class].group;
            if builder.segments[i].group != group {
                builder.segments.edit_range(i..i + 1)?[0].group = group;
            }
        }
        builder.prepared_groups = Some(self.groups);
        if let Some(summaries) = &mut builder.summaries {
            summaries.classes = self.usage;
        } else {
            builder.summaries = Some(crate::incremental::Summaries::new(self.usage));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ALL, Coord, GraphBuilder, Span, access::Facts, tags::TagStore};
    use std::collections::HashSet;

    fn road(name: &str, speed: &str) -> Facts {
        [
            ("highway".into(), "residential".into()),
            ("maxspeed".into(), speed.into()),
            ("name".into(), name.into()),
        ]
        .into()
    }

    fn network(classes: &[Facts], ways: impl Iterator<Item = (i64, u32)>) -> GraphBuilder {
        let mut b = GraphBuilder::default();
        for facts in classes {
            b.add_class(facts).unwrap();
        }
        let a = b.vertex(1, Coord::from_degrees(12.0, 45.0), ALL).unwrap();
        let z = b.vertex(2, Coord::from_degrees(12.1, 45.0), ALL).unwrap();
        for (way, class) in ways {
            b.classified_segment(
                a,
                z,
                Span {
                    way,
                    first: 0,
                    last: 1,
                },
                &[],
                class,
            )
            .unwrap();
        }
        b
    }

    fn check_splice(old: &Graph, new: &Graph, recut: &[i64], expected: &[Facts]) {
        let mut rebuilt = TagStore::default();
        for tags in expected {
            rebuilt.add(tags).unwrap();
        }
        let actual = &new.data.classes;
        assert_eq!(&*actual.tags, &*rebuilt.tags);
        assert_eq!(&*actual.ends, &*rebuilt.ends);
        assert_eq!(&*actual.pair_ends, &*rebuilt.pair_ends);
        assert_eq!(&*actual.bytes, &*rebuilt.bytes);

        let mut reference = new.segments().to_vec();
        for (s, prior) in reference.iter_mut().zip(old.segments()) {
            s.group = if recut.contains(&prior.span.way) {
                0
            } else {
                prior.group
            };
        }
        let groups = crate::policy_groups::group(&rebuilt, &mut reference, Some(old));
        assert_eq!(
            bytemuck::cast_slice::<_, u8>(&groups),
            bytemuck::cast_slice::<_, u8>(&new.groups)
        );
        for (i, (a, b)) in reference.iter().zip(new.segments()).enumerate() {
            assert_eq!(bytemuck::bytes_of(a), bytemuck::bytes_of(b), "segment {i}");
        }
        let mut bytes = vec![];
        new.data
            .summaries
            .as_ref()
            .unwrap()
            .classes
            .write(&mut bytes)
            .unwrap();
        let mut expected = vec![];
        Usage::build(new).write(&mut expected).unwrap();
        assert_eq!(bytes, expected);
    }

    #[test]
    fn class_and_group_reuse_match_full_reconstruction_across_edits() {
        let classes = [
            road("removed", "20"),
            road("a", "40"),
            road("b", "40"),
            road("tail", "60"),
        ];
        let ways = [(10, 1), (11, 2), (12, 2), (13, 3), (14, 4), (15, 4)]
            .into_iter()
            .chain((20..120).map(|id| (id, 3)));
        let mut old = network(&classes, ways).build().unwrap();
        let mut bytes = Vec::new();
        old.write_update_summary(&mut bytes).unwrap();
        old.read_update_summary(&bytes[..]).unwrap();

        // Both the last class and the last policy group move into the first
        // slot. All ways using those numbers must follow them.
        let deleted = GraphBuilder::default()
            .splice(&old, &HashSet::from([10]), &HashSet::new())
            .unwrap();
        assert_eq!(deleted.way_segments(14).next().unwrap().1.class, 1);
        assert_eq!(deleted.way_segments(15).next().unwrap().1.class, 1);
        let mut expected = vec![classes[3].clone(), classes[1].clone(), classes[2].clone()];
        check_splice(&old, &deleted, &[10], &expected);

        // A new name shares a policy with an existing class. The old class
        // still exists, but its previous lowest way was just recut.
        let fresh = road("new", "60");
        let patch = network(std::slice::from_ref(&fresh), std::iter::once((11, 1)));
        let edited = patch
            .splice(&deleted, &HashSet::from([11]), &HashSet::new())
            .unwrap();
        expected.push(fresh);
        check_splice(&deleted, &edited, &[11], &expected);
    }

    #[test]
    fn deferred_class_example_cannot_become_a_group_example_after_another_edit() {
        let classes = [road("a", "30"), road("b", "30"), road("c", "60")];
        let ways = [(10, 1), (20, 2), (80_040, 2), (55, 1)]
            .into_iter()
            .chain((100..66_100).map(|id| (id, 3)));
        let old = network(&classes, ways).build().unwrap();

        // Dropping b's first way leaves the group's lower example on a.
        let mut first = GraphBuilder::default()
            .splice(&old, &HashSet::from([20]), &HashSet::new())
            .unwrap();
        let mut bytes = vec![];
        first.write_update_summary(&mut bytes).unwrap();
        first.read_update_summary(&bytes[..]).unwrap();
        let b = first.data.summaries.as_ref().unwrap().classes.classes[2];
        assert_eq!(b.count(), 1);
        assert!(b.deferred());
        assert_eq!(first.groups[0].first_way, 10);

        // A different class now provides the exact minimum at b's lower
        // bound. Equality does not turn b's old example back into a witness.
        let patch = network(&classes[..1], std::iter::once((20, 1)));
        let second = patch
            .splice(&first, &HashSet::from([10, 20]), &HashSet::new())
            .unwrap();
        assert_eq!(second.groups[0].first_way, 20);
        assert!(second.data.summaries.as_ref().unwrap().classes.classes[2].deferred());

        // Losing that witness forces resolution. No b segment was recut in
        // this batch and its survivor is beyond the OSM probe limit. The
        // inserted b way must still win when scanning the remaining rows.
        let patch = network(&classes[1..2], std::iter::once((30, 1)));
        let third = patch
            .splice(&second, &HashSet::from([20, 30]), &HashSet::new())
            .unwrap();
        assert_eq!(third.groups[0].first_way, 30);
        check_splice(&second, &third, &[20, 30], &classes);
    }

    #[test]
    fn distant_examples_keep_the_relocation_plan_after_both_probe_budgets_run_out() {
        let classes = [road("a", "30"), road("b", "40"), road("c", "60")];
        // The surviving ways lie beyond the street's local range and the
        // bounded scan in OSM order. Neither order gives a usable shortcut.
        let ways = [(10, 1), (11, 2)]
            .into_iter()
            .chain((12..66_000).map(|id| (id, 3)))
            .chain([(80_100, 1), (70_500, 1), (71_000, 2)]);
        let old = network(&classes, ways).build().unwrap();
        let patch = network(&classes[1..2], std::iter::once((70_250, 1)));
        let new = patch
            .splice(&old, &HashSet::from([10, 11, 70_250]), &HashSet::new())
            .unwrap();
        // The second survivor wins for a, the inserted way for b. A full
        // reconstruction also knows these minima but discards the summary.
        assert_eq!(new.groups[0].first_way, 70_500);
        assert_eq!(new.groups[1].first_way, 70_250);
        check_splice(&old, &new, &[10, 11, 70_250], &classes);
    }

    #[test]
    fn same_numbered_replacement_can_change_group_context() {
        let a = road("a", "30");
        let b = road("b", "30");
        let old = network(
            &[a, b.clone()],
            std::iter::once((10, 1)).chain((20..120).map(|id| (id, 2))),
        )
        .build()
        .unwrap();
        assert_eq!(old.groups[0].contextual, 0);
        let fresh = road("delivery", "30");
        let patch = network(std::slice::from_ref(&fresh), std::iter::once((10, 1)));
        let new = patch
            .splice(&old, &HashSet::from([10]), &HashSet::new())
            .unwrap();
        assert_eq!(new.groups[0].contextual, 1);
        check_splice(&old, &new, &[10], &[fresh, b]);
    }
}
