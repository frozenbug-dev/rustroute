//! How lanes carry on from one road to the next: which lane becomes which where one-way roads
//! split and merge, and how far from the vertex the drawn lanes start to move over.
//!
//! This mirrors `junction.rs` of rustile's `reroute-tile-streets`, so the route stays in its lane
//! across a join. Change both together. Distances are in metres.

use std::f64::consts::TAU;
use std::ops::Range;

use super::divided::Divided;
use super::streets::{Arm, End, Streets, bend, length, project, sample, straight};
use crate::section::{Direction, RoadClass};
use crate::{SegmentId, VertexId};

/// A side road of one lane follows the lanes of the road it leaves only if it is clear of them
/// within this distance. A longer one gets asphalt of its own, which the line has to follow.
pub(super) const ASIDE: f64 = 60.;
/// The most of a road that the curves at one of its ends take up.
const MOST: f64 = 0.45;

/// The lanes that one branch of a one-way fork shares with the single road, both counted from
/// the left in the direction of travel. Every travel lane counts, bus lanes included.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Share {
    /// The single road splits, rather than the branches merging into it.
    pub splits: bool,
    /// Its first lane that the branch continues.
    pub first: usize,
    pub lanes: usize,
}

/// A road that splits, or that others merge into. It runs straight on into every branch.
struct Fork {
    single: Arm,
    /// From left to right looking along the single road away from the vertex, each with the
    /// lanes of that road it continues, counted the same way.
    branches: Vec<(Arm, Range<usize>)>,
    /// The branch that is the main road. The others leave or join at its side.
    main: usize,
}

/// Where the parts of a road are, in metres to the left of its line, looking away from a
/// vertex.
struct Extent {
    /// Distances from the line to the left and right edge, sidewalks included.
    outer: [f64; 2],
    /// The same for the asphalt between the curbs.
    curb: [f64; 2],
    /// Left and right edge of each travel lane.
    lanes: Vec<[f64; 2]>,
}

impl Extent {
    fn new(arm: &Arm) -> Self {
        let section = &arm.section;
        let mut parts: Vec<_> = section.parts.iter().map(|p| (p.strip, p.width)).collect();
        let width: f64 = parts.iter().map(|p| p.1).sum();
        let mut left = section.line_offset;
        if arm.at.1 == 1 {
            parts.reverse();
            left = width - left;
        }
        let outer = [left, width - left];
        let mut curb = [f64::NEG_INFINITY; 2];
        let mut lanes = Vec::new();
        for (strip, width) in parts {
            let right = left - width;
            if strip.carriageway() {
                curb = [curb[0].max(left), curb[1].max(-right)];
            }
            if strip.travel() {
                lanes.push([left, right]);
            }
            left = right;
        }
        Self { outer, curb, lanes }
    }

    /// The larger of the two steps in the edges where this road runs on into another.
    fn step(&self, other: &Self, edges: impl Fn(&Self) -> [f64; 2]) -> f64 {
        let ([a, b], [c, d]) = (edges(self), edges(other));
        (a - d).abs().max((b - c).abs())
    }
}

