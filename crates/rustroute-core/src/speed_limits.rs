//! Posted speed limits along a found route, for a client that shows the sign beside the speed.
use crate::{Mode, Policy, Route};
use serde::Serialize;

/// The posted limit on one stretch of the route.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct SpeedLimit {
    /// Inclusive indices into the route geometry. Consecutive stretches share a boundary point.
    pub geometry_range: [usize; 2],
    /// The legal limit in km/h, not the speed the route expects to drive.
    pub kph: u8,
}

impl SpeedLimit {
    /// Append `self`, extending the last stretch when the same limit simply continues.
    pub fn append_to(self, limits: &mut Vec<Self>) {
        match limits.last_mut() {
            Some(last)
                if last.kph == self.kph && last.geometry_range[1] == self.geometry_range[0] =>
            {
                last.geometry_range[1] = self.geometry_range[1];
            }
            _ => limits.push(self),
        }
    }
}

impl Policy<'_> {
    /// The posted limits along `route`, in order. Stretches without a known limit are left out:
    /// a guessed sign would be worse than none. `None` unless the policy is for a car, as the
    /// limits do not describe how a bike or a pedestrian moves.
    pub fn speed_limits(&self, route: &Route) -> Option<Vec<SpeedLimit>> {
        if self.mode != Mode::Car {
            return None;
        }
        let mut limits = Vec::new();
        let mut start = 0;
        for (step, &end) in route.trace.iter().zip(&route.ends) {
            if let Some(kph) = self.posted_limit(step.arc) {
                SpeedLimit {
                    geometry_range: [start, end],
                    kph,
                }
                .append_to(&mut limits);
            }
            start = end;
        }
        Some(limits)
    }
}

#[cfg(test)]
mod tests {
    use crate::{ALL, Coord, GraphBuilder, Mode, Profile, Span, TripContext, VertexId};

    /// Five roads in a line, limited to 50, 50, nothing, 50 and 70 (30 driving back).
    #[test]
    fn limits_merge_leave_gaps_and_follow_the_direction() {
        let mut b = GraphBuilder::default();
        let at = |x| Coord {
            lat_e7: 0,
            lon_e7: x * 10_000,
        };
        let v: Vec<VertexId> = (0..6)
            .map(|i| b.vertex(i64::from(i), at(i), ALL).unwrap())
            .collect();
        let roads: [&[(&str, &str)]; 5] = [
            &[("maxspeed", "50")],
            &[("maxspeed", "RO:urban")],
            &[],
            &[("maxspeed", "50")],
            &[("maxspeed", "70"), ("maxspeed:backward", "30")],
        ];
        for (i, tags) in roads.iter().enumerate() {
            let facts = tags
                .iter()
                .chain(&[("highway", "primary")])
                .map(|&(k, v)| (k.to_owned(), v.to_owned()))
                .collect();
            let class = b.add_class(&facts).unwrap();
            let span = Span {
                way: i as i64 + 1,
                first: 0,
                last: 1,
            };
            b.classified_segment(v[i], v[i + 1], span, &[], class)
                .unwrap();
        }
        let g = b.build().unwrap();
        let limits = |mode, from: usize, to: usize| {
            let policy = g
                .policy(&Profile::new(mode), &TripContext::default())
                .unwrap();
            let route = policy.route_vertices(v[from], v[to], false).unwrap();
            policy.speed_limits(&route).map(|limits| {
                limits
                    .iter()
                    .map(|l| (l.geometry_range, l.kph))
                    .collect::<Vec<_>>()
            })
        };
        assert_eq!(
            limits(Mode::Car, 0, 5),
            Some(vec![([0, 2], 50), ([3, 4], 50), ([4, 5], 70)])
        );
        assert_eq!(
            limits(Mode::Car, 5, 0),
            Some(vec![([0, 1], 30), ([1, 2], 50), ([3, 5], 50)])
        );
        assert_eq!(limits(Mode::Car, 2, 3), Some(vec![]));
        assert_eq!(limits(Mode::Bike, 0, 5), None);
    }
}
