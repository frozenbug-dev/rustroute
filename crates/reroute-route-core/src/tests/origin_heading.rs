use super::{
    Cancel, Coord, GraphBuilder, Heading, Mode, Policy, Route, Span, link, street, vertex,
};

fn point(lon_e7: i32, lat_e7: i32) -> Coord {
    Coord { lat_e7, lon_e7 }
}

fn depart(car: &Policy<'_>, from: Coord, to: Coord, degrees: f64) -> Route {
    let heading = Heading::from_degrees(degrees).unwrap();
    car.route_through_with_heading(
        &[from, to],
        1.,
        false,
        false,
        Some(heading),
        &Cancel::default(),
    )
    .unwrap()
    .remove(0)
}

#[test]
fn heading_prefers_a_nearby_one_way_only_at_the_origin() {
    // Both lanes run north/south, joined at their northern end. The fix is
    // 1 m from the southbound lane. The northbound lane is 10 m or 555 m away.
    for (gap, can_cross) in [(1000, true), (50_000, true), (1000, false)] {
        let mut b = GraphBuilder::default();
        let nw = vertex(&mut b, 1, 0, 50_000);
        let sw = vertex(&mut b, 2, 0, -50_000);
        let ne = vertex(&mut b, 3, gap, 50_000);
        let se = vertex(&mut b, 4, gap, -50_000);
        let south = link(&mut b, nw, sw, 1, 40);
        // Both OSM ways are drawn south. Only the second permits travel north.
        let span = Span {
            way: 2,
            first: 0,
            last: 1,
        };
        let north = b
            .segment(ne, se, span, &[], [[0; 3], [40; 3]])
            .unwrap()
            .arc(true);
        // Reverse the crossover in the last case. The northbound snap
        // now leads nowhere and the retry must reconsider the origin snap.
        let (from, to) = if can_cross { (ne, nw) } else { (nw, ne) };
        link(&mut b, from, to, 3, 40);
        let prefer_north = can_cross && gap == 1000;
        let graph = b.build().unwrap();
        let car = graph.default_policy(Mode::Car);
        let points = [point(100, 0), point(100, -5000), point(100, -10_000)];
        for connected in [false, true] {
            for degrees in [0., 359.] {
                let heading = Heading::from_degrees(degrees).unwrap();
                let legs = car
                    .route_through_with_heading(
                        &points,
                        1000.,
                        connected,
                        false,
                        Some(heading),
                        &Cancel::default(),
                    )
                    .unwrap();
                let [start, via] = legs[0].snaps.unwrap();
                let [_, end] = legs[1].snaps.unwrap();
                let expected = if prefer_north { north } else { south };
                assert_eq!(start.segment, expected.segment());
                assert_eq!(legs[0].trace[0].arc, expected);
                assert_eq!(via.segment, south.segment());
                assert_eq!(end.segment, south.segment());
                let projected = point(if prefer_north { gap } else { 0 }, 0);
                assert_eq!(
                    (start.distance_m * 1000.).round() as u64,
                    points[0].distance_mm(projected)
                );
            }
        }
    }
}

