//! Merging tile-space geometry of features with equal attributes: lines joined end to end,
//! polygons unioned.

use std::collections::HashMap;

use i_overlay::core::fill_rule::FillRule;
use i_overlay::core::overlay::{Overlay, ShapeType};
use i_overlay::core::overlay_rule::OverlayRule;
use i_overlay::i_float::int::point::IntPoint;

use crate::simplify::simplify;

type Line = Vec<[i32; 2]>;
type Rings = Vec<Vec<[i32; 2]>>;

/// Unions polygons (each a list of rings: exterior clockwise in y-down space, holes the other
/// way, open). Overlapping and touching polygons fuse, shared edges and collinear points go.
/// Output uses the same winding convention.
#[must_use]
pub fn union_polygons(polygons: Vec<Rings>) -> Vec<Rings> {
    if polygons.len() < 2 {
        return polygons;
    }
    overlay_union(&polygons)
}

/// Rebuilds one polygon whose rings overlap themselves or each other along edges (zero-width
/// bridges left by clipping): returns its proper parts, each a valid polygon.
#[must_use]
pub(crate) fn resolve_polygon(rings: Rings) -> Vec<Rings> {
    overlay_union(&[rings])
}

/// Rebuilds the polygons that rounding to the tile grid may have folded over.
///
/// Where a sliver sticks out of an area or cuts into it, rounding can swap its two sides, and a
/// thin part of the ring is then wound the wrong way or covered twice. A map draws polygons as
/// triangles, and tells outlines from holes by the winding of the first ring it gets, also in the
/// smaller tiles it cuts out of this one to zoom further in. Such a ring can make it leave out
/// most of the area, far away from the sliver.
pub fn unfold(polygons: &mut Vec<Rings>) {
    if polygons.iter().any(|p| folds_back(p)) {
        *polygons = std::mem::take(polygons)
            .into_iter()
            .flat_map(|p| {
                if folds_back(&p) {
                    resolve_polygon(p)
                } else {
                    vec![p]
                }
            })
            .collect();
    }
}

/// Whether the ring turns back at some corner, with the two sides so close that they may have
/// swapped places: rounding moves each of them by up to half a unit along both axes, so sides that
/// were on top of each other end up at most √2 units apart. A right angle counts as turning back,
/// because that is how a sliver with a blunt end turns, one unit at a time.
fn folds_back(polygon: &[Line]) -> bool {
    polygon.iter().any(|ring| {
        (0..ring.len()).any(|i| {
            let (before, corner) = (ring[(i + ring.len() - 1) % ring.len()], ring[i]);
            let after = ring[(i + 1) % ring.len()];
            let side = |from: [i32; 2], to: [i32; 2]| {
                [0, 1].map(|axis| i64::from(to[axis]) - i64::from(from[axis]))
            };
            let (u, v) = (side(before, corner), side(corner, after));
            let dot = |a: [i64; 2], b: [i64; 2]| a[0] * b[0] + a[1] * b[1];
            let cross = u[0] * v[1] - u[1] * v[0];
            // The end of the shorter side is |cross| / longer side away from the longer one.
            dot(u, v) <= 0 && cross * cross <= 2 * dot(u, u).max(dot(v, v))
        })
    })
}

fn overlay_union(polygons: &[Rings]) -> Vec<Rings> {
    let edges = polygons.iter().flatten().map(Vec::len).sum();
    let mut overlay = Overlay::<i32>::new(edges);
    for ring in polygons.iter().flatten() {
        let ring: Vec<IntPoint<i32>> = ring.iter().map(|p| IntPoint::new(p[0], p[1])).collect();
        overlay.add_contour(&ring, ShapeType::Subject);
    }
    // Exteriors and holes wind in opposite directions, so non-zero winding fills exteriors,
    // leaves holes empty and fuses overlaps.
    overlay
        .overlay(OverlayRule::Union, FillRule::NonZero)
        .into_iter()
        .map(|shape| {
            shape
                .into_iter()
                .enumerate()
                .map(|(i, contour)| {
                    let mut ring: Line = contour.iter().map(|p| [p.x, p.y]).collect();
                    // Exterior: positive shoelace area (clockwise with y down); holes negative.
                    if (i == 0) != (signed_area(&ring) > 0) {
                        ring.reverse();
                    }
                    ring
                })
                .collect()
        })
        .collect()
}

