//! Resolve relation members against the final, directed source spans.
use osmpbf::RelMemberType;
use reroute_route_core::access::{MODES, Tags, modes};
use reroute_route_core::{
    ArcId, Diagnostics, Graph, Mode, Restriction, SegmentId, TurnCondition, VertexId,
};
use std::collections::{HashMap, HashSet};

#[derive(Debug)]
pub(super) struct Raw {
    id: i64,
    from: Vec<i64>,
    to: Vec<i64>,
    pub via_node: Option<i64>,
    via: Vec<i64>,
    only: bool,
    u_turn: bool,
    modes: u8,
    condition: Option<Box<TurnCondition>>,
}

fn restriction_value(tags: Tags<'_>, mode: Mode, applicable: u8) -> (Option<&str>, Option<&str>) {
    let keys: &[&str] = match mode {
        Mode::Car => &[
            "restriction:motorcar",
            "restriction:motor_vehicle",
            "restriction:vehicle",
        ],
        Mode::Bike => &["restriction:bicycle", "restriction:vehicle"],
        Mode::Walk => &["restriction:foot"],
    };
    let mut conditional = None;
    for &k in keys
        .iter()
        .chain((applicable & mode.bit() != 0).then_some(&"restriction"))
    {
        conditional = conditional.or_else(|| {
            tags.0
                .iter()
                .find(|t| t.0.strip_suffix(":conditional") == Some(k))
                .map(|t| t.1)
        });
        if let Some(value) = tags.get(k) {
            return (Some(value), conditional);
        }
    }
    (None, conditional)
}

// Support switching a single restriction on and off, including conditional-only relations.
fn turn_kind<'a>(base: Option<&'a str>, clauses: Option<&'a str>) -> Option<&'a str> {
    let mut kind = base.filter(|v| *v != "none");
    if let Some(text) = clauses {
        for clause in text.split(';') {
            let value = clause.split_once('@')?.0.trim();
            if value != "none" {
                if kind.is_some_and(|k| k != value) {
                    return None;
                }
                kind = Some(value);
            }
        }
    }
    kind.or(base)
}

pub(super) fn collect<'a>(
    id: i64,
    members: impl Iterator<Item = (Option<&'a str>, RelMemberType, i64)>,
    tags: Tags<'_>,
    out: &mut Vec<Raw>,
    d: &mut Diagnostics,
) {
    let Some(kind) = tags.get("type") else { return };
    if kind != "restriction" && !kind.starts_with("restriction:") {
        return;
    }
    if tags.conditional() {
        d.conditional_objects += 1;
    }
    let mut from = vec![];
    let mut to = vec![];
    let mut via = vec![];
    let mut via_node = None;
    for (role, ty, member) in members {
        match (role, ty) {
            (Some("from"), RelMemberType::Way) => from.push(member),
            (Some("to"), RelMemberType::Way) => to.push(member),
            (Some("via"), RelMemberType::Way) => via.push(member),
            (Some("via"), RelMemberType::Node) if via_node.is_none() => {
                via_node = Some(member);
            }
            (Some("from" | "to" | "via"), _) => {
                d.unsupported_restrictions += 1;
                return;
            }
            _ => (),
        }
    }
    if from.is_empty() || to.is_empty() || via_node.is_some() != via.is_empty() {
        d.unsupported_restrictions += 1;
        return;
    }
    let except = tags
        .get("except")
        .unwrap_or("")
        .split(';')
        .fold(0, |mask, k| mask | modes(k.trim()));
    let applicable = kind
        .strip_prefix("restriction:")
        .map_or(Mode::Car.bit() | Mode::Bike.bit(), modes);
    let mut recognized = false;
    let mut unsupported = false;
    let first = out.len();
    for mode in MODES {
        if mode.bit() & except != 0 {
            continue;
        }
        let (base, clauses) = restriction_value(tags, mode, applicable);
        let value = if let Some(value) = turn_kind(base, clauses) {
            value
        } else {
            unsupported |= clauses.is_some();
            let Some(value) = base else { continue };
            value
        };
        let condition = clauses
            .filter(|_| turn_kind(base, clauses).is_some())
            .map(|raw| {
                Box::new(TurnCondition {
                    clauses: raw.to_owned(),
                    default_active: base == Some(value),
                    timezone: tags.get("timezone").map(str::to_owned),
                })
            });
        if value == "none" {
            recognized = true;
            continue;
        }
        if !supported(value) {
            unsupported = true;
            continue;
        }
        recognized = true;
        let only = value.starts_with("only_");
        let u_turn = value.ends_with("u_turn");
        if let Some(rule) = out[first..]
            .iter_mut()
            .find(|r| r.only == only && r.u_turn == u_turn && r.condition == condition)
        {
            rule.modes |= mode.bit();
            continue;
        }
        out.push(Raw {
            id,
            from: from.clone(),
            to: to.clone(),
            via: via.clone(),
            via_node,
            only,
            u_turn,
            modes: mode.bit(),
            condition,
        });
    }
    if !recognized || unsupported {
        d.unsupported_restrictions += 1;
    }
}