impl Streets<'_> {
    /// Where the continuing lanes begin on a wider carriageway, counted
    /// from the driver's left. Leave ambiguous joins to the usual lane choice.
    pub(super) fn median_shift(
        &self,
        v: VertexId,
        trunk: SegmentId,
        branch: SegmentId,
        extra: usize,
    ) -> Option<usize> {
        let arms = self.junction(v)?;
        if arms.len() != 3 {
            return None;
        }
        let a = arms.iter().find(|a| a.at.0 == trunk)?;
        let b = arms.iter().find(|a| a.at.0 == branch)?;
        let c = arms.iter().find(|a| a.at.0 != trunk && a.at.0 != branch)?;
        let direction = b.section.oneway()?;
        if a.section.oneway().is_some()
            || a.section.placed
            || b.section.placed
            || !straight(a.bearing, b.bearing)
            || (b.at.1 == 0) != (direction == Direction::Forward)
            || (c.at.1 == 0) == (c.section.oneway()? == Direction::Forward)
            || bend(a.bearing, c.bearing) > 45_f64.to_radians()
            || b.section.lanes(direction)
                != a.section.lanes(if a.at.1 == 1 {
                    Direction::Forward
                } else {
                    Direction::Backward
                }) + extra
        {
            return None;
        }
        let left = usize::from(direction == Direction::Backward);
        let pockets = b.section.pockets();
        if pockets[0].0 + pockets[1].0 == extra {
            // A pocket only on the right leaves the usual left-based numbering intact.
            return (pockets[left].0 > 0).then_some(pockets[left].0);
        }
        // If both carriageways widen equally with no arrows, keep the
        // through lanes centred, leaving the outer lanes free to fan out.
        (extra.is_multiple_of(2)
            && travel_lanes(c) == travel_lanes(b)
            && travel_lanes(a) + 2 * extra == 2 * travel_lanes(b)
            && b.section.parts.iter().all(|p| p.turn.is_none()))
        .then_some(extra / 2)
    }

    /// A complete, ordered partition of the trunk lanes. The relations
    /// count in travel order, while fork ranges face away from the node.
    pub(super) fn connected_fork(&self, v: VertexId) -> Option<(i64, [(SegmentId, Share); 2])> {
        let graph = self.graph();
        let node = graph.vertices()[v.0 as usize].node;
        let movements = graph.data.connectivity.get(&node)?;
        let Fork {
            single, branches, ..
        } = fork(&self.junction(v)?)?;
        let [(a, left), (b, right)] = branches.as_slice() else {
            return None;
        };
        let way = |arm: &Arm| graph.segments()[arm.at.0.0 as usize].span.way;
        let leaves =
            |arm: &Arm| Some((arm.at.1 == 0) == (arm.section.oneway()? == Direction::Forward));
        let splits = !leaves(&single)?;
        let trunk = way(&single);
        let total = travel_lanes(&single);
        if travel_lanes(a) + travel_lanes(b) != total || way(a) == way(b) {
            return None;
        }
        let branch = |arm: &Arm, range: &Range<usize>| {
            if leaves(arm)? != splits || way(arm) == trunk {
                return None;
            }
            let (from, to) = if splits {
                (trunk, way(arm))
            } else {
                (way(arm), trunk)
            };
            let lanes = range.len();
            let first = crate::connectivity::start(movements, from, to, total, lanes, splits)?;
            let expected = if splits {
                total - range.end
            } else {
                range.start
            };
            (first == expected).then_some((
                arm.at.0,
                Share {
                    splits,
                    first,
                    lanes,
                },
            ))
        };
        Some((trunk, [branch(a, left)?, branch(b, right)?]))
    }

    /// When another approach shares the target lanes, its arrows may
    /// fan out. The continuing branch can still have a direct mapping.
    pub(super) fn mapped_share(
        &self,
        v: VertexId,
        from: SegmentId,
        to: SegmentId,
    ) -> Option<Share> {
        let graph = self.graph();
        let node = graph.vertices()[v.0 as usize].node;
        let movements = graph.data.connectivity.get(&node)?;
        if let Some((trunk, branches)) = self.connected_fork(v) {
            return branches.into_iter().find_map(|(id, share)| {
                let (main, branch) = if share.splits { (from, to) } else { (to, from) };
                (id == branch && graph.segments()[main.0 as usize].span.way == trunk)
                    .then_some(share)
            });
        }
        let Fork {
            single, branches, ..
        } = fork(&self.junction(v)?)?;
        let total = travel_lanes(&single);
        if single.at.0 != to || branches.len() != 2 {
            return None;
        }
        let share = self.share(v, from, to)?;
        let way = |id: SegmentId| graph.segments()[id.0 as usize].span.way;
        let first =
            crate::connectivity::start(movements, way(from), way(to), total, share.lanes, false)?;
        // Only displace a shared merge when the through lanes continue
        // inside a fan from the other arm. Two competing mappings onto
        // the same outside lanes do not establish the painted boundary.
        let (other, _) = branches.iter().find(|(arm, _)| arm.at.0 != from)?;
        if first == 0
            || first + share.lanes >= total
            || share.lanes < 2
            || !crate::connectivity::fan(
                movements,
                way(other.at.0),
                way(to),
                travel_lanes(other),
                total,
            )
        {
            return None;
        }
        Some(Share { first, ..share })
    }

    /// Which lanes carry on between two segments where a one-way road splits, or where
    /// one-way roads merge.
    pub(super) fn share(&self, v: VertexId, from: SegmentId, to: SegmentId) -> Option<Share> {
        let Fork {
            single, branches, ..
        } = fork(&self.junction(v)?)?;
        let leaves = |a: &Arm| {
            let along = a.section.oneway()?;
            Some((a.at.1 == 0) == (along == Direction::Forward))
        };
        let splits = !leaves(&single)?;
        if branches.iter().any(|(a, _)| leaves(a) != Some(splits)) {
            return None;
        }
        let (trunk, branch) = if splits { (from, to) } else { (to, from) };
        let (_, lanes) = branches.iter().find(|(a, _)| a.at.0 == branch)?;
        (trunk == single.at.0).then_some(Share {
            splits,
            // Traffic on a road that splits looks the other way.
            first: if splits {
                travel_lanes(&single) - lanes.end
            } else {
                lanes.start
            },
            lanes: lanes.len(),
        })
    }

    /// The road that a single lane between two segments leaves or joins at the side of, as its
    /// end at the vertex, whether the lane leaves it, and whether it is on its left. The
    /// lane has no lines of its own to follow, only those of that road.
    pub(super) fn aside(&self, v: VertexId, from: SegmentId, to: SegmentId) -> Option<(End, bool)> {
        let fork = fork(&self.junction(v)?)?;
        let single = fork.single.at.0;
        let exit = single == from;
        if !exit && single != to {
            return None;
        }
        let branch = if exit { to } else { from };
        let at = fork.branches.iter().position(|(a, _)| a.at.0 == branch)?;
        if at == fork.main || travel_lanes(&fork.branches[at].0) != 1 {
            return None;
        }
        let main = fork.branches[fork.main].0.at;
        // The branches come from the left looking the other way, along the single road.
        Some((main, exit))
    }

    /// Where two one-way roads of different width run into each other: which line between the
    /// lanes of the second one is drawn on from line 0 of the first, both counted from the left
    /// in the direction of travel. Same rules as `continuation` in rustile's `junction.rs`.
    pub(super) fn lines(&mut self, v: VertexId, from: SegmentId, to: SegmentId) -> Option<isize> {
        let mut arms = self.meeting(v).to_vec();
        if arms.len() != 2 || arms.iter().any(|a| a.section.oneway().is_none()) {
            return None;
        }
        for arm in &mut arms {
            arm.section = self.section(arm.at.0)?;
        }
        let [a, b] = [&arms[0], &arms[1]].map(Extent::new);
        let dividers = |e: &Extent| e.lanes.iter().skip(1).map(|l| l[0]).collect::<Vec<_>>();
        let (p, mut q) = (dividers(&a), dividers(&b));
        q.reverse();
        let more = q.len() as isize - p.len() as isize;
        let (left, right) = ((a.curb[0] - b.curb[1]).abs(), (a.curb[1] - b.curb[0]).abs());
        let (narrow, wide) = if more < 0 { (&q, &p) } else { (&p, &q) };
        // Unequal steps on both sides: the lines that run straight on count.
        let same = (more.abs() >= 2 && !narrow.is_empty())
            .then(|| {
                wide.windows(narrow.len()).position(|w| {
                    let mut pairs = w.iter().zip(narrow);
                    pairs.all(|(x, y)| (x + y).abs() < 0.01)
                })
            })
            .flatten();
        let shift = if let Some(i) = same {
            more.signum() * i as isize
        } else if (left - right).abs() < 0.2 {
            more / 2
        } else if left < right {
            0
        } else {
            more
        };
        // So far looking away from the vertex along the first arm.
        match arms[0].at.0 {
            id if id == from => Some(more - shift),
            id if id == to => Some(-shift),
            _ => None,
        }
    }
}