/// Simplifies every ring with `tolerance` (tile units) and drops rings left with an area under
/// `min_area` (tile units squared). A polygon whose exterior is dropped goes with its holes.
#[must_use]
pub fn simplify_polygons(polygons: Vec<Rings>, tolerance: f64, min_area: f64) -> Vec<Rings> {
    let min_area = (2.0 * min_area) as i64; // shoelace sums are twice the area
    polygons
        .into_iter()
        .filter_map(|polygon| {
            let mut rings = polygon.into_iter();
            let exterior = simplify_ring(&rings.next()?, tolerance)?;
            if signed_area(&exterior).abs() < min_area {
                return None;
            }
            let mut out = vec![exterior];
            out.extend(
                rings
                    .filter_map(|r| simplify_ring(&r, tolerance))
                    .filter(|r| signed_area(r).abs() >= min_area),
            );
            Some(out)
        })
        .collect()
}

/// Simplifies an open ring as a polyline closed back to its first point. `None` when fewer
/// than three points remain.
fn simplify_ring(ring: &[[i32; 2]], tolerance: f64) -> Option<Line> {
    if ring.len() < 3 {
        return None;
    }
    if tolerance <= 0.0 {
        return Some(ring.to_vec());
    }
    let mut closed = ring.to_vec();
    closed.push(ring[0]);
    let mut out = simplify_line(&closed, tolerance);
    out.pop();
    (out.len() >= 3).then_some(out)
}

fn signed_area(ring: &[[i32; 2]]) -> i64 {
    let mut sum = 0i64;
    for (i, a) in ring.iter().enumerate() {
        let b = ring[(i + 1) % ring.len()];
        sum += i64::from(a[0]) * i64::from(b[1]) - i64::from(b[0]) * i64::from(a[1]);
    }
    sum
}

/// Joins lines head to tail where exactly two line ends meet (one line's end is the other's
/// start), then simplifies the joined lines with `tolerance` (tile units).
///
/// Lines are never reversed, so direction (one-way streets, river flow) is kept. Joins only
/// happen at points where nothing else ends or starts, so junctions stay junctions. Output order
/// follows the first line of each chain.
#[must_use]
pub fn merge_lines(lines: Vec<Line>, tolerance: f64) -> Vec<Line> {
    let lines: Vec<Line> = lines.into_iter().filter(|l| l.len() >= 2).collect();
    if lines.len() < 2 {
        return lines;
    }
    // Every start and end, by point: (line index, is start).
    let mut ends: HashMap<[i32; 2], Vec<(usize, bool)>> = HashMap::new();
    for (i, line) in lines.iter().enumerate() {
        ends.entry(line[0]).or_default().push((i, true));
        ends.entry(line[line.len() - 1])
            .or_default()
            .push((i, false));
    }
    // The line that continues line `i` at its end, and the one that precedes it at its start.
    let next = |i: usize| -> Option<usize> {
        match ends[&lines[i][lines[i].len() - 1]].as_slice() {
            [(a, true), (b, false)] | [(b, false), (a, true)] if *b == i && *a != i => Some(*a),
            _ => None,
        }
    };
    let prev = |i: usize| -> Option<usize> {
        match ends[&lines[i][0]].as_slice() {
            [(a, false), (b, true)] | [(b, true), (a, false)] if *b == i && *a != i => Some(*a),
            _ => None,
        }
    };

    let mut used = vec![false; lines.len()];
    let mut out = Vec::with_capacity(lines.len());
    for start in 0..lines.len() {
        if used[start] {
            continue;
        }
        // Walk back to the head of the chain (stopping on a cycle), then forward along it.
        let mut head = start;
        while let Some(p) = prev(head)
            && !used[p]
            && p != start
        {
            head = p;
        }
        let mut merged = lines[head].clone();
        used[head] = true;
        let mut joined = false;
        let mut current = head;
        while let Some(n) = next(current)
            && !used[n]
        {
            merged.extend_from_slice(&lines[n][1..]);
            used[n] = true;
            joined = true;
            current = n;
        }
        if joined && tolerance > 0.0 {
            merged = simplify_line(&merged, tolerance);
        }
        out.push(merged);
    }
    out
}