fn candidate_starts(graph: &Graph, way: i64) -> impl Iterator<Item = ArcId> + '_ {
    graph.way_segments(way).flat_map(|(i, s)| {
        [false, true]
            .into_iter()
            .filter(move |&rev| s.speeds[usize::from(rev)] != [0; 3])
            .map(move |rev| SegmentId(i as u32).arc(rev))
    })
}

fn head(graph: &Graph, a: ArcId) -> VertexId {
    graph.segments()[a.segment().0 as usize].ends(a.reverse()).1
}

impl Raw {
    fn resolve(&self, graph: &Graph, out: &mut Vec<Restriction>) -> bool {
        let starts = self
            .from
            .iter()
            .flat_map(|&way| candidate_starts(graph, way));
        resolve_one(graph, self, starts, out)
    }

    fn emit(&self, arcs: Vec<ArcId>) -> Restriction {
        Restriction {
            relation: self.id,
            condition: self.condition.clone(),
            arcs,
            modes: self.modes,
            only: self.only,
        }
    }

    fn via_node_rules(&self, g: &Graph, start: ArcId, node: i64, out: &mut Vec<Restriction>) {
        let vertex = head(g, start);
        if g.vertices()[vertex.0 as usize].node != node {
            return;
        }
        let from = &g.segments()[start.segment().0 as usize];
        for &end in g.outgoing(vertex) {
            let way = g.segments()[end.segment().0 as usize].span.way;
            if !self.to.contains(&way) {
                continue;
            }
            if way == from.span.way && (end.segment() == start.segment()) != self.u_turn {
                continue;
            }
            out.push(self.emit(vec![start, end]));
        }
    }

    // Follow every internal split on the current via way, or advance to the next
    // member. Never turn around or jump between unrelated occurrences of a node.
    fn via_way_rules(&self, g: &Graph, start: ArcId, out: &mut Vec<Restriction>) -> bool {
        let mut pending = vec![(0, vec![start])];
        let mut visited = 0;
        while let Some((n, path)) = pending.pop() {
            visited += 1;
            if visited > 4096 || path.len() > 1024 {
                return false;
            }
            let last = *path.last().unwrap();
            let prev = &g.segments()[last.segment().0 as usize];
            for &arc in g.outgoing(head(g, last)) {
                let s = &g.segments()[arc.segment().0 as usize];
                let way = s.span.way;
                let next = if self.via.get(n) == Some(&way) {
                    n + 1
                } else if n == self.via.len() && self.to.contains(&way) {
                    let mut full = path.clone();
                    full.push(arc);
                    out.push(self.emit(full));
                    continue;
                } else if n > 0
                    && way == prev.span.way
                    && arc.reverse() == last.reverse()
                    && (if arc.reverse() {
                        prev.span.first == s.span.last
                    } else {
                        prev.span.last == s.span.first
                    })
                {
                    n
                } else {
                    continue;
                };
                let mut extended = path.clone();
                extended.push(arc);
                pending.push((next, extended));
            }
        }
        true
    }
}