/// Whether a side road soon gets as far as `lane` metres to the right of the road it leaves or
/// joins, looking along that road away from the vertex.
pub(super) fn clears(
    streets: &mut Streets<'_>,
    divided: &mut Divided,
    side: SegmentId,
    main: End,
    lane: f64,
) -> bool {
    let vertex = streets.vertex(main);
    let end = usize::from(streets.graph().segments()[side.0 as usize].from != vertex);
    // Both start at the vertex, so they share their local metres.
    let (Some(side), Some(mut main)) = (
        divided.away(streets, (side, end)),
        divided.away(streets, main),
    ) else {
        return false;
    };
    let (last, d) = sample(&main, f64::INFINITY);
    main.push([0, 1].map(|i| last[i] + d[i] * ASIDE));
    let most = length(&side).min(ASIDE) as u32;
    lane.abs() > 0.3
        && (1..=most).any(|s| {
            let off = project(&main, sample(&side, f64::from(s)).0).0;
            off * lane.signum() >= lane.abs()
        })
}

/// How far from a vertex rustile starts to lead the lanes of two roads that run straight on
/// into each other from one to the other, on each of them. `None` where other roads cross them.
pub(super) fn tapers(
    streets: &mut Streets<'_>,
    divided: &mut Divided,
    v: VertexId,
    from: SegmentId,
    to: SegmentId,
) -> Option<[f64; 2]> {
    let mut arms = streets.meeting(v).to_vec();
    for arm in &mut arms {
        arm.section = streets.section(arm.at.0)?;
    }
    let mut line = |at: End| divided.away(streets, at);
    if let [a, b] = &arms[..] {
        if !straight(a.bearing, b.bearing) {
            return None;
        }
        let (p, q) = (Extent::new(a), Extent::new(b));
        let step = p.step(&q, |e| e.curb).max(p.step(&q, |e| e.outer));
        let half = p.outer.into_iter().chain(q.outer).fold(0., f64::max);
        let fast = [a, b].iter().all(|a| a.section.class == RoadClass::Fast);
        let (rate, most) = if fast { (10., 45.) } else { (4., 20.) };
        let taper = (step * rate + half * bend(a.bearing, b.bearing).tan()).min(most);
        let ends = if a.at.0 == from { [a, b] } else { [b, a] };
        let [Some(p), Some(q)] = ends.map(|a| line(a.at)) else {
            return None;
        };
        return Some([p, q].map(|l| taper.min(MOST * length(&l))));
    }
    let Fork {
        single, branches, ..
    } = fork(&arms)?;
    let other = if single.at.0 == from { to } else { from };
    let at = branches.iter().position(|(a, _)| a.at.0 == other)?;
    if single.at.0 != from && single.at.0 != to {
        return None;
    }
    let trunk = Extent::new(&single);
    let fast = single.section.class == RoadClass::Fast;
    let rate = if fast { 8. } else { 4. };
    let taper = branches.iter().map(|(arm, lanes)| {
        let branch = Extent::new(arm);
        // The edges of the lanes it shares, or the curb where these are the outer ones.
        let left = match lanes.start {
            0 => trunk.curb[0],
            i => trunk.lanes[i][0],
        };
        let right = if lanes.end == trunk.lanes.len() {
            -trunk.curb[1]
        } else {
            trunk.lanes[lanes.end - 1][1]
        };
        let step = (left - branch.curb[1])
            .abs()
            .max((right + branch.curb[0]).abs());
        let turn = bend(single.bearing, arm.bearing);
        (step * rate + (left - right) / 2. * turn.tan()).min(20.)
    });
    let taper = taper.fold(0., f64::max);
    // A branch also gives way until it is clear of the ones beside it.
    let own = line(branches[at].0.at)?;
    let mut clear = taper;
    for k in [at.wrapping_sub(1), at + 1] {
        if let Some((arm, _)) = branches.get(k) {
            clear = clear.max(apart(
                (&branches[at].0, &own),
                (arm, &line(arm.at)?),
                k == at + 1,
            ));
        }
    }
    let trunk = taper.min(MOST * length(&line(single.at)?));
    let limit = MOST * length(&own);
    let mut branch = clear.min(limit);
    if let Some(end) = dropped_lane_cut(&single, &branches, at, &own) {
        branch = branch.min(end.max(trunk));
    }
    if branches.len() == 2
        && single.section.oneway().is_none()
        && branches.iter().all(|(a, _)| {
            let Some(d) = a.section.oneway() else {
                return false;
            };
            let outgoing = (a.at.1 == 0) == (d == Direction::Forward);
            let dir = if outgoing == (single.at.1 == 1) {
                Direction::Forward
            } else {
                Direction::Backward
            };
            a.section.lanes(d) > single.section.lanes(dir)
        })
    {
        branch = median_cut(&own, single.bearing, branch, limit);
    }
    Some(if single.at.0 == from {
        [trunk, branch]
    } else {
        [branch, trunk]
    })
}

