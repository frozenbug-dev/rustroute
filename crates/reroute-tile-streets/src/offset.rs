//! Parallel lines and flat-ended strips in local metres, with positive offsets to the left.

use i_overlay::{
    core::{fill_rule::FillRule, overlay_rule::OverlayRule},
    float::{scale::FixedScaleFloatOverlay, simplify::SimplifyShape, single::SingleFloatOverlay},
};
use reroute_tile_geom::{Polygon, Ring, polygons_area};
use std::{cell::OnceCell, f64::consts::FRAC_PI_2};

type Point = [f64; 2];

fn add(a: Point, b: Point) -> Point {
    [a[0] + b[0], a[1] + b[1]]
}

fn scale(a: Point, k: f64) -> Point {
    [a[0] * k, a[1] * k]
}

fn normal(a: Point, b: Point) -> Point {
    let (x, y) = (b[0] - a[0], b[1] - a[1]);
    scale([-y, x], 1.0 / x.hypot(y))
}

fn cross(a: Point, b: Point) -> f64 {
    a[0] * b[1] - a[1] * b[0]
}

/// A new segment can cross several earlier offsets on a tight inside bend.
/// Cut the loop at the first crossing along the existing edge. Intersect finite
/// segments so a near reversal never sends a marking far beyond the road.
/// Returns whether only the corner itself was cut, and nothing before it.
fn join_inner(edge: &mut Ring, start: Point, end: Point) -> bool {
    let v = add(end, scale(start, -1.0));
    for (i, pair) in edge.windows(2).enumerate() {
        let u = add(pair[1], scale(pair[0], -1.0));
        let det = cross(u, v);
        if det == 0.0 {
            continue;
        }
        let delta = add(start, scale(pair[0], -1.0));
        let t = cross(delta, v) / det;
        let s = cross(delta, u) / det;
        if (0.0..=1.0).contains(&t) && (0.0..=1.0).contains(&s) {
            let hit = add(pair[0], scale(u, t));
            let last = i + 2 == edge.len();
            edge.truncate(i + 1);
            edge.push(hit);
            return last;
        }
    }
    edge.push(start);
    false
}

/// The line at `offset` from `line`, without the area in between. Adjacent points
/// must be distinct.
pub(super) fn parallel(line: &[Point], offset: f64) -> Ring {
    trace(line, offset, |_| {}).0
}

/// Follows `line` at `offset` and hands out the pieces of the area it sweeps. Also returns
/// whether every inner corner cut only itself: on a straight line there is nothing to cut.
fn trace(line: &[Point], offset: f64, mut piece: impl FnMut(Ring)) -> (Ring, bool) {
    if offset == 0.0 {
        return (line.to_vec(), true);
    }
    let mut edge = Vec::new();
    let mut previous = None;
    let mut clean = true;
    for pair in line.windows(2) {
        let (a, b) = (pair[0], pair[1]);
        let n = normal(a, b);
        let start = add(a, scale(n, offset));
        let end = add(b, scale(n, offset));
        piece(vec![a, b, end, start]);
        if let Some(prev) = previous {
            let sum = add(prev, n);
            let denom = sum[0] * sum[0] + sum[1] * sum[1];
            if cross(prev, n) * offset >= 0.0 {
                let cut = join_inner(&mut edge, start, end);
                clean &= cut || cross(prev, n).abs() < 1e-9;
            } else {
                let before = edge.pop().unwrap();
                // The mitre length in units of strip width is 2 / |prev + n|.
                // Wind the join like the rectangles so overlaps stay filled.
                if denom >= 4.0 / 9.0 {
                    let tip = add(a, scale(sum, 2.0 * offset / denom));
                    piece(vec![a, start, tip, before]);
                    edge.push(tip);
                } else {
                    piece(vec![a, start, before]);
                    edge.extend([before, start]);
                }
            }
        } else {
            edge.push(start);
        }
        edge.push(end);
        previous = Some(n);
    }
    edge.dedup();
    (edge, clean)
}

/// How a line bends, compared with the strips beside it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd)]
enum Bends {
    /// Some corner is too sharp for the strips, or too close to the next one.
    Swallowed,
    /// Every strip keeps a stretch of each segment, but the line may come back to itself.
    Fitting,
    /// The headings also span at most a right angle, so the strips cannot overlap.
    Gentle,
}

