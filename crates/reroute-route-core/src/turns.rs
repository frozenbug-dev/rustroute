//! Trie of restricted arc sequences. Suffix links preserve overlapping turn histories.
use super::{ALL, ArcId, Graph, Mode, SegmentId};
use anyhow::{Context, Result, ensure};
use std::collections::{HashMap, HashSet, VecDeque};

#[derive(Debug, Clone, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(deny_unknown_fields)]
pub struct TurnCondition {
    pub clauses: String,
    pub default_active: bool,
    pub timezone: Option<String>,
}

impl TurnCondition {
    pub(super) fn active(&self, snapshot: &crate::condition::Snapshot) -> Result<bool, ()> {
        Ok(snapshot
            .select(&self.clauses, self.timezone.as_deref())?
            .map_or(self.default_active, |value| value != "none"))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Restriction {
    pub relation: i64,
    pub modes: u8,
    pub only: bool,
    pub arcs: Vec<ArcId>,
    pub condition: Option<Box<TurnCondition>>,
}

#[derive(Default, Debug)]
struct Prefix {
    suffix: u32,
    // At this prefix, these modes must take one of the marked children.
    only: u8,
    allowed: u8,
    forbidden: u8,
}

#[derive(Debug, Default)]
pub(super) struct Turns {
    nodes: Vec<Prefix>,
    next: HashMap<(u32, ArcId), u32>,
    // A via way can carry a restriction prefix from an earlier segment.
    via: HashSet<SegmentId>,
}

/// Whether each restriction names a chain of arcs that exist and follow each other.
pub(super) fn check(graph: &Graph, rules: &[Restriction]) -> Result<()> {
    for rule in rules {
        ensure!(
            rule.arcs.len() >= 2 && (1..=ALL).contains(&rule.modes),
            "invalid restriction {}",
            rule.relation
        );
        let mut last = None;
        for &arc in &rule.arcs {
            let s = graph
                .segments()
                .get(arc.segment().0 as usize)
                .context("invalid restriction arc")?;
            let (from, to) = s.ends(arc.reverse());
            ensure!(
                s.enabled(arc.reverse()) && last.is_none_or(|v| v == from),
                "broken restriction chain {}",
                rule.relation
            );
            last = Some(to);
        }
    }
    Ok(())
}

impl Turns {
    /// Translate prefix numbers by their arc sequences. Inserting a rule early
    /// in the trie can renumber every unrelated prefix that follows it.
    pub(super) fn translate(&self, new: &Self, renamed: &mut Vec<ArcId>) -> Vec<u32> {
        let mut edges = vec![(0, ArcId(0)); self.nodes.len()];
        for (&edge, &child) in &self.next {
            edges[child as usize] = edge;
        }
        let mut ids = vec![0; edges.len().max(1)];
        // Parents always precede their children in compilation order.
        for (i, (parent, arc)) in edges.into_iter().enumerate().skip(1) {
            ids[i] = new
                .next
                .get(&(ids[parent as usize], arc))
                .copied()
                .unwrap_or(u32::MAX);
            if ids[i] != i as u32 && ids[i] != u32::MAX {
                renamed.push(arc);
            }
        }
        ids
    }

    pub(super) fn starts(&self, arc: ArcId) -> bool {
        self.next.contains_key(&(0, arc))
    }

    /// The rules must have passed [`check`]. That is not repeated here, because it looks up
    /// roads all over the graph, which takes long when they have to come from a disk.
    pub(super) fn compile<'a>(rules: impl IntoIterator<Item = &'a Restriction>) -> Result<Self> {
        let mut t = Self {
            nodes: vec![Prefix::default()],
            next: HashMap::new(),
            via: HashSet::new(),
        };
        let mut children = vec![Vec::new()];
        for rule in rules {
            // A damaged file is not checked when it is opened.
            ensure!(
                rule.arcs.len() >= 2,
                "invalid restriction {}",
                rule.relation
            );
            t.via.extend(
                rule.arcs[1..rule.arcs.len() - 1]
                    .iter()
                    .map(|a| a.segment()),
            );
            let mut state = 0;
            for (i, &arc) in rule.arcs.iter().enumerate() {
                let child = if let Some(&id) = t.next.get(&(state, arc)) {
                    id
                } else {
                    let id = u32::try_from(t.nodes.len()).context("restriction state overflow")?;
                    t.next.insert((state, arc), id);
                    t.nodes.push(Prefix::default());
                    children[state as usize].push((arc, id));
                    children.push(Vec::new());
                    id
                };
                if rule.only && i > 0 {
                    t.nodes[state as usize].only |= rule.modes;
                    t.nodes[child as usize].allowed |= rule.modes;
                }
                state = child;
            }
            if !rule.only {
                t.nodes[state as usize].forbidden |= rule.modes;
            }
        }
        let mut queue = VecDeque::from([0]);
        while let Some(parent) = queue.pop_front() {
            for &(arc, child) in &children[parent as usize] {
                queue.push_back(child);
                if parent == 0 {
                    continue;
                }
                let mut suffix = t.nodes[parent as usize].suffix;
                loop {
                    if let Some(&id) = t.next.get(&(suffix, arc)) {
                        t.nodes[child as usize].suffix = id;
                        break;
                    }
                    if suffix == 0 {
                        break;
                    }
                    suffix = t.nodes[suffix as usize].suffix;
                }
            }
        }
        Ok(t)
    }

    /// Every prefix that can be under way on the last arc it names, `0` included where none is.
    pub(super) fn histories(&self) -> HashMap<ArcId, Vec<u32>> {
        self.histories_for(|_| true)
    }

    /// Keep a local edit from allocating vectors for every restricted road.
    pub(super) fn histories_for(&self, keep: impl Fn(ArcId) -> bool) -> HashMap<ArcId, Vec<u32>> {
        let mut all = HashMap::<_, Vec<_>>::new();
        for (&(_, arc), &id) in &self.next {
            if keep(arc) {
                all.entry(arc).or_default().push(id);
            }
        }
        for (&arc, ids) in &mut all {
            // A prefix of just this arc is under way whenever no longer one is.
            if !self.next.contains_key(&(0, arc)) {
                ids.push(0);
            }
            ids.sort_unstable();
        }
        all
    }

    pub(super) fn via(&self, id: SegmentId) -> bool {
        self.via.contains(&id)
    }

    /// Check every live obligation. Remember just the longest matching prefix.
    pub(super) fn step(&self, mut state: u32, arc: ArcId, mode: Mode) -> Option<u32> {
        if self.next.is_empty() {
            return Some(0);
        }
        let mut longest = None;
        loop {
            let from = &self.nodes[state as usize];
            let next = self.next.get(&(state, arc)).copied();
            let allowed = if let Some(id) = next {
                longest.get_or_insert(id);
                let child = &self.nodes[id as usize];
                if child.forbidden & mode.bit() != 0 {
                    return None;
                }
                child.allowed
            } else {
                0
            };
            if from.only & !allowed & mode.bit() != 0 {
                return None;
            }
            if state == 0 {
                return Some(longest.unwrap_or(0));
            }
            state = from.suffix;
        }
    }
}