/// At a one-way fork with a disappearing middle lane, the outside
/// groups already have their own lanes. Where the branch straightens,
/// settle half a lane width before the bend to clear the inside divider.
fn dropped_lane_cut(
    single: &Arm,
    branches: &[(Arm, Range<usize>)],
    at: usize,
    axis: &[[f64; 2]],
) -> Option<f64> {
    let [_, p, q, ..] = axis else { return None };
    single.section.oneway()?;
    if branches.len() != 2
        || branches
            .iter()
            .any(|(arm, _)| arm.section.oneway().is_none())
        || branches.iter().map(|(a, _)| travel_lanes(a)).sum::<usize>() >= travel_lanes(single)
    {
        return None;
    }
    let arm = &branches[at].0;
    let next = (q[1] - p[1]).atan2(q[0] - p[0]);
    if bend(single.bearing, next) >= bend(single.bearing, arm.bearing) {
        return None;
    }
    let lane = arm.section.parts.iter().find(|p| p.strip.travel())?;
    Some(p[0].hypot(p[1]) - lane.width / 2.)
}

/// A mapped carriageway can fan out from a shared node before running
/// parallel to the trunk. End the curve on that parallel stretch so the
/// diagonal at the node cannot pull the lanes back towards the median.
fn median_cut(axis: &[[f64; 2]], trunk: f64, cut: f64, limit: f64) -> f64 {
    let alignment = |s| {
        let (_, d) = sample(axis, s);
        -(trunk.cos() * d[0] + trunk.sin() * d[1])
    };
    if alignment(cut) >= 12_f64.to_radians().cos() {
        return cut;
    }
    (1..=20)
        .map(f64::from)
        .take_while(|&s| s <= limit)
        .find(|&s| s > cut && alignment(s) >= 6_f64.to_radians().cos())
        .unwrap_or(cut)
}

/// How far along the first of two neighbouring branches the rounded corner between their curbs
/// starts. `left` where the second one is on its left, looking away from the vertex.
fn apart((a, line): (&Arm, &[[f64; 2]]), (b, other): (&Arm, &[[f64; 2]]), left: bool) -> f64 {
    /// How far along a road two curbs may meet.
    const REACH: f64 = 80.;
    /// The longest cut a wider road takes from one that leaves it at a sharp angle.
    const SHARP: f64 = 8.;
    let (p, q) = (Extent::new(a), Extent::new(b));
    let width = |e: &Extent| e.curb[0] + e.curb[1];
    let gap = p.curb[usize::from(!left)] + q.curb[usize::from(left)];
    let most = length(line).min(REACH) as u32;
    let Some((s, turn)) = (0..=most).map(f64::from).find_map(|s| {
        let (at, d) = sample(line, s);
        let (off, _, e) = project(other, at);
        // Off to the side where the two part, not across each other.
        let clear = if left { off } else { -off };
        (clear >= gap).then(|| (s, (d[0] * e[0] + d[1] * e[1]).clamp(-1., 1.).acos()))
    }) else {
        return 0.;
    };
    let radius = if width(&p).min(width(&q)) < 5.6 {
        3.5
    } else {
        5.
    };
    let cut = s + (radius / (turn / 2.).tan()).min(10.);
    if width(&p) > width(&q) + 1. {
        cut.min(SHARP)
    } else {
        cut
    }
}

fn travel_lanes(arm: &Arm) -> usize {
    let parts = arm.section.parts.iter();
    parts.filter(|p| p.strip.travel()).count()
}

