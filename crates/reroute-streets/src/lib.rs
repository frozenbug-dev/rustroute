//! Street layout rules common to graph guidance and tile rendering.

/// Length of a motorway entry or exit lane, in metres.
pub const SLIP_LANE: f64 = 150.;

/// Two outward bearings in radians form a continuation within 35 degrees.
pub fn straight(a: f64, b: f64) -> bool {
    use std::f64::consts::{PI, TAU};
    ((a - b).rem_euclid(TAU) - PI).abs() <= 35_f64.to_radians()
}

/// Direct lane connections in travel order. Preserve field order for graph files.
#[derive(Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Movement {
    from: i64,
    to: i64,
    // Zero-based lane indices. Parenthesised targets require a lane change.
    direct: Vec<(u8, u8)>,
    counts: [usize; 2],
}

fn lane(s: &str) -> Option<u8> {
    s.trim().parse::<u8>().ok()?.checked_sub(1)
}

impl Movement {
    /// OSM ways in travel order.
    pub fn ways(&self) -> (i64, i64) {
        (self.from, self.to)
    }

    pub fn parse(from: i64, to: i64, text: &str) -> Option<Self> {
        let mut direct = Vec::new();
        let mut counts = [0; 2];
        for field in text.split('|') {
            let (source, targets) = field.split_once(':')?;
            let a = lane(source)?;
            counts[0] = counts[0].max(usize::from(a) + 1);
            for target in targets.split(',').map(str::trim) {
                let change = target.strip_prefix('(').and_then(|v| v.strip_suffix(')'));
                let b = lane(change.unwrap_or(target))?;
                counts[1] = counts[1].max(usize::from(b) + 1);
                if change.is_none() {
                    direct.push((a, b));
                }
            }
        }
        direct.sort_unstable();
        direct.dedup();
        Some(Self {
            from,
            to,
            direct,
            counts,
        })
    }

    /// All trunk lanes are reached in order, with at least one source
    /// serving consecutive targets. No crossing or skipped source.
    pub fn fans_out(&self, n: usize, total: usize) -> bool {
        n < total
            && self.counts == [n, total]
            && self.direct.len() == total
            && self.direct.first().is_some_and(|p| p.0 == 0)
            && self
                .direct
                .last()
                .is_some_and(|p| usize::from(p.0) + 1 == n)
            && self
                .direct
                .iter()
                .enumerate()
                .all(|(i, &(_, b))| usize::from(b) == i)
            && self
                .direct
                .windows(2)
                .all(|p| p[1].0.checked_sub(p[0].0).is_some_and(|step| step <= 1))
    }

    /// The branch must have one direct continuation per lane. A repeated target
    /// or a skipped lane cannot be drawn as a continuous bundle of dividers.
    pub fn start(&self, total: usize, n: usize, split: bool) -> Option<usize> {
        let limits = if split { [total, n] } else { [n, total] };
        if self.counts[0] > limits[0] || self.counts[1] > limits[1] || self.direct.len() != n {
            return None;
        }
        let &(a, b) = self.direct.first()?;
        let first = usize::from(if split { a } else { b });
        for (i, &(x, y)) in self.direct.iter().enumerate() {
            let pair = if split { (x, y) } else { (y, x) };
            if (usize::from(pair.0), usize::from(pair.1)) != (first + i, i) {
                return None;
            }
        }
        // Count from the driver's left, including at a split.
        Some(first)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn split_starts_at_drivers_left() {
        let lanes = Movement::parse(1, 2, "2:1,(2)|3:2,2").unwrap();
        assert_eq!(lanes.start(3, 2, true), Some(1));
        assert_eq!(lanes.start(2, 2, true), None);
        assert!(Movement::parse(1, 2, "0:1").is_none());
    }
}