#[test]
fn departure_at_a_vertex_or_on_a_segment_allows_a_real_u_turn() {
    let mut b = GraphBuilder::default();
    let west = vertex(&mut b, 1, -10_000, 0);
    let start = vertex(&mut b, 2, 0, 0);
    let junction = vertex(&mut b, 3, 10_000, 0);
    let north = vertex(&mut b, 4, 10_000, 10_000);
    let south = vertex(&mut b, 5, 10_000, -10_000);
    let first = street(&mut b, west, start, 1);
    let second = street(&mut b, start, junction, 2);
    link(&mut b, junction, north, 3, 40);
    link(&mut b, junction, south, 4, 40);
    let graph = b.build().unwrap();
    for accelerated in [false, true] {
        let car = graph
            .default_policy(Mode::Car)
            .with_acceleration(accelerated);
        for origin in [point(0, 0), point(5000, 0)] {
            let goal = point(-10_000, 0);
            let east = depart(&car, origin, goal, 90.);
            let arcs: Vec<_> = east.trace.iter().map(|t| t.arc).collect();
            assert_eq!(
                arcs,
                [
                    second,
                    second.segment().arc(true),
                    first.segment().arc(true)
                ]
            );
            assert_eq!(east.weight - east.duration_ms, 20_000);
            // Perpendicular is still allowed, but a westward start at 91° is not.
            assert!(depart(&car, origin, goal, 180.).trace[0].reverse);
            assert_eq!(depart(&car, origin, goal, 179.).trace[0].arc, second);
            assert!(car.route(origin, goal, 1., false, false).unwrap().trace[0].reverse);
        }
    }
}

#[test]
fn departure_uses_the_local_direction_inside_a_curved_segment() {
    let mut b = GraphBuilder::default();
    let a = vertex(&mut b, 1, 0, 0);
    let z = vertex(&mut b, 2, 30_000, 20_000);
    // The two ends point east in way order, but the middle piece points west.
    let bends = [
        point(30_000, 0),
        point(30_000, 10_000),
        point(0, 10_000),
        point(0, 20_000),
    ];
    let span = Span {
        way: 1,
        first: 0,
        last: 5,
    };
    b.segment(a, z, span, &bends, [[40; 3]; 2]).unwrap();
    let graph = b.build().unwrap();
    let car = graph.default_policy(Mode::Car);
    for (heading, goal_x, reverse) in [(270., 20_000, false), (90., 10_000, true)] {
        let trace = depart(&car, point(15_000, 10_000), point(goal_x, 10_000), heading).trace;
        assert_eq!(trace.len(), 2);
        assert_eq!(trace[0].reverse, reverse);
        assert_eq!(trace[1].reverse, !reverse);
    }
}

#[test]
fn a_forward_exit_with_no_path_retries_without_the_heading() {
    let mut b = GraphBuilder::default();
    let start = vertex(&mut b, 1, 0, 0);
    let end = vertex(&mut b, 2, -10_000, 0);
    let dead_end = vertex(&mut b, 3, 10_000, 0);
    let west = link(&mut b, start, end, 1, 40);
    link(&mut b, start, dead_end, 2, 40);
    let graph = b.build().unwrap();
    let car = graph.default_policy(Mode::Car);
    let route = depart(&car, point(0, 0), point(-10_000, 0), 90.);
    assert_eq!(route.trace[0].arc, west);
}

#[test]
fn repeated_interior_via_keeps_the_approach_until_a_real_turn() {
    let mut b = GraphBuilder::default();
    let west = vertex(&mut b, 1, -10_000, 0);
    let junction = vertex(&mut b, 2, 10_000, 0);
    let north = vertex(&mut b, 3, 10_000, 10_000);
    let south = vertex(&mut b, 4, 10_000, -10_000);
    let east = street(&mut b, west, junction, 1);
    link(&mut b, junction, north, 2, 40);
    link(&mut b, junction, south, 3, 40);
    let graph = b.build().unwrap();
    let car = graph.default_policy(Mode::Car);
    let origin = point(-10_000, 0);
    let via = point(0, 0);
    let legs = car
        .route_through(
            &[origin, via, via, origin],
            1.,
            false,
            false,
            &Cancel::default(),
        )
        .unwrap();
    assert_eq!(legs[0].trace[0].arc, east);
    assert!(legs[1].trace.is_empty());
    let back = &legs[2];
    let arcs: Vec<_> = back.trace.iter().map(|t| t.arc).collect();
    assert_eq!(arcs, [east, east.segment().arc(true)]);
    assert_eq!(back.trace[0].end_mm, graph.segment(east).length_mm);
    assert_eq!(back.weight - back.duration_ms, 20_000);
}