/// The roads at a vertex as a fork, if they are one. The branches take the lanes from left to
/// right, as `shares` in rustile's `junction.rs` hands them out. When the counts do not add
/// up, the widest and straightest branch is the main road, and the others leave or join at its
/// side.
fn fork(arms: &[Arm]) -> Option<Fork> {
    if arms.len() < 3 {
        return None;
    }
    let single = arms.iter().position(|a| {
        let mut others = arms.iter().filter(|b| b.at != a.at);
        others.all(|b| straight(a.bearing, b.bearing))
    })?;
    let mut arms = arms.to_vec();
    let single = arms.swap_remove(single);
    arms.sort_by(|a, b| {
        let turn = |a: &Arm| (a.bearing - single.bearing).rem_euclid(TAU);
        turn(a).total_cmp(&turn(b))
    });
    let total = travel_lanes(&single);
    let counts: Vec<usize> = arms
        .iter()
        .map(|a| travel_lanes(a).clamp(1, total))
        .collect();
    let bends = |i: usize| bend(single.bearing, arms[i].bearing);
    let main = (0..arms.len()).min_by(|&i, &j| {
        let wider = counts[j].cmp(&counts[i]);
        wider.then(bends(i).total_cmp(&bends(j)))
    })?;
    let exact = counts.iter().sum::<usize>() == total;
    let mut next = 0;
    let lanes: Vec<Range<usize>> = counts
        .iter()
        .enumerate()
        .map(|(i, &n)| {
            let first = if exact {
                next
            } else if i < main || (i == main && main == 0) {
                0
            } else if i > main || main + 1 == counts.len() {
                total - n
            } else {
                (total - n) / 2
            };
            next += n;
            first..first + n
        })
        .collect();
    Some(Fork {
        single,
        branches: arms.into_iter().zip(lanes).collect(),
        main,
    })
}

#[cfg(test)]
mod tests {
    use super::super::streets::tests::{Tags, drive, network, y_at};
    use super::*;
    use crate::{Graph, Mode};

    const ONE: Tags<'_> = &[("highway", "primary"), ("lanes", "1"), ("oneway", "yes")];
    const TWO: Tags<'_> = &[("highway", "primary"), ("lanes", "2"), ("oneway", "yes")];
    const THREE: Tags<'_> = &[("highway", "primary"), ("lanes", "3"), ("oneway", "yes")];
    const FIVE: Tags<'_> = &[("highway", "primary"), ("lanes", "5"), ("oneway", "yes")];

    /// Lanes of a drive from the left, and the lane changes it reports.
    fn lanes(g: &Graph, from: u32, to: u32) -> (Vec<usize>, usize) {
        let policy = g.default_policy(Mode::Car);
        let route = policy
            .route_vertices(VertexId(from), VertexId(to), false)
            .unwrap();
        let path = policy.lane_path(&route);
        let lanes = path.traversals.iter().map(|t| t.lane.unwrap()).collect();
        (lanes, path.changes)
    }

    fn share(g: &Graph, from: u32, to: u32) -> (bool, usize, usize) {
        let s = Streets::new(g)
            .share(VertexId(2), SegmentId(from), SegmentId(to))
            .unwrap();
        (s.splits, s.first, s.lanes)
    }