/// Drops lines shorter than `min_length` (tile units) unless they connect, through shared
/// vertices, to other lines adding up to at least `min_length`. A short piece between two
/// junctions of a long road stays; a short isolated road goes.
#[must_use]
pub fn drop_small_networks(lines: Vec<Line>, min_length: f64) -> Vec<Line> {
    let lengths: Vec<f64> = lines.iter().map(|l| line_length(l)).collect();
    if lengths.iter().all(|&len| len >= min_length) {
        return lines;
    }
    // Union-find over lines that share a vertex.
    let mut parent: Vec<usize> = (0..lines.len()).collect();
    let mut owner: HashMap<[i32; 2], usize> = HashMap::new();
    for (i, line) in lines.iter().enumerate() {
        for p in line {
            let j = *owner.entry(*p).or_insert(i);
            let (a, b) = (find(&mut parent, i), find(&mut parent, j));
            if a != b {
                parent[a] = b;
            }
        }
    }
    let mut total = vec![0.0; lines.len()];
    for (i, len) in lengths.iter().enumerate() {
        total[find(&mut parent, i)] += len;
    }
    lines
        .into_iter()
        .enumerate()
        .filter(|(i, _)| lengths[*i] >= min_length || total[find(&mut parent, *i)] >= min_length)
        .map(|(_, line)| line)
        .collect()
}

/// Union-find root of `i`, halving the path on the way.
fn find(parent: &mut [usize], mut i: usize) -> usize {
    while parent[i] != i {
        parent[i] = parent[parent[i]];
        i = parent[i];
    }
    i
}

fn line_length(line: &[[i32; 2]]) -> f64 {
    line.windows(2)
        .map(|w| f64::from(w[1][0] - w[0][0]).hypot(f64::from(w[1][1] - w[0][1])))
        .sum()
}