fn resolve_one(
    graph: &Graph,
    r: &Raw,
    starts: impl Iterator<Item = ArcId>,
    out: &mut Vec<Restriction>,
) -> bool {
    let initial = out.len();
    for start in starts {
        if let Some(node) = r.via_node {
            r.via_node_rules(graph, start, node, out);
        } else if !r.via_way_rules(graph, start, out) {
            out.truncate(initial);
            break;
        }
    }
    let way_of = |arc: ArcId| graph.segments()[arc.segment().0 as usize].span.way;
    initial == out.len()
        || r.from.iter().any(|id| {
            !out[initial..]
                .iter()
                .any(|rule| way_of(rule.arcs[0]) == *id)
        })
        || r.to.iter().any(|id| {
            !out[initial..]
                .iter()
                .any(|rule| way_of(*rule.arcs.last().unwrap()) == *id)
        })
}

fn report_unresolved(r: &Raw, d: &mut Diagnostics, unresolved: &mut HashSet<i64>) {
    if unresolved.insert(r.id) {
        if d.unresolved_restrictions < 5 {
            tracing::warn!(
                relation = r.id,
                mode_mask = r.modes,
                "unresolved turn restriction"
            );
        }
        d.unresolved_restrictions += 1;
    }
}

pub(super) fn resolve(graph: &Graph, raw: &[Raw]) -> (Vec<Restriction>, Diagnostics) {
    let mut out = vec![];
    let mut d = graph.diagnostics().clone();
    let mut unresolved = HashSet::new();
    for r in raw {
        if r.resolve(graph, &mut out) {
            report_unresolved(r, &mut d, &mut unresolved);
        }
    }
    (out, d)
}

/// Include deleted relations and replacements that are no longer turn rules.
/// The graph only stores a count of unresolved relations, not their IDs.
pub(super) struct Edited {
    ids: HashSet<i64>,
    before: Vec<Raw>,
}

impl Edited {
    pub(super) fn capture(batch: &crate::Changes, old: &reroute_osm::Objects) -> Self {
        let mut before = Vec::new();
        for &id in batch.relations.keys() {
            if let Some(o) = old.get(&(reroute_osm::Kind::Relation, id)) {
                collect(
                    id,
                    o.members(),
                    Tags(&o.tags()),
                    &mut before,
                    &mut Diagnostics::default(),
                );
            }
        }
        Self {
            ids: batch.relations.keys().copied().collect(),
            before,
        }
    }

    pub(super) fn resolve(
        &self,
        previous: &Graph,
        graph: &Graph,
        raw: &[Raw],
        recut: &HashSet<i64>,
    ) -> (Vec<Restriction>, Diagnostics) {
        // Splicing preserves all untouched arc IDs. Only a recut member way
        // or an edited relation can change the set of paths or its completeness.
        let affected = |r: &Raw| {
            r.from
                .iter()
                .chain(&r.via)
                .chain(&r.to)
                .any(|way| recut.contains(way))
        };
        let mut scratch = Vec::new();
        let mut removed = HashSet::new();
        let before = self.before.iter().chain(
            raw.iter()
                .filter(|r| affected(r) && !self.ids.contains(&r.id)),
        );
        for r in before {
            scratch.clear();
            if r.resolve(previous, &mut scratch) {
                removed.insert(r.id);
            }
        }
        let Some(retained) = previous
            .diagnostics()
            .unresolved_restrictions
            .checked_sub(removed.len() as u64)
        else {
            return resolve(graph, raw);
        };

        let mut out = Vec::with_capacity(previous.restrictions().len());
        let mut d = graph.diagnostics().clone();
        let mut unresolved = HashSet::new();
        let rules = previous.restrictions();
        let mut prior = HashMap::with_capacity(rules.len());
        for (index, rule) in rules.iter().enumerate() {
            prior.entry(rule.relation).or_insert(index);
        }
        // A replaced relation moves from the base to the overlay. Follow the
        // new source order even when most restrictions are unchanged.
        for group in raw.chunk_by(|a, b| a.id == b.id) {
            let first = &group[0];
            if self.ids.contains(&first.id) || affected(first) {
                for r in group {
                    if r.resolve(graph, &mut out) {
                        report_unresolved(r, &mut d, &mut unresolved);
                    }
                }
            } else if let Some(&start) = prior.get(&first.id) {
                let mut end = start + 1;
                while end < rules.len() && rules[end].relation == first.id {
                    end += 1;
                }
                if end == start + 1 {
                    out.push(rules[start].clone());
                } else {
                    replay_starts(graph, group, &rules[start..end], &mut out);
                }
            }
        }
        d.unresolved_restrictions += retained;
        (out, d)
    }
}