/// Bends of a line with strips up to `reach` metres to either side. A corner fits if the
/// square ends of both its strips stay within half of the other segment.
fn bends(line: &[Point], reach: f64) -> Bends {
    let (mut heading, mut least, mut most) = (0_f64, 0_f64, 0_f64);
    for w in line.windows(3) {
        let u = add(w[1], scale(w[0], -1.0));
        let v = add(w[2], scale(w[1], -1.0));
        let (a, b) = (u[0].hypot(u[1]), v[0].hypot(v[1]));
        let (sine, cosine) = (cross(u, v), u[0] * v[0] + u[1] * v[1]);
        // `sine` still holds the length of both segments.
        if cosine <= 0.0 || 2.0 * reach * sine.abs() > a * b * a.min(b) {
            return Bends::Swallowed;
        }
        heading += sine.atan2(cosine);
        least = least.min(heading);
        most = most.max(heading);
    }
    if most - least <= FRAC_PI_2 {
        Bends::Gentle
    } else {
        Bends::Fitting
    }
}

/// The edge follows the way. The area extends from the way to the edge.
pub(super) struct Side<'a> {
    pub edge: Ring,
    line: &'a [Point],
    offset: f64,
    /// Every inner corner of the edge cut only itself.
    clean: bool,
    /// Only needed where a tight bend swallows part of an edge.
    area: OnceCell<Vec<Polygon>>,
}

impl<'a> Side<'a> {
    /// Adjacent points must be distinct.
    pub(super) fn new(line: &'a [Point], offset: f64) -> Self {
        let (edge, clean) = trace(line, offset, |_| {});
        Self {
            edge,
            line,
            offset,
            clean,
            area: OnceCell::new(),
        }
    }

    /// Each piece contributes a rectangle. Overlaps on the inside of a bend fill once, even
    /// when a short piece is swallowed whole.
    fn area(&self) -> &Vec<Polygon> {
        self.area.get_or_init(|| {
            let mut pieces = Vec::new();
            trace(self.line, self.offset, |piece| pieces.push(piece));
            if pieces.is_empty() {
                Vec::new()
            } else {
                pieces.simplify_shape(FillRule::NonZero)
            }
        })
    }

    fn straddles(&self, right: &Self) -> bool {
        self.offset >= 0.0 && right.offset <= 0.0
    }

    /// Directly join adjacent edges at their ends. Subtracting separately rounded
    /// buffers can leave sub-millimetre spikes reaching back to the center line,
    /// which can expand into triangles when quantized to z15.
    pub(super) fn band(&self, right: &Self) -> Vec<Polygon> {
        // Counterclockwise, like everything the overlays return.
        let mut ring = right.edge.clone();
        ring.extend(self.edge.iter().rev());
        let bends = if self.clean && right.clean {
            bends(self.line, self.offset.abs().max(right.offset.abs()))
        } else {
            Bends::Swallowed
        };
        // The edges of a gentle strip meet neither themselves nor each other.
        if bends == Bends::Gentle && self.offset > right.offset {
            return vec![vec![ring]];
        }
        let direct = ring.simplify_shape(FillRule::NonZero);
        // Where all corners fit, the ring is a chain of pieces that all wind the same way, one
        // for each segment, and so covers exactly their union. That is all there is to a strip
        // on both sides of the line. One beside it can also reach into the ground between the
        // line and another part of the strip.
        if bends == Bends::Fitting && self.straddles(right) {
            return direct;
        }
        let mut buffered = self.sided_band(right);
        // Tight bends can swallow part of an offset. In that case the joined
        // edges cut off a corner and the single-sided buffers preserve it.
        if (polygons_area(&direct) - polygons_area(&buffered)).abs() < 0.001 {
            direct
        } else {
            for ring in buffered.iter_mut().flatten() {
                remove_spikes(ring);
            }
            buffered.retain(|p| p[0].len() >= 3);
            buffered
        }
    }

