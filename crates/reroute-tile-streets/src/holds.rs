//! Whether one ring covers another. Much cheaper than finding out from their union.

type Point = [f64; 2];

/// Rings may cross each other by this much and still count as covered, in metres.
const SLACK: f64 = 0.001;

/// Whether `outer` covers everything inside `inner`. `outer` must not cross itself: then it has
/// no holes, and it is enough to follow the edges of `inner`, which may cross themselves.
pub(super) fn holds(outer: &[Point], inner: &[Point]) -> bool {
    let Some(&last) = inner.last() else {
        return true;
    };
    let mut from = last;
    // Nothing changes along `inner` until it comes near an edge of `outer`.
    let mut known = false;
    let mut contacts = Vec::new();
    inner.iter().all(|&to| {
        let start = std::mem::replace(&mut from, to);
        let d = [to[0] - start[0], to[1] - start[1]];
        let length = d[0].hypot(d[1]);
        if length < 1e-9 {
            return true;
        }
        let u = [d[0] / length, d[1] / length];
        contacts_along(outer, start, u, length, &mut contacts);
        if contacts.is_empty() && known {
            return true;
        }
        contacts.push(length);
        contacts.sort_unstable_by(f64::total_cmp);
        let mut at = 0.;
        for &next in &contacts {
            if next - at > SLACK {
                let middle = f64::midpoint(at, next);
                if !covers(outer, [start[0] + middle * u[0], start[1] + middle * u[1]]) {
                    return false;
                }
            }
            at = next;
        }
        // A contact at the very end belongs to the next edge as well, which finds it again.
        known = true;
        true
    })
}

/// Distances along an edge at which a ring touches or crosses it.
fn contacts_along(ring: &[Point], start: Point, u: Point, length: f64, contacts: &mut Vec<f64>) {
    contacts.clear();
    let place = |p: &Point| {
        let d = [p[0] - start[0], p[1] - start[1]];
        (d[0] * u[0] + d[1] * u[1], u[0] * d[1] - u[1] * d[0])
    };
    let mut add = |at: f64| {
        if (-SLACK..=length + SLACK).contains(&at) {
            contacts.push(at.clamp(0., length));
        }
    };
    let mut a = place(&ring[ring.len() - 1]);
    for p in ring {
        let b = place(p);
        if b.1.abs() <= SLACK {
            add(b.0);
        } else if (a.1 > SLACK && b.1 < 0.) || (a.1 < -SLACK && b.1 > 0.) {
            add(a.0 + (b.0 - a.0) * a.1 / (a.1 - b.1));
        }
        a = b;
    }
}

/// Whether a point is inside a ring or on its edge.
fn covers(ring: &[Point], p: Point) -> bool {
    let mut inside = false;
    let mut a = ring[ring.len() - 1];
    for &b in ring {
        // Most edges are above or below the point.
        if p[1] >= a[1].min(b[1]) - SLACK && p[1] <= a[1].max(b[1]) + SLACK {
            let d = [b[0] - a[0], b[1] - a[1]];
            let e = [p[0] - a[0], p[1] - a[1]];
            if p[0] >= a[0].min(b[0]) - SLACK && p[0] <= a[0].max(b[0]) + SLACK {
                let t = (d[0] * e[0] + d[1] * e[1]) / (d[0] * d[0] + d[1] * d[1]).max(1e-18);
                let t = t.clamp(0., 1.);
                if (e[0] - t * d[0]).powi(2) + (e[1] - t * d[1]).powi(2) <= SLACK * SLACK {
                    return true;
                }
            }
            if (a[1] > p[1]) != (b[1] > p[1]) && p[0] < a[0] + d[0] * e[1] / d[1] {
                inside = !inside;
            }
        }
        a = b;
    }
    inside
}

#[cfg(test)]
mod tests {
    use super::*;

    const SQUARE: [Point; 4] = [[0., 0.], [10., 0.], [10., 10.], [0., 10.]];
    /// A square with a bay from the top, 2 m wide and 5 m deep.
    const BAY: [Point; 8] = [
        [0., 0.],
        [10., 0.],
        [10., 10.],
        [6., 10.],
        [6., 5.],
        [4., 5.],
        [4., 10.],
        [0., 10.],
    ];

    #[test]
    fn a_ring_covers_itself_and_what_shares_its_edges() {
        assert!(holds(&SQUARE, &SQUARE));
        assert!(holds(&BAY, &BAY));
        assert!(holds(&SQUARE, &BAY));
        assert!(holds(&SQUARE, &[[0., 2.], [10., 2.], [10., 4.], [0., 4.]]));
        assert!(holds(&BAY, &[[0., 0.], [10., 0.], [10., 5.], [0., 5.]]));
    }

    #[test]
    fn corners_inside_are_not_enough() {
        // All four corners are in the square, but the strip crosses its bay.
        assert!(!holds(&BAY, &[[1., 6.], [9., 6.], [9., 8.], [1., 8.]]));
        // Along the top the strip runs between two corners of the bay.
        assert!(!holds(&BAY, &SQUARE));
        assert!(!holds(&BAY, &[[4., 7.], [6., 7.], [6., 10.], [4., 10.]]));
    }

    #[test]
    fn something_outside_is_not_covered() {
        assert!(!holds(&SQUARE, &[[11., 1.], [12., 1.], [12., 2.]]));
        assert!(!holds(&SQUARE, &[[9., 1.], [10.1, 1.], [9., 2.]]));
        // A hair over the edge does not count.
        assert!(holds(&SQUARE, &[[9., 1.], [10.0005, 1.], [9., 2.]]));
    }

    #[test]
    fn inner_rings_may_wind_either_way_and_cross_themselves() {
        let mut ring = vec![[1., 1.], [9., 9.], [9., 1.], [1., 9.]];
        assert!(holds(&SQUARE, &ring));
        ring.reverse();
        assert!(holds(&SQUARE, &ring));
        ring[0] = [-1., 9.];
        assert!(!holds(&SQUARE, &ring));
    }
}
