//! Resolve relation members against the final, directed source spans.
use osmpbf::RelMemberType;
use reroute_route_core::access::{MODES, Tags, modes};
use reroute_route_core::{
    ArcId, Diagnostics, Graph, Mode, Restriction, SegmentId, TurnCondition, VertexId,
};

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

fn report_unresolved(
    r: &Raw,
    d: &mut Diagnostics,
    unresolved: &mut std::collections::HashSet<i64>,
) {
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
    let mut unresolved = std::collections::HashSet::new();
    for r in raw {
        let starts = r.from.iter().flat_map(|&way| candidate_starts(graph, way));
        if resolve_one(graph, r, starts, &mut out) {
            report_unresolved(r, &mut d, &mut unresolved);
        }
    }
    (out, d)
}

/// Published graphs are in geographic order. Binary searches for millions of
/// unrelated way IDs can evict the segment table repeatedly. Gather incoming
/// arcs in one sequential pass, then resolve neighbouring junctions together.
pub(super) fn resolve_spatial(graph: &Graph, raw: &[Raw]) -> (Vec<Restriction>, Diagnostics) {
    if raw.is_empty() {
        return resolve(graph, raw);
    }
    let mut starts = std::collections::HashMap::<i64, Vec<ArcId>>::new();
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
    let mut unresolved = std::collections::HashSet::new();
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