    fn sided_band(&self, right: &Self) -> Vec<Polygon> {
        if self.offset == 0.0 {
            return right.area().clone();
        }
        if right.offset == 0.0 {
            return self.area().clone();
        }
        if right.offset > 0.0 {
            self.area()
                .overlay(right.area(), OverlayRule::Difference, FillRule::NonZero)
        } else if self.offset < 0.0 {
            right
                .area()
                .overlay(self.area(), OverlayRule::Difference, FillRule::NonZero)
        } else {
            // All pieces at once. Those on the right wind the other way, and would cancel out
            // where they overlap the ones on the left.
            let mut pieces = Vec::new();
            trace(self.line, self.offset, |piece| pieces.push(piece));
            trace(right.line, right.offset, |mut piece| {
                piece.reverse();
                pieces.push(piece);
            });
            pieces.simplify_shape(FillRule::NonZero)
        }
    }
}

/// The union of areas on a grid of `steps` per metre. The library's own choice is the finest
/// grid the areas fit on. There, areas that share an edge cross each other many times along it,
/// which takes several passes to sort out and can leave slits between them.
pub(super) fn union(areas: &Vec<Polygon>, steps: f64) -> Vec<Polygon> {
    let nothing = Vec::<Polygon>::new();
    areas
        .overlay_with_fixed_scale(&nothing, OverlayRule::Subject, FillRule::NonZero, steps)
        .unwrap_or_else(|_| areas.simplify_shape(FillRule::NonZero))
}