fn simplify_line(line: &[[i32; 2]], tolerance: f64) -> Line {
    let points: Vec<[f64; 2]> = line
        .iter()
        .map(|p| [f64::from(p[0]), f64::from(p[1])])
        .collect();
    simplify(&points, tolerance)
        .into_iter()
        .map(|p| [p[0] as i32, p[1] as i32])
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn joins_chains_head_to_tail() {
        let lines = vec![
            vec![[10, 0], [20, 0]],
            vec![[0, 0], [10, 0]],
            vec![[20, 0], [30, 5]],
            vec![[100, 100], [110, 100]],
        ];
        assert_eq!(
            merge_lines(lines, 0.0),
            [
                vec![[0, 0], [10, 0], [20, 0], [30, 5]],
                vec![[100, 100], [110, 100]]
            ]
        );
    }

    #[test]
    fn does_not_reverse_or_join_at_junctions() {
        // Opposite directions meeting at (10, 0): not joined.
        let opposite = vec![vec![[0, 0], [10, 0]], vec![[20, 0], [10, 0]]];
        assert_eq!(merge_lines(opposite.clone(), 0.0), opposite);
        // Three lines at (10, 0): a junction, nothing joined.
        let junction = vec![
            vec![[0, 0], [10, 0]],
            vec![[10, 0], [20, 0]],
            vec![[10, 0], [10, 10]],
        ];
        assert_eq!(merge_lines(junction.clone(), 0.0), junction);
    }

    /// Clockwise in y-down space: positive shoelace area.
    fn square(x: i32, y: i32, size: i32) -> Vec<[i32; 2]> {
        vec![[x, y], [x + size, y], [x + size, y + size], [x, y + size]]
    }

    #[test]
    fn unions_touching_and_overlapping_polygons() {
        let polygons = vec![
            vec![square(0, 0, 10)],
            vec![square(10, 0, 10)],   // shares an edge
            vec![square(15, 5, 10)],   // overlaps the second
            vec![square(100, 100, 5)], // apart
        ];
        let mut merged = union_polygons(polygons);
        merged.sort_by_key(|p| p[0].iter().map(|q| q[0]).min());
        assert_eq!(merged.len(), 2);
        let area = |p: &Rings| p.iter().map(|r| signed_area(r)).sum::<i64>();
        // 100 + 100 + 100 - 25 overlap, times 2 (shoelace).
        assert_eq!(area(&merged[0]), 2 * 275);
        assert_eq!(area(&merged[1]), 2 * 25);
        assert!(merged.iter().all(|p| signed_area(&p[0]) > 0));
    }

    /// Whether every edge has the area on one side, covered once, and nothing on the other. It is
    /// not so where a part is wound the wrong way, covered twice, or a line without any width.
    fn is_sound(polygon: &Rings) -> bool {
        let edges: Vec<[[f64; 2]; 2]> = polygon
            .iter()
            .flat_map(|ring| (0..ring.len()).map(|i| [ring[i], ring[(i + 1) % ring.len()]]))
            .map(|edge| edge.map(|p| p.map(f64::from)))
            .collect();
        let winding = |p: [f64; 2]| -> i32 {
            edges
                .iter()
                .filter(|[a, b]| (a[1] > p[1]) != (b[1] > p[1]))
                .filter(|[a, b]| a[0] + (p[1] - a[1]) / (b[1] - a[1]) * (b[0] - a[0]) > p[0])
                .map(|[a, b]| if b[1] > a[1] { 1 } else { -1 })
                .sum()
        };
        edges.iter().all(|[a, b]| {
            let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
            // Off the middle of the edge, where no other corner can touch it.
            let beside = |side: f64| {
                let step = side * 1e-6 / dx.hypot(dy);
                winding([a[0] + 0.37 * dx - step * dy, a[1] + 0.37 * dy + step * dx])
            };
            beside(1.) == 1 && beside(-1.) == 0
        })
    }

    #[test]
    fn shapes_that_rounding_folded_over_are_rebuilt() {
        for ring in [
            // The end of a path, with a hairline left where two pieces of a road cover it.
            vec![
                [41, -128],
                [157, 1975],
                [156, 1975],
                [157, 2004],
                [159, 2030],
                [156, 1975],
                [137, 1973],
            ],
            // The end of a cycle track, of which maps filled only half the width.
            vec![
                [135, 247],
                [5, 1026],
                [-3, 1026],
                [2, 1027],
                [5, 1027],
                [1, 1026],
                [-9, 1026],
                [121, 245],
            ],
            // A zebra bar with a loop of one unit in its side, all at right angles.
            vec![
                [2, 15],
                [0, 10],
                [13, 5],
                [14, 9],
                [15, 9],
                [15, 10],
                [16, 10],
                [16, 9],
                [14, 5],
                [27, 0],
                [28, 5],
            ],
            // The end of a lane, with sides more than a unit apart.
            vec![
                [17, 0],
                [70, 122],
                [67, 123],
                [67, 115],
                [54, 84],
                [53, 85],
                [52, 129],
                [0, 8],
            ],
        ] {
            let mut polygons = vec![vec![ring]];
            assert!(!is_sound(&polygons[0]), "{polygons:?}");
            unfold(&mut polygons);
            assert!(polygons.iter().all(is_sound), "{polygons:?}");
        }
    }

    #[test]
    fn hairlines_are_rebuilt_wherever_they_fold_over() {
        // Hairlines out of the right side of a square and into it, pointed and blunt, all narrower
        // than rounding can tell. Each side has a corner of its own, which rounds its own way.
        let mut seed = 1u64;
        let mut random = |from: f64, to: f64| {
            seed = seed
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            from + (to - from) * (seed >> 11) as f64 / (1u64 << 53) as f64
        };
        let mut folded = 0;
        for i in 0..4000 {
            let (top, y, width) = (random(0., 1.), random(10., 30.), random(0., 0.5));
            let (length, turn) = (random(3., 30.), random(-0.7, 0.7));
            let out = if i % 2 == 0 { length } else { -length };
            let along = |part: f64, below: f64| {
                [
                    40. + out * part * turn.cos(),
                    y + length * part * turn.sin() + below,
                ]
            };
            let blunt = if i % 4 < 2 { width } else { 0. };
            let (upper, lower) = (random(0.1, 0.9), random(0.1, 0.9));
            let square = [
                [0., top],
                [40., top],
                [40., y],
                along(upper, 0.),
                along(1., 0.),
                along(1., blunt),
                along(lower, width * (1. - lower) + blunt * lower),
                [40., y + width],
                [40., 50.],
                [0., 50.],
            ];
            let mut ring: Line = square.map(|p| p.map(|v| v.round() as i32)).to_vec();
            ring.dedup();
            let mut polygons = vec![vec![ring]];
            folded += usize::from(!is_sound(&polygons[0]));
            unfold(&mut polygons);
            assert!(
                polygons.iter().all(is_sound),
                "{square:?} became {polygons:?}"
            );
        }
        assert!(folded > 2000, "only {folded} of the hairlines folded over");
    }

    #[test]
    fn areas_without_folds_stay_as_they_are() {
        let mut hole = square(10, 10, 5);
        hole.reverse();
        let corner = vec![[200, 0], [300, 10], [200, 20]]; // sharp, but not a hairline
        let before = vec![vec![square(0, 0, 100), hole], vec![corner]];
        let mut after = before.clone();
        unfold(&mut after);
        assert_eq!(after, before);
    }

    #[test]
    fn simplifies_rings_and_drops_small_ones() {
        // A square with a 1-unit bump on its top edge, a tiny hole and a tiny separate polygon.
        let bumpy = vec![
            [0, 0],
            [50, 0],
            [51, -1],
            [52, 0],
            [100, 0],
            [100, 100],
            [0, 100],
        ];
        let mut hole = square(10, 10, 2);
        hole.reverse();
        let out = simplify_polygons(
            vec![vec![bumpy, hole], vec![square(500, 500, 2)]],
            2.0,
            16.0,
        );
        assert_eq!(out, vec![vec![square(0, 0, 100)]]);
    }

    #[test]
    fn drops_only_small_networks() {
        // A 2-unit piece between two junctions of a long road stays; a lone 2-unit road goes.
        let lines = vec![
            vec![[0, 0], [10, 0]],
            vec![[10, 0], [12, 0]],
            vec![[12, 0], [22, 0]],
            vec![[10, 0], [10, 10]],
            vec![[12, 0], [12, 10]],
            vec![[50, 50], [52, 50]],
        ];
        let kept = drop_small_networks(lines.clone(), 5.0);
        assert_eq!(kept, lines[..5]);
    }

    #[test]
    fn keeps_holes() {
        let mut hole = square(3, 3, 4);
        hole.reverse();
        let merged = union_polygons(vec![vec![square(0, 0, 10), hole], vec![square(20, 0, 5)]]);
        let with_hole = merged.iter().find(|p| p.len() == 2).unwrap();
        assert!(signed_area(&with_hole[0]) > 0 && signed_area(&with_hole[1]) < 0);
        assert_eq!(
            signed_area(&with_hole[0]) + signed_area(&with_hole[1]),
            2 * 84
        );
    }

    #[test]
    fn handles_cycles_and_simplifies_joins() {
        let ring = vec![
            vec![[0, 0], [10, 0]],
            vec![[10, 0], [10, 10]],
            vec![[10, 10], [0, 0]],
        ];
        let merged = merge_lines(ring, 0.0);
        assert_eq!(merged.len(), 1);
        assert_eq!(merged[0].len(), 4);
        // A straight line cut in two is joined and the cut point dropped.
        let straight = vec![vec![[0, 0], [5, 0]], vec![[5, 0], [10, 0]]];
        assert_eq!(merge_lines(straight, 1.0), [vec![[0, 0], [10, 0]]]);
    }
}