#[test]
fn approaches_to_a_via_remain_distinct_even_when_turns_are_free() {
    let mut b = GraphBuilder::default();
    let start = vertex(&mut b, 1, 10_000, 5000);
    let via = vertex(&mut b, 2, 0, 0);
    let goal = vertex(&mut b, 3, 10_000, 0);
    // Both approaches connect the same vertices. The short one arrives
    // southwest. Only the longer one arrives due south, allowing the 90° turn east.
    let short = link(&mut b, start, via, 1, 40);
    let bends = [point(0, 10_000), point(10_000, 10_000)];
    let span = Span {
        way: 2,
        first: 0,
        last: 3,
    };
    let long = b
        .segment(via, start, span, &bends, [[0; 3], [40; 3]])
        .unwrap()
        .arc(true);
    let east = link(&mut b, via, goal, 3, 40);
    let graph = b.build().unwrap();
    let points = [
        point(10_000, 5000),
        point(0, 0),
        point(0, 0),
        point(10_000, 0),
    ];
    for mode in [Mode::Car, Mode::Bike, Mode::Walk] {
        let policy = graph.default_policy(mode);
        let direct = policy
            .route(points[0], points[1], 1., false, false)
            .unwrap();
        assert_eq!(direct.trace[0].arc, short);
        for accelerated in [false, true] {
            let legs = graph
                .default_policy(mode)
                .with_acceleration(accelerated)
                .route_through(&points, 1., false, false, &Cancel::default())
                .unwrap();
            assert_eq!(legs[0].trace[0].arc, long);
            assert!(legs[1].trace.is_empty());
            assert_eq!(legs[2].trace[0].arc, east);
        }
    }
}

#[test]
fn an_unavoidable_sharp_turn_at_a_via_keeps_the_origin_heading() {
    let mut b = GraphBuilder::default();
    let start = vertex(&mut b, 1, 0, 0);
    let via = vertex(&mut b, 2, -10_000, 0);
    let goal = vertex(&mut b, 3, -5000, -5000);
    let west = link(&mut b, start, via, 1, 40);
    let bends = [point(10_000, 0), point(10_000, -10_000)];
    let span = Span {
        way: 2,
        first: 0,
        last: 3,
    };
    let east = b
        .segment(start, via, span, &bends, [[40; 3], [0; 3]])
        .unwrap()
        .arc(false);
    // Both approaches need a turn of more than 90° to take the only exit.
    let exit = link(&mut b, via, goal, 3, 40);
    let graph = b.build().unwrap();
    let car = graph.default_policy(Mode::Car);
    let points = [point(0, 0), point(-10_000, 0), point(-5000, -5000)];
    for (heading, first) in [(None, west), (Heading::from_degrees(90.), east)] {
        let legs = car
            .route_through_with_heading(&points, 1., false, false, heading, &Cancel::default())
            .unwrap();
        assert_eq!(legs[0].trace[0].arc, first);
        assert_eq!(legs[1].trace[0].arc, exit);
    }
}

#[test]
fn a_forced_turn_at_a_dead_end_keeps_other_vias_directional() {
    let mut b = GraphBuilder::default();
    let west = vertex(&mut b, 1, -10_000, 0);
    let east = vertex(&mut b, 2, 10_000, 0);
    let road = street(&mut b, west, east, 1);
    let graph = b.build().unwrap();
    let middle = point(0, 0);
    let end = point(-10_000, 0);
    let legs = graph
        .default_policy(Mode::Car)
        .route_through(
            &[middle, end, middle, end],
            1.,
            false,
            false,
            &Cancel::default(),
        )
        .unwrap();
    // Turning at the west end is unavoidable. At the middle we should
    // continue to the east end before returning west.
    assert_eq!(legs[1].trace[0].arc, road);
    assert_eq!(legs[2].trace[0].arc, road);
    assert_eq!(legs[2].trace[1].arc, road.segment().arc(true));
}