/// A difference of two buffers can run out and back along the same end
/// cap. Remove sub-millimetre slivers before rounding creates a triangle.
pub(super) fn remove_spikes(ring: &mut Ring) {
    let mut i = 0;
    while i < ring.len() && ring.len() >= 3 {
        let tip = ring[i];
        let a = add(ring[(i + ring.len() - 1) % ring.len()], scale(tip, -1.));
        let b = add(ring[(i + 1) % ring.len()], scale(tip, -1.));
        let length = a[0].hypot(a[1]).max(b[0].hypot(b[1]));
        if a[0] * b[0] + a[1] * b[1] > 0. && cross(a, b).abs() < 0.001 * length {
            ring.remove(i);
            i = i.saturating_sub(1);
        } else {
            i += 1;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::Dice;

    #[test]
    fn removes_a_retraced_cap_but_preserves_the_strip() {
        let mut ring = vec![[0., 0.], [6., 0.], [6., 6.], [6.00001, 1.5], [0., 1.5]];
        remove_spikes(&mut ring);
        assert_eq!(ring, [[0., 0.], [6., 0.], [6.00001, 1.5], [0., 1.5]]);
    }

    #[test]
    fn a_gentle_strip_is_one_ring_of_the_right_size() {
        let line = [[0., 0.], [30., 0.], [55., 8.], [80., 30.], [85., 60.]];
        // Bends are measured like angles on paper: these are all to the left, and add up to 80°.
        assert_eq!(bends(&line, 6.), Bends::Gentle);
        let length = |offset: f64| {
            let headings = line
                .windows(2)
                .map(|w| (w[1][1] - w[0][1]).atan2(w[1][0] - w[0][0]));
            let headings = headings.collect::<Vec<_>>();
            let pieces = line
                .windows(2)
                .map(|w| (w[1][0] - w[0][0]).hypot(w[1][1] - w[0][1]));
            // Both pieces at a corner lose this much on its inside, and gain it on the outside.
            let corners = headings
                .windows(2)
                .map(|h| offset * ((h[1] - h[0]) / 2.).tan());
            pieces.sum::<f64>() - 2. * corners.sum::<f64>()
        };
        for (left, right) in [(6., -4.), (5., 2.), (-1., -4.5), (3., 0.)] {
            let strip = Side::new(&line, left).band(&Side::new(&line, right));
            assert_eq!((strip.len(), strip[0].len()), (1, 1));
            let ring = &strip[0][0];
            let next = ring.iter().cycle().skip(1);
            // Positive, because the ring runs counterclockwise.
            let area = ring.iter().zip(next).map(|(&a, &b)| cross(a, b) / 2.);
            let expected = (left - right) * f64::midpoint(length(left), length(right));
            assert!((area.sum::<f64>() - expected).abs() < 1e-9);
        }
    }

    #[test]
    fn strips_cover_the_ground_beside_any_line() {
        let mut dice = Dice(1);
        let mut kinds = [0; 3];
        for round in 0..300 {
            // Gentle curves, ramps that cross themselves, and zigzags tighter than the strips.
            let (turns, lengths) = [
                ([-0.3, 0.3], [15., 40.]),
                ([0.4, 0.8], [14., 22.]),
                ([-2.2, 2.2], [1., 40.]),
            ][round % 3];
            let line = wander(&mut dice, turns, lengths);
            let (out, left) = (dice.roll(-9., -0.5), dice.roll(0.5, 9.));
            kinds[bends(&line, left.max(-out)) as usize] += 1;
            for [right, left] in [[out, left], [out, out / 2.], [left / 2., left], [out, 0.]] {
                let strip = Side::new(&line, left).band(&Side::new(&line, right));
                let covered = |p| {
                    let [l, r] = [left, right].map(|offset| beside(&line, offset, p));
                    // Where a road meets itself, the strips closer to its line come first.
                    if right > 0. {
                        l && !r
                    } else if left < 0. {
                        r && !l
                    } else {
                        l || r
                    }
                };
                for _ in 0..100 {
                    let i = dice.roll(0., (line.len() - 1) as f64) as usize;
                    let (along, aside) = (dice.roll(-0.2, 1.2), dice.roll(-12., 12.));
                    let n = normal(line[i], line[i + 1]);
                    let d = add(line[i + 1], scale(line[i], -1.));
                    let p = add(add(line[i], scale(d, along)), scale(n, aside));
                    // Rounding decides within a few centimetres of an edge.
                    let around = [[0.03, 0.], [-0.03, 0.], [0., 0.03], [0., -0.03]];
                    if around.iter().all(|&d| covered(add(p, d)) == covered(p)) {
                        assert_eq!(
                            inside(&strip, p),
                            covered(p),
                            "{p:?}, {line:?}, {left}, {right}"
                        );
                    }
                }
            }
        }
        assert!(kinds.iter().all(|&n| n > 30), "{kinds:?}");
    }

    /// A line of up to 13 pieces. Turns are in radians, lengths in metres.
    fn wander(dice: &mut Dice, turns: [f64; 2], lengths: [f64; 2]) -> Ring {
        let (mut line, mut heading) = (vec![[0., 0.]], dice.roll(-3., 3.));
        for _ in 0..dice.roll(3., 14.) as usize {
            let (length, [x, y]) = (dice.roll(lengths[0], lengths[1]), line[line.len() - 1]);
            line.push([x + length * heading.cos(), y + length * heading.sin()]);
            heading += dice.roll(turns[0], turns[1]);
        }
        line
    }

    /// Whether a point lies between a line and an offset from it: beside one of the pieces, or
    /// in the outer corner between two of them. Found without the edge of a strip.
    fn beside(line: &[Point], offset: f64, p: Point) -> bool {
        // The direction of each piece, and how far the point is past its start, past its end
        // and to the side.
        let pieces = line.windows(2).map(|w| {
            let d = [w[1][0] - w[0][0], w[1][1] - w[0][1]];
            let e = [p[0] - w[0][0], p[1] - w[0][1]];
            let length = d[0].hypot(d[1]);
            let along = (d[0] * e[0] + d[1] * e[1]) / length;
            let aside = (d[0] * e[1] - d[1] * e[0]) / length * offset.signum();
            (d, along, along - length, aside)
        });
        let pieces = pieces.collect::<Vec<_>>();
        let width = offset.abs();
        let on_piece = |&(_, start, end, aside): &(Point, f64, f64, f64)| {
            start >= 0. && end <= 0. && aside >= 0. && aside <= width
        };
        pieces.iter().any(on_piece)
            || pieces.windows(2).any(|w| {
                let (a, b) = (w[0], w[1]);
                let outer = (a.0[0] * b.0[1] - a.0[1] * b.0[0]) * offset < 0.;
                outer && a.2 > 0. && b.1 < 0. && a.3.max(b.3) <= width
            })
    }

    fn inside(polygons: &[Polygon], [x, y]: Point) -> bool {
        let edges = polygons
            .iter()
            .flatten()
            .flat_map(|ring| ring.iter().zip(ring.iter().cycle().skip(1)));
        let crossed = edges.filter(|(a, b)| {
            (a[1] > y) != (b[1] > y) && x < a[0] + (y - a[1]) * (b[0] - a[0]) / (b[1] - a[1])
        });
        crossed.count() % 2 == 1
    }
}