/// Spatial numbering can change the order of paths within a relation.
/// Revisit only starts that produced a path. Unchanged members guarantee
/// that all other starts still yield nothing, including any unresolved modes.
fn replay_starts(graph: &Graph, group: &[Raw], rules: &[Restriction], out: &mut Vec<Restriction>) {
    for r in group {
        let mut starts: Vec<_> = rules
            .iter()
            .filter(|rule| rule.modes == r.modes)
            .map(|rule| rule.arcs[0])
            .collect();
        starts.sort_unstable();
        starts.dedup();
        let ordered = r.from.iter().flat_map(|&way| {
            starts.iter().copied().filter(move |arc| {
                r.from.len() == 1 || graph.segments()[arc.segment().0 as usize].span.way == way
            })
        });
        resolve_one(graph, r, ordered, out);
    }
}

/// Published graphs are in geographic order. Binary searches for millions of
/// unrelated way IDs can evict the segment table repeatedly. Gather incoming
/// arcs in one sequential pass, then resolve neighbouring junctions together.
pub(super) fn resolve_spatial(graph: &Graph, raw: &[Raw]) -> (Vec<Restriction>, Diagnostics) {
    if raw.is_empty() {
        return resolve(graph, raw);
    }
    let mut starts = HashMap::<i64, Vec<ArcId>>::new();
    // Reject most unrelated ways before touching the larger hash table.
    let mut filter = vec![0u64; raw.len().next_power_of_two().clamp(64, 1 << 19)];
    let bit = |way: i64| 1u64 << (way as u32 & 63);
    let mask = filter.len() - 1;
    let slot = |way: i64| (way as usize >> 6) & mask;
    for &way in raw.iter().flat_map(|r| &r.from) {
        filter[slot(way)] |= bit(way);
        starts.entry(way).or_default();
    }
    for (i, s) in graph.segments().iter().enumerate() {
        let way = s.span.way;
        if filter[slot(way)] & bit(way) == 0 || s.retired() {
            continue;
        }
        if let Some(arcs) = starts.get_mut(&way) {
            for rev in [false, true] {
                if s.speeds[usize::from(rev)] != [0; 3] {
                    arcs.push(SegmentId(i as u32).arc(rev));
                }
            }
        }
    }
    let mut order: Vec<_> = (0..raw.len()).collect();
    order.sort_by_cached_key(|&i| {
        raw[i]
            .from
            .iter()
            .filter_map(|way| starts[way].first())
            .map(|arc| arc.0)
            .min()
    });
    let mut resolved = vec![Vec::new(); raw.len()];
    let mut incomplete = vec![false; raw.len()];
    for i in order {
        let r = &raw[i];
        let arcs = r.from.iter().flat_map(|way| starts[way].iter().copied());
        incomplete[i] = resolve_one(graph, r, arcs, &mut resolved[i]);
    }
    drop(starts);
    // Restore relation, member and direction order for reproducible graph files.
    let mut d = graph.diagnostics().clone();
    let mut unresolved = HashSet::new();
    let mut out = Vec::with_capacity(resolved.iter().map(Vec::len).sum());
    for ((r, missing), rules) in raw.iter().zip(incomplete).zip(resolved) {
        if missing {
            report_unresolved(r, &mut d, &mut unresolved);
        }
        out.extend(rules);
    }
    (out, d)
}