    #[test]
    fn short_roundabout_arc_keeps_the_outer_lane_between_single_lane_roads() {
        // Brașov, Grigore Ureche. The entry and exit both have zero
        // offset, but averaging them puts the car on the ring divider.
        let ring: Tags<'_> = &[
            ("highway", "secondary"),
            ("junction", "roundabout"),
            ("lanes", "2"),
        ];
        let g = network(
            &[
                [-1.7, 18.2],
                [0.9, 9.7],
                [2.7, 2.6],
                [-0.2, -0.2],
                [-2.4, -3.6],
                [-26.5, -12.3],
                [10., 5.],
                [-5., -12.],
            ],
            &[
                (&[0, 1, 2], ONE),
                (&[6, 2], ring),
                (&[2, 3, 4], ring),
                (&[4, 7], ring),
                (&[4, 5], ONE),
            ],
        );
        let mut line = drive(&g, 0, 5);
        line.reverse();
        assert!(y_at(&line, 0.) > 1., "{line:?}");
    }

    #[test]
    fn left_turn_crosses_the_centre_line_inside_the_intersection() {
        let road: Tags<'_> = &[("highway", "secondary"), ("lanes", "2")];
        let g = network(
            &[[-40., 0.], [-8., 0.], [0., 0.], [0., 40.], [40., 0.]],
            &[
                (&[0, 1], road),
                (&[1, 2], road),
                (&[2, 3], road),
                (&[2, 4], road),
            ],
        );
        let line = drive(&g, 0, 3);
        assert!(y_at(&line, -4.) < 0., "{line:?}");
        assert!(y_at(&line, 0.) > 0., "{line:?}");
    }

    #[test]
    fn pestalozzi_follows_the_outer_lane_past_the_crossing() {
        // The crossing splits the graph just before the end of the taper.
        // The divided road bends there, so use the tangent past the crossing.
        let trunk = &[("highway", "secondary"), ("lanes", "4")];
        let out = &[("highway", "secondary"), ("oneway", "yes"), ("lanes", "2")];
        let g = network(
            &[
                [60., 6.],
                [-7.5, -4.1],
                [-18.5, -2.2],
                [-34.9, -2.8],
                [-18.4, -7.5],
                [-18.3, -10.8],
                [-18.5, 15.],
            ],
            &[
                (&[0, 1], trunk),
                (&[1, 2, 3], out),
                (&[4, 1], ONE),
                (&[5, 1], ONE),
                (&[2, 6], &[("highway", "footway")]),
            ],
        );
        let mut line = drive(&g, 0, 3);
        line.reverse();
        assert!(y_at(&line, 0.) > 1., "{line:?}");
    }

    #[test]
    fn ialomitei_enters_the_outer_lane_without_swinging_inward() {
        let ring: Tags<'_> = &[
            ("highway", "tertiary"),
            ("junction", "roundabout"),
            ("lanes", "2"),
        ];
        let road: Tags<'_> = &[("highway", "tertiary"), ("lanes", "4")];
        let g = network(
            &[
                [-9.5, 36.3],
                [1.1, 6.5],
                [4.9, -4.8],
                [3.4, -5.8],
                [2.2, -7.2],
                [1.4, -8.8],
                [1.2, -10.6],
                [1.4, -12.4],
                [2.1, -14.1],
                [3.3, -15.5],
                [4.8, -16.5],
                [6.5, -17.],
                [8.3, -17.1],
                [10., -16.7],
                [17.3, -40.6],
                [13.9, -12.3],
                [13., -6.9],
                [8.4, -4.2],
            ],
            &[
                (&[0, 1, 2], road),
                (&[2, 3, 4, 5], ring),
                (&[5, 6, 7], ring),
                (&[7, 8, 9, 10, 11, 12, 13], ring),
                (&[13, 14], road),
                (&[13, 15, 16, 17, 2], ring),
            ],
        );
        let line = drive(&g, 0, 14);
        // Look south along the approach. At y = 0 the divider is at x = 0.
        let south: Vec<_> = line.iter().map(|&[x, y]| [-y, x]).collect();
        let x = y_at(&south, 0.);
        assert!((-2.5..-0.5).contains(&x), "{x}");
    }

    #[test]
    fn stadionului_reaches_the_middle_lane_before_the_next_exit() {
        let ring: Tags<'_> = &[
            ("highway", "primary"),
            ("junction", "roundabout"),
            ("lanes", "3"),
        ];
        let g = network(
            &[
                [28., 3.],
                [16.5, -1.9],
                [11.9, -2.5],
                [6.5, -3.],
                [0.3, -3.6],
                [-0.8, -1.8],
                [-2.1, -0.1],
                [-5.5, 3.2],
                [-9.6, 5.7],
                [-14., 7.2],
                [-18.7, 7.8],
                [-23.4, 7.4],
                [-29.6, 5.2],
                [-34.9, 1.2],
                [-38.7, -4.1],
                [-60., -28.],
                [-0.4, 4.8],
                [0., 9.],
                [3., -12.8],
                [2.2, -8.1],
            ],
            &[
                (&[0, 1, 2, 3, 4], THREE),
                (&[4, 5, 6], ring),
                (&[6, 7, 8, 9, 10, 11], ring),
                (&[11, 12, 13, 14], ring),
                (&[14, 15], THREE),
                (&[6, 16, 17], ONE),
                (&[18, 19, 4], ring),
            ],
        );
        let mut line = drive(&g, 0, 15);
        line.reverse();
        // The short arc's outside divider crosses x = 0 at y = 0.
        let y = y_at(&line, 0.);
        assert!((-3.5..-0.8).contains(&y), "{y}");
    }

    #[test]
    fn shallow_roundabout_entry_follows_the_outer_lane() {
        // Mureșenilor joins the ring almost tangentially. The outside
        // lane starts to move away before the last six metres.
        let ring: Tags<'_> = &[
            ("highway", "primary"),
            ("junction", "roundabout"),
            ("lanes", "3"),
        ];
        let g = network(
            &[
                [-19.3, -31.8],
                [-13.2, -17.8],
                [-7.6, -9.4],
                [0., 0.],
                [-27.3, -2.3],
                [-22.1, -5.2],
                [-16.2, -6.4],
                [-10.3, -5.9],
                [-4.7, -3.7],
                [2.7, 3.6],
                [4.5, 7.6],
                [5.5, 13.8],
                [4.7, 20.1],
                [1.9, 25.8],
                [-2.4, 30.4],
            ],
            &[
                (&[0, 1, 2, 3], ONE),
                (&[4, 5, 6, 7, 8, 3], ring),
                (&[3, 9, 10], ring),
                (&[10, 11, 12, 13, 14], ring),
            ],
        );
        let line = drive(&g, 0, 14);
        // The last divider passes about 6.4 m south of the node here.
        assert!(y_at(&line, -5.) < -7.);
    }

    #[test]
    fn two_lane_exit_leaves_the_ring_gradually() {
        // At Domășnean the two outer lanes leave a four-lane ring.
        let four: Tags<'_> = &[
            ("highway", "primary"),
            ("junction", "circular"),
            ("oneway", "yes"),
            ("lanes", "4"),
            ("turn:lanes", "through|through|right|right"),
        ];
        let ring: Tags<'_> = &[
            ("highway", "primary"),
            ("junction", "circular"),
            ("oneway", "yes"),
            ("lanes", "2"),
        ];
        let mut g = network(
            &[
                [-42.9, -10.9],
                [-35.4, -11.],
                [-27.9, -10.3],
                [-20.6, -8.9],
                [-13.4, -6.6],
                [-6.6, -3.7],
                [0., 0.],
                [6.4, 4.6],
                [12.4, 9.8],
                [17.7, 15.7],
                [22.3, 22.1],
                [26.2, 29.],
                [12.8, 5.4],
                [16.4, 6.1],
                [19., 5.8],
                [21.9, 4.6],
                [25.5, 2.4],
                [40.5, -9.5],
                [43.9, -12.3],
            ],
            &[
                (&[0, 1, 2, 3, 4, 5, 6], four),
                (&[6, 7, 8, 9, 10, 11], ring),
                (&[6, 12, 13, 14, 15, 16, 17, 18], TWO),
            ],
        );
        let line = drive(&g, 0, 18);
        // The exit bends less than 50 degrees from east through the fork.
        assert!(
            line.windows(2)
                .all(|p| p[1][1] - p[0][1] < 1.2 * (p[1][0] - p[0][0]))
        );

        // The helper assigns node 7 to point 6 and way IDs in input order.
        g.data.add_connectivity(7, 1, 2, "1:1|2:2");
        assert!(Streets::new(&g).connected_fork(VertexId(6)).is_none());
        g.data.add_connectivity(7, 1, 3, "3:1|4:2");
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("fork.rr");
        g.save(&path).unwrap();
        let loaded = Graph::open(&path).unwrap();
        let (_, branches) = Streets::new(&loaded).connected_fork(VertexId(6)).unwrap();
        for (id, first) in [(SegmentId(1), 0), (SegmentId(2), 2)] {
            assert!(branches.contains(&(
                id,
                Share {
                    splits: true,
                    first,
                    lanes: 2
                }
            )));
        }
        for destination in [11, 18] {
            let (path, changes) = lanes(&loaded, 0, destination);
            assert_eq!(path[0], path[1] + if destination == 18 { 2 } else { 0 });
            assert_eq!(changes, 0);
        }
        g.data.add_connectivity(7, 1, 3, "2:1|3:2");
        assert!(Streets::new(&g).connected_fork(VertexId(6)).is_none());
    }

    #[test]
    fn ring_continues_into_the_middle_lanes_at_a_shared_merge() {
        let mut g = network(
            &[[-50., -10.], [-50., 10.], [0., 0.], [60., 0.]],
            &[
                (&[0, 2], THREE),
                (&[1, 2], TWO),
                (
                    &[2, 3],
                    &[
                        ("highway", "primary"),
                        ("junction", "roundabout"),
                        ("lanes", "4"),
                    ],
                ),
            ],
        );
        g.data.add_connectivity(3, 1, 3, "1:1|2:2,3|3:4");
        g.data.add_connectivity(3, 2, 3, "1:(1),2|2:3,(4)");
        let streets = Streets::new(&g);
        let mapping = |id| streets.mapped_share(VertexId(2), SegmentId(id), SegmentId(2));
        assert_eq!(mapping(0), None);
        assert_eq!(
            mapping(1),
            Some(Share {
                splits: false,
                first: 1,
                lanes: 2
            })
        );
    }

    /// Three lanes from the left and two from the right merge into five.
    fn merge(into: Tags<'_>) -> Graph {
        let points = [[-100., 20.], [-100., -20.], [0., 0.], [100., 0.]];
        network(
            &points,
            &[(&[0, 2], THREE), (&[1, 2], TWO), (&[2, 3], into)],
        )
    }

    #[test]
    fn merging_roads_keep_their_lanes_side_by_side() {
        let g = merge(FIVE);
        assert_eq!(share(&g, 0, 2), (false, 0, 3));
        assert_eq!(share(&g, 1, 2), (false, 3, 2));
        // Neither has to change lanes, and the left one does not end up on the far right.
        assert_eq!(lanes(&g, 0, 3), (vec![2, 2], 0));
        assert_eq!(lanes(&g, 1, 3), (vec![1, 4], 0));
    }

    #[test]
    fn the_widest_road_keeps_its_lanes_when_there_are_not_enough() {
        let g = merge(THREE);
        assert_eq!(share(&g, 0, 2), (false, 0, 3));
        // The other one comes in from the right, whichever way the road was drawn.
        assert_eq!(share(&g, 1, 2), (false, 1, 2));
        let reversed: Tags<'_> = &[("highway", "primary"), ("lanes", "3"), ("oneway", "-1")];
        let points = [[-100., 20.], [-100., -20.], [0., 0.], [100., 0.]];
        let g = network(
            &points,
            &[(&[0, 2], THREE), (&[1, 2], TWO), (&[3, 2], reversed)],
        );
        assert_eq!(share(&g, 1, 2), (false, 1, 2));
    }

    #[test]
    fn dropping_the_middle_lane_at_stefan_cel_mare() {
        // Only the left branch straightens at its first bend. The right
        // branch continues peeling away and must keep the longer approach.
        let points = [
            [-13.5, 0.],
            [0., 0.],
            [12.4, 2.],
            [58., 7.],
            [6., -0.5],
            [42., -9.],
        ];
        let g = network(
            &points,
            &[(&[0, 1], FIVE), (&[1, 2, 3], TWO), (&[1, 4, 5], TWO)],
        );
        let mut streets = Streets::new(&g);
        let mut divided = Divided::default();
        let mut cut = |id| {
            tapers(
                &mut streets,
                &mut divided,
                VertexId(1),
                SegmentId(0),
                SegmentId(id),
            )
            .unwrap()[1]
        };
        assert!((cut(1) + 1.75 - 12.4_f64.hypot(2.)).abs() < 0.05);
        assert!(cut(2) > 15.);
    }

    #[test]
    fn a_split_hands_out_its_lanes_from_left_to_right() {
        let points = [[-100., 0.], [100., 20.], [0., 0.], [100., -20.]];
        let g = network(
            &points,
            &[(&[0, 2], FIVE), (&[2, 1], TWO), (&[2, 3], THREE)],
        );
        assert_eq!(share(&g, 0, 1), (true, 0, 2));
        assert_eq!(share(&g, 0, 2), (true, 2, 3));
        assert_eq!(lanes(&g, 0, 1), (vec![1, 1], 0));
        assert_eq!(lanes(&g, 0, 3), (vec![4, 2], 0));
    }

    #[test]
    fn a_lane_moves_over_on_both_sides_of_a_wider_road() {
        // The road widens to both sides. rustile draws a taper of 4 m for every metre.
        let points = [[-100., 0.], [0., 0.], [100., 0.]];
        let g = network(&points, &[(&[0, 1], TWO), (&[1, 2], THREE)]);
        let mut streets = Streets::new(&g);
        let mut divided = Divided::default();
        let (a, b) = (SegmentId(0), SegmentId(1));
        let cuts = tapers(&mut streets, &mut divided, VertexId(1), a, b).unwrap();
        assert!(cuts.iter().all(|c| (c - 7.).abs() < 0.01), "{cuts:?}");
        let line = drive(&g, 0, 2);
        let (first, last) = (y_at(&line, -7.5), y_at(&line, 7.5));
        assert!((first + 1.75).abs() < 0.05);
        assert!((y_at(&line, 0.) - f64::midpoint(first, last)).abs() < 0.1);
        assert!((y_at(&line, 60.) - last).abs() < 0.05);
    }

    #[test]
    fn a_curve_leaves_most_of_a_short_road_alone() {
        let points = [[-100., 0.], [0., 0.], [10., 0.], [100., 0.]];
        let g = network(&points, &[(&[0, 1], TWO), (&[1, 2], FIVE), (&[2, 3], TWO)]);
        let cuts = tapers(
            &mut Streets::new(&g),
            &mut Divided::default(),
            VertexId(1),
            SegmentId(0),
            SegmentId(1),
        );
        let [before, after] = cuts.unwrap();
        assert!((before - 20.).abs() < 0.01 && (after - 4.5).abs() < 0.01);
    }

    #[test]
    fn a_side_road_starts_in_the_right_lane() {
        let road: Tags<'_> = &[("highway", "primary"), ("lanes", "4")];
        let points = [[-100., 0.], [0., 0.], [100., 0.], [20., -10.], [80., -40.]];
        let g = network(
            &points,
            &[(&[0, 1], road), (&[1, 2], road), (&[1, 3, 4], ONE)],
        );
        let line = drive(&g, 0, 4);
        // The mapped line starts at the centre of the road. The drawn one never goes there.
        assert!(line.iter().all(|p| p[1] < -5.2), "{line:?}");
        assert!((y_at(&line, 5.) + 5.25).abs() < 0.05);
    }

    #[test]
    fn through_lanes_keep_their_order_beside_a_median_turn_pocket() {
        let points = [[-100., 0.], [0., 0.], [100., -25.], [100., 25.]];
        let trunk = &[("highway", "primary"), ("lanes", "4")];
        for (turns, expected) in [
            ("left|through|through;right", 2),
            ("through|through|right", 1),
        ] {
            let branch = [THREE, &[("turn:lanes", turns)]].concat();
            let g = network(
                &points,
                &[(&[0, 1], trunk), (&[1, 2], &branch), (&[3, 1], TWO)],
            );
            assert_eq!(lanes(&g, 0, 2), (vec![1, expected], 0));
        }
    }

    #[test]
    fn both_carriageways_widen_at_horea() {
        let trunk = &[("highway", "primary"), ("lanes", "4")];
        let four = &[("highway", "primary"), ("oneway", "yes"), ("lanes", "4")];
        let points = [[-25., 0.], [0., 0.], [55., -15.], [55., 15.]];
        let g = network(
            &points,
            &[(&[0, 1], trunk), (&[1, 2], four), (&[3, 1], four)],
        );
        assert_eq!(
            Streets::new(&g).median_shift(VertexId(1), SegmentId(0), SegmentId(1), 2),
            Some(1)
        );
        assert_eq!(lanes(&g, 0, 2), (vec![1, 3], 0));
    }
}