fn supported(value: &str) -> bool {
    matches!(
        value,
        "no_left_turn"
            | "no_right_turn"
            | "no_straight_on"
            | "no_u_turn"
            | "no_entry"
            | "no_exit"
            | "only_left_turn"
            | "only_right_turn"
            | "only_straight_on"
            | "only_u_turn"
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use reroute_osm::{Kind, Object, Objects};
    use reroute_route_core::{ALL, Coord, GraphBuilder, Span};

    fn graph(roads: &[(i64, usize, usize)]) -> Graph {
        let mut builder = GraphBuilder::default();
        let nodes: Vec<_> = (0..=8)
            .map(|node| {
                builder
                    .vertex(
                        node,
                        Coord {
                            lat_e7: 0,
                            lon_e7: node as i32 * 10000,
                        },
                        ALL,
                    )
                    .unwrap()
            })
            .collect();
        for &(way, from, to) in roads {
            builder
                .segment(
                    nodes[from],
                    nodes[to],
                    Span {
                        way,
                        first: 0,
                        last: 1,
                    },
                    &[],
                    [[30; 3], [0; 3]],
                )
                .unwrap();
        }
        builder.build().unwrap()
    }

    fn turn(id: i64, way: i64) -> Raw {
        Raw {
            id,
            from: vec![10],
            to: vec![way],
            via_node: Some(2),
            via: vec![],
            only: false,
            u_turn: false,
            modes: 3,
            condition: None,
        }
    }

    #[test]
    fn indexed_restrictions_keep_unresolved_counts_and_current_source_order() {
        let mut previous = graph(&[(10, 1, 2), (11, 2, 3), (12, 2, 4)]);
        let new = graph(&[(10, 1, 2), (11, 2, 3), (13, 2, 5)]);
        let mut partial = turn(6, 11);
        partial.to.push(13);
        let mut before = vec![
            turn(1, 99),
            turn(2, 11),
            turn(3, 99),
            turn(4, 12),
            turn(5, 11),
            partial,
        ];
        let (rules, diagnostics) = resolve_spatial(&previous, &before);
        assert_eq!(diagnostics.unresolved_restrictions, 3);
        previous.set_diagnostics(diagnostics);
        previous.set_restrictions(rules).unwrap();
        let old_relation = |to| Object {
            tags: [
                ("type".into(), "restriction".into()),
                ("restriction".into(), "no_left_turn".into()),
            ]
            .into(),
            members: vec![
                ("from".into(), "way".into(), 10),
                ("via".into(), "node".into(), 2),
                ("to".into(), "way".into(), to),
            ],
            ..Object::default()
        };
        let old = Objects::from([
            ((Kind::Relation, 1), old_relation(99)),
            ((Kind::Relation, 2), old_relation(11)),
        ]);
        let mut batch = crate::Changes::default();
        batch.relations.insert(1, None);
        batch.relations.insert(2, Some(old_relation(13)));
        batch.relations.insert(7, Some(old_relation(99)));
        let edited = Edited::capture(&batch, &old);
        before.drain(0..2);
        let mut after = before;
        after.extend([turn(2, 13), turn(7, 99)]);
        let expected = resolve_spatial(&new, &after);
        assert_eq!(expected.1.unresolved_restrictions, 3);
        assert_eq!(
            edited.resolve(&previous, &new, &after, &[12, 13].into()),
            expected,
        );
    }

    #[test]
    fn indexed_restrictions_restore_spatial_path_order_per_member_and_mode() {
        let roads = [
            (10, 1, 2),
            (10, 3, 2),
            (11, 2, 4),
            (12, 2, 5),
            (14, 8, 2),
            (15, 2, 6),
            (16, 6, 7),
            (17, 6, 8),
        ];
        let mut previous = graph(&roads);
        let new = graph(&roads);
        let mut via = turn(2, 16);
        via.via_node = None;
        via.via.push(15);
        via.to.push(17);
        let mut node = turn(1, 11);
        node.to.push(12);
        node.from = vec![14, 10, 99];
        let mut bike = turn(1, 11);
        bike.from.clone_from(&node.from);
        bike.to.clone_from(&node.to);
        node.modes = 1;
        bike.modes = 2;
        bike.only = true;
        let raw = [node, bike, via];
        let expected = resolve_spatial(&new, &raw);
        assert_eq!(expected.0.len(), 16);
        assert_eq!(expected.1.unresolved_restrictions, 1);
        let mut rules = expected.0.clone();
        // Spatial numbering changes arc IDs without reordering old paths.
        rules.reverse();
        previous.set_restrictions(rules).unwrap();
        previous.set_diagnostics(expected.1.clone());
        let edited = Edited::capture(&crate::Changes::default(), &Objects::new());
        assert_eq!(
            edited.resolve(&previous, &new, &raw, &HashSet::new()),
            expected
        );
    }
}
