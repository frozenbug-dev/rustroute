use super::*;

fn vertex(b: &mut GraphBuilder, id: i64, x: i32, y: i32) -> VertexId {
    b.vertex(
        id,
        Coord {
            lat_e7: y,
            lon_e7: x,
        },
        ALL,
    )
    .unwrap()
}

fn link(b: &mut GraphBuilder, from: VertexId, to: VertexId, way: i64, car: u8) -> ArcId {
    let span = Span {
        way,
        first: 0,
        last: 1,
    };
    b.segment(from, to, span, &[], [[car, 40, 40], [0; 3]])
        .unwrap()
        .arc(false)
}

fn diamond(closed: bool) -> Graph {
    let mut b = GraphBuilder::default();
    let s = vertex(&mut b, 1, 0, 0);
    let a = vertex(&mut b, 2, 1, 0);
    let j = vertex(&mut b, 3, 2, 0);
    let other = vertex(&mut b, 4, 1, 2);
    let t = vertex(&mut b, 5, 3, 0);
    vertex(&mut b, 6, 9, 0);
    link(&mut b, s, a, 10, 40);
    let aj = link(&mut b, a, j, 11, 40);
    link(&mut b, s, other, 12, 40);
    link(&mut b, other, j, 13, if closed { 0 } else { 40 });
    let jt = link(&mut b, j, t, 14, 40);
    let mut graph = b.build().unwrap();
    graph
        .set_restrictions(vec![Restriction {
            condition: None,
            relation: 1,
            only: false,
            modes: Mode::Car.bit(),
            arcs: vec![aj, jt],
        }])
        .unwrap();
    graph
}

#[test]
fn more_expensive_approach_is_the_only_legal_one() {
    let graph = diamond(false);
    for (mode, ms, ways) in [
        // 5 ms of road, a right turn and a left turn.
        (Mode::Car, 9005, vec![12, 13, 14]),
        (Mode::Bike, 3, vec![10, 11, 14]),
    ] {
        let r = graph
            .route_vertices(VertexId(0), VertexId(4), mode)
            .unwrap();
        assert_eq!(r.duration_ms, ms);
        assert_eq!(r.trace.iter().map(|t| t.span.way).collect::<Vec<_>>(), ways);
        assert!(
            graph
                .route_vertices(VertexId(0), VertexId(5), mode)
                .is_err()
        );
    }
    assert!(
        diamond(true)
            .route_vertices(VertexId(0), VertexId(4), Mode::Car)
            .is_err()
    );
}

#[test]
fn coord_round_trips() {
    let c = Coord::from_degrees(43.737_9, 7.424_6);
    assert!((c.lat() - 43.737_9).abs() < 1e-7);
    assert!((c.lon() - 7.424_6).abs() < 1e-7);
}

// Independent interpreter for tiny acyclic fixtures. It enumerates whole paths
// and checks suffixes directly, without the search labels or prefix automaton.
fn permits(rules: &[Restriction], history: &[ArcId], next: ArcId, mode: Mode) -> bool {
    let mut required = std::collections::BTreeMap::new();
    for rule in rules.iter().filter(|r| r.modes & mode.bit() != 0) {
        if rule.only {
            for i in 1..rule.arcs.len() {
                if history.ends_with(&rule.arcs[..i]) {
                    *required.entry(i).or_insert(false) |= next == rule.arcs[i];
                }
            }
        } else {
            let (last, prefix) = rule.arcs.split_last().unwrap();
            if *last == next && history.ends_with(prefix) {
                return false;
            }
        }
    }
    required.values().all(|ok| *ok)
}

fn enumerate(
    g: &Graph,
    at: VertexId,
    goal: VertexId,
    mode: Mode,
    history: &mut Vec<ArcId>,
) -> Option<u64> {
    if at == goal {
        return Some(0);
    }
    let mut best = None;
    for &arc in g.outgoing(at) {
        let s = g.segment(arc);
        let speed = s.speeds[usize::from(arc.reverse())][mode as usize];
        if speed == 0 || !permits(g.restrictions(), history, arc, mode) {
            continue;
        }
        let head = s.ends(arc.reverse()).1;
        assert!(at < head);
        history.push(arc);
        if let Some(tail) = enumerate(g, head, goal, mode, history) {
            let ms = (f64::from(s.length_mm) * 3.6 / f64::from(speed)).round() as u64;
            best = Some(best.map_or(ms + tail, |old: u64| old.min(ms + tail)));
        }
        history.pop();
    }
    best
}

#[test]
fn all_pairs_match_exhaustive_paths_with_overlapping_rules() {
    let mut b = GraphBuilder::default();
    let v: Vec<_> = (0..8)
        .map(|i| vertex(&mut b, i64::from(i), i * 1000, 0))
        .collect();
    let mut edge = |a: usize, z: usize, kmh| link(&mut b, v[a], v[z], (a * 10 + z) as i64, kmh);
    let a = edge(0, 1, 30);
    let b1 = edge(1, 2, 30);
    let c = edge(2, 3, 30);
    let d = edge(3, 4, 30);
    let e = edge(4, 5, 30);
    let branch = edge(2, 6, 30);
    edge(0, 2, 10);
    edge(0, 2, 15);
    edge(1, 7, 30);
    edge(3, 7, 30);
    edge(5, 7, 30);
    edge(6, 7, 30);
    let mut graph = b.build().unwrap();
    let car = Mode::Car.bit();
    let rules = [
        (true, car, vec![a, b1, c, d]),
        (true, car, vec![a, b1, branch]),
        (false, car, vec![b1, c, d, e]),
        (false, Mode::Bike.bit(), vec![a, b1, c]),
        (true, Mode::Bike.bit(), vec![c, d, e]),
    ];
    for mask in 0..1 << rules.len() {
        graph
            .set_restrictions(
                rules
                    .iter()
                    .enumerate()
                    .filter(|(i, _)| mask & (1 << i) != 0)
                    .map(|(i, (only, modes, arcs))| Restriction {
                        condition: None,
                        only: *only,
                        modes: *modes,
                        arcs: arcs.clone(),
                        relation: i as i64,
                    })
                    .collect(),
            )
            .unwrap();
        for mode in [Mode::Car, Mode::Bike, Mode::Walk] {
            for &from in &v {
                for &to in &v {
                    let expected = enumerate(&graph, from, to, mode, &mut vec![]);
                    let actual = graph.route_vertices(from, to, mode).ok();
                    assert_eq!(
                        actual.as_ref().map(|r| r.duration_ms),
                        expected,
                        "{mask} {mode:?} {from:?} {to:?}"
                    );
                    if let Some(r) = actual {
                        let mut history = vec![];
                        for step in r.trace {
                            assert!(permits(graph.restrictions(), &history, step.arc, mode));
                            history.push(step.arc);
                        }
                    }
                }
            }
        }
    }
}

#[test]
fn connected_snapping_is_explicit_and_respects_exact_endpoints() {
    let mut b = GraphBuilder::default();
    let a = vertex(&mut b, 1, 0, 0);
    let z = vertex(&mut b, 2, 100_000, 0);
    let c = vertex(&mut b, 3, 0, 1000);
    let d = vertex(&mut b, 4, 1000, 1000);
    link(&mut b, a, z, 10, 30);
    link(&mut b, c, d, 20, 30);
    let g = b.build().unwrap();
    let near = Coord::from_degrees(0.00009, 0.);
    let target = g.vertices()[z.0 as usize].coord;
    assert!(g.route(near, target, Mode::Walk, 20.).is_err());
    let route = g.route_connected(near, target, Mode::Walk, 20.).unwrap();
    assert_eq!(route.trace[0].span.way, 10);
    assert!(g.route_connected(near, target, Mode::Walk, 2.).is_err());
    assert!(
        g.route_connected(g.vertices()[c.0 as usize].coord, target, Mode::Walk, 20.)
            .is_err()
    );
}

#[test]
fn long_segment_snaps_across_the_antimeridian() {
    let mut b = GraphBuilder::default();
    let a = vertex(&mut b, 1, 1_799_000_000, 0);
    let z = vertex(&mut b, 2, -1_799_000_000, 0);
    link(&mut b, a, z, 10, 30);
    let g = b.build().unwrap();
    let route = g
        .route(
            Coord::from_degrees(0., 179.95),
            Coord::from_degrees(0., -179.95),
            Mode::Car,
            1.,
        )
        .unwrap();
    assert!((11_119_000..11_120_000).contains(&route.distance_mm));
}

#[test]
fn legacy_graph_preserves_static_routes_and_requires_rebuild_for_context() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("v1.rr");
    let mut g = diamond(false);
    g.data.format = Some(1);
    g.save_old(&path).unwrap();
    let g = Graph::open(&path).unwrap();
    assert_eq!(g.format_version(), 1);
    let route = g
        .route_vertices(VertexId(0), VertexId(4), Mode::Car)
        .unwrap();
    assert_eq!(route.duration_ms, 9005);
    assert_eq!(route.weight, 9005);
    let context = TripContext {
        wet: Some(false),
        ..TripContext::default()
    };
    let err = g.policy(&Profile::new(Mode::Car), &context).unwrap_err();
    assert_eq!(
        err.downcast_ref::<RouteError>(),
        Some(&RouteError::RebuildRequired)
    );
}

#[test]
fn one_hundred_metres_and_composed_bounds() {
    let graph = diamond(false);
    let profile = |rules| {
        serde_json::from_value::<Profile>(serde_json::json!({
            "schema":1,"base":"car","rules":rules
        }))
        .unwrap()
    };
    let factor = serde_json::json!({"when":{"field":"way","eq":10},"weight_factor":1.4});
    let custom = profile(vec![factor.clone()]);
    let metric = custom.program().unwrap().apply(1, 36).unwrap();
    assert_eq!(metric.cost(0, 100_000), (10_000, 14_000));
    assert_eq!(metric.cost(100_000, 0), metric.cost(0, 100_000));
    for n in [64, 65] {
        assert!(
            graph
                .policy(&profile(vec![factor.clone(); n]), &TripContext::default())
                .is_err()
        );
    }
    let one = serde_json::json!({"when":{"field":"way","eq":10},"delay_ms":1});
    let policy = graph
        .policy(&profile(vec![one.clone(); 64]), &TripContext::default())
        .unwrap();
    assert_eq!(
        policy
            .route_vertices(VertexId(0), VertexId(1), false)
            .unwrap()
            .duration_ms,
        65
    );
    assert!(
        graph
            .policy(&profile(vec![one; 65]), &TripContext::default())
            .is_err()
    );
}

#[test]
fn connected_queries_keep_custom_access_separate_from_the_default_cache() {
    let graph = diamond(false);
    let custom: Profile = serde_json::from_str(
        r#"{"schema":1,"base":"bike","rules":[
        {"when":{"field":"way","in":[11,13]},"forbid":true}
    ]}"#,
    )
    .unwrap();
    let policy = graph.policy(&custom, &TripContext::default()).unwrap();
    let origin = graph.vertices()[0].coord;
    let target = graph.vertices()[4].coord;
    for _ in 0..2 {
        let err = policy.route(origin, target, 0., true, false).unwrap_err();
        assert_eq!(err.downcast_ref::<RouteError>(), Some(&RouteError::NoPath));
        assert!(policy.private_components.as_ref().unwrap().get().is_some());
        assert_eq!(
            graph
                .route_connected(origin, target, Mode::Bike, 0.)
                .unwrap()
                .weight,
            3
        );
    }
}

#[test]
fn matrix_cells_match_pairwise_routes_and_name_failures() {
    let graph = diamond(false);
    let coords: Vec<Coord> = graph.vertices().iter().map(|v| v.coord).collect();
    // A far point cannot snap; vertex 5 is isolated so it snaps nowhere either.
    let mut stops = coords.clone();
    stops.push(Coord::from_degrees(10., 10.));
    let all: Vec<usize> = (0..stops.len()).collect();
    for mode in [Mode::Car, Mode::Bike] {
        let policy = graph.default_policy(mode);
        let m = policy.matrix(&stops, &all, &all, 0.).unwrap();
        for (i, row) in m.cells.iter().enumerate() {
            for (j, cell) in row.iter().enumerate() {
                if i >= coords.len() - 1 || j >= coords.len() - 1 {
                    assert_eq!(cell.status, CellStatus::NoSnap, "{i}->{j}");
                    continue;
                }
                match graph.route_vertices(VertexId(i as u32), VertexId(j as u32), mode) {
                    Ok(r) => {
                        assert_eq!(cell.status, CellStatus::Ok);
                        let c = cell.cost.unwrap();
                        assert_eq!(
                            (c.weight, c.ms, c.mm),
                            (r.weight, r.duration_ms, r.distance_mm)
                        );
                    }
                    Err(_) => assert_eq!(cell.status, CellStatus::Unreachable, "{i}->{j}"),
                }
            }
        }
    }
}

#[test]
fn successor_walk_agrees_with_the_router() {
    // Independent Dijkstra over the public state API, as an embedded solver would run it.
    use std::collections::{BinaryHeap, HashMap};
    let graph = diamond(false);
    for mode in [Mode::Car, Mode::Bike] {
        let policy = graph.default_policy(mode);
        let mut best: HashMap<State, u64> = HashMap::new();
        let mut heap = BinaryHeap::new();
        policy.departures(VertexId(0), |t| {
            heap.push(std::cmp::Reverse((t.weight, t.to)));
        });
        let mut answer = None;
        while let Some(std::cmp::Reverse((w, s))) = heap.pop() {
            if best.contains_key(&s) {
                continue;
            }
            best.insert(s, w);
            if policy.head(s) == VertexId(4) {
                answer = Some(w);
                break;
            }
            policy.successors(s, |t| heap.push(std::cmp::Reverse((w + t.weight, t.to))));
        }
        let r = graph
            .route_vertices(VertexId(0), VertexId(4), mode)
            .unwrap();
        assert_eq!(answer, Some(r.weight));
    }
}

#[test]
fn capacity_errors_name_the_overflowing_table() {
    let limited = |limits: Limits| GraphBuilder::default().with_limits(limits);
    let tiny = Limits {
        vertices: 2,
        ..Limits::default()
    };
    let mut b = limited(tiny);
    vertex(&mut b, 1, 0, 0);
    vertex(&mut b, 2, 1, 0);
    let e = b
        .vertex(
            3,
            Coord {
                lat_e7: 0,
                lon_e7: 2,
            },
            ALL,
        )
        .unwrap_err();
    assert_eq!(
        e.to_string(),
        "capacity exceeded: the vertex table holds at most 2 entries"
    );

    let mut b = limited(Limits {
        segments: 1,
        ..Limits::default()
    });
    let (s, t) = (vertex(&mut b, 1, 0, 0), vertex(&mut b, 2, 1, 0));
    link(&mut b, s, t, 10, 40);
    let span = Span {
        way: 11,
        first: 0,
        last: 1,
    };
    let e = b.segment(t, s, span, &[], [[40; 3], [0; 3]]).unwrap_err();
    assert!(e.to_string().contains("segment table"), "{e}");

    // Two endpoints per segment plus interior points.
    let mut b = limited(Limits {
        shape_points: 3,
        ..Limits::default()
    });
    let (s, t) = (vertex(&mut b, 1, 0, 0), vertex(&mut b, 2, 1, 0));
    link(&mut b, s, t, 10, 40);
    let span = Span {
        way: 11,
        first: 0,
        last: 1,
    };
    let e = b.segment(t, s, span, &[], [[40; 3], [0; 3]]).unwrap_err();
    assert!(e.to_string().contains("shape point table"), "{e}");

    let mut b = limited(Limits {
        arcs: 1,
        ..Limits::default()
    });
    let (s, t) = (vertex(&mut b, 1, 0, 0), vertex(&mut b, 2, 1, 0));
    // Open in both directions: two arcs.
    let span = Span {
        way: 10,
        first: 0,
        last: 1,
    };
    b.segment(s, t, span, &[], [[40; 3], [40; 3]]).unwrap();
    let e = b.build().unwrap_err();
    assert!(e.to_string().contains("arc table"), "{e}");

    let graph = diamond(false);
    let used: Vec<(&str, u64)> = graph.capacity().iter().map(|c| (c.table, c.used)).collect();
    assert_eq!(
        &used[..4],
        [
            ("vertex", 6),
            ("segment", 5),
            ("arc", 5),
            ("shape point", 10)
        ]
    );
}

#[test]
fn rounded_short_arcs_do_not_overestimate_the_remaining_weight() {
    // By bike, since a car's turn times would dwarf the rounding.
    let ride = |b: &mut GraphBuilder, from, to, way, kph| {
        let span = Span {
            way,
            first: 0,
            last: 1,
        };
        b.segment(from, to, span, &[], [[0, kph, 0], [0; 3]])
            .unwrap();
    };
    for (speed, factor, n, dx, dy, best) in
        [(105, 1., 6, 17, 4, 38), (30, 0.001, 9, 1000, 1150, 11)]
    {
        let mut b = GraphBuilder::default();
        let start = vertex(&mut b, 1, 0, 0);
        let mut prev = start;
        for i in 0..=n {
            let y = if speed == 105 {
                (dy - i).max(0)
            } else {
                (f64::from(dy * (n - i)) / f64::from(n)).round() as i32
            };
            let next = vertex(&mut b, i64::from(i + 2), i * dx, y);
            ride(&mut b, prev, next, i64::from(i + 2), speed);
            prev = next;
        }
        ride(&mut b, start, prev, 1, speed);
        let g = b.build().unwrap();
        let profile: Profile = serde_json::from_value(serde_json::json!({"schema":1,"base":"bike",
            "rules":[{"when":{"field":"highway","missing":true},"weight_factor":factor}]}))
        .unwrap();
        let stops = [start, prev].map(|v| g.vertices()[v.0 as usize].coord);
        let p = g.policy(&profile, &TripContext::default()).unwrap();
        let m = p.matrix(&stops, &[0], &[1], 0.).unwrap().cells[0][0]
            .cost
            .unwrap();
        assert_eq!(m.weight, best);
        let r = p.route_vertices(start, prev, false).unwrap();
        assert_eq!(
            (r.weight, r.duration_ms, r.distance_mm),
            (m.weight, m.ms, m.mm)
        );
    }
}

#[test]
fn distance_limit_keeps_shorter_approaches_after_the_paths_merge() {
    // All coordinates are on one line apart from the cheaper detour over vertex 3.
    // Both routes must traverse 4->5 before the remaining distance matters.
    let mut b = GraphBuilder::default();
    let v: Vec<_> = [
        (-1000, 0),
        (0, 0),
        (5000, 2100),
        (10000, 0),
        (10100, 0),
        (12000, 0),
    ]
    .into_iter()
    .enumerate()
    .map(|(i, (x, y))| vertex(&mut b, i as i64 + 1, x, y))
    .collect();
    link(&mut b, v[0], v[1], 1, 30);
    for (i, (a, z, speed)) in [(1, 2, 5), (2, 3, 5), (1, 3, 3), (3, 4, 5), (4, 5, 5)]
        .into_iter()
        .enumerate()
    {
        b.segment(
            v[a],
            v[z],
            Span {
                way: i as i64 + 2,
                first: 0,
                last: 1,
            },
            &[],
            [[0, 0, speed], [0; 3]],
        )
        .unwrap();
    }
    let g = b.build().unwrap();
    let pos = |i: usize| g.vertices()[v[i].0 as usize].coord;
    let first = g.default_policy(Mode::Car);
    let walk = g.default_policy(Mode::Walk);
    let plan = |limit| {
        trip::combined(
            &first,
            &walk,
            pos(0),
            pos(5),
            &[trip::TransferPoint {
                id: "p".into(),
                location: pos(1),
                dwell_ms: 0,
                cost_weight: 0,
                available: true,
            }],
            1.,
            limit,
        )
    };
    let unrestricted = plan(None).unwrap();
    assert!(unrestricted.legs[1].distance_mm > 140_000);
    let bounded = plan(Some(140_000)).unwrap();
    let leg = &bounded.legs[1];
    assert_eq!(
        leg.trace.iter().map(|s| s.span.way).collect::<Vec<_>>(),
        [4, 5, 6]
    );
    assert!(leg.distance_mm < 140_000);
    assert_eq!(bounded.candidates[0].second.unwrap().mm, leg.distance_mm);
    assert!(plan(Some(leg.distance_mm)).is_ok());
    assert!(plan(Some(leg.distance_mm - 1)).is_err());
}

#[test]
fn pushing_preserves_destination_access_and_imported_ramp_tags() {
    let mut b = GraphBuilder::default();
    let v: Vec<_> = (0..=4)
        .map(|i| vertex(&mut b, i64::from(i), i * 1000, 0))
        .collect();
    for (i, tags) in [
        vec![("highway", "residential")],
        vec![("highway", "footway"), ("access", "destination")],
        vec![("highway", "residential")],
        vec![("highway", "steps"), ("ramp:bicycle", "yes")],
    ]
    .into_iter()
    .enumerate()
    {
        let class = b.add_class(&access::Tags(&tags).facts()).unwrap();
        b.classified_segment(
            v[i],
            v[i + 1],
            Span {
                way: i as i64 + 1,
                first: 0,
                last: 1,
            },
            &[],
            class,
        )
        .unwrap();
    }
    let g = b.build().unwrap();
    let p = g.default_policy(Mode::Bike);
    assert!(p.route_vertices(v[0], v[3], false).is_err());
    let end = p.route_vertices(v[0], v[2], true).unwrap();
    assert!(end.trace[1].push);
    assert!(end.trace[1].explanation.as_ref().unwrap().destination_only);
    let steps = p.route_vertices(v[3], v[4], true).unwrap();
    assert_eq!(steps.trace[0].explanation.as_ref().unwrap().base_kph, 3);
}

fn street(b: &mut GraphBuilder, from: VertexId, to: VertexId, way: i64) -> ArcId {
    let span = Span {
        way,
        first: 0,
        last: 1,
    };
    b.segment(from, to, span, &[], [[40; 3], [40; 3]])
        .unwrap()
        .arc(false)
}

/// Review report: a `no_left_turn` from a dual carriageway into the median crossing.
/// Turning back 25 m up the side street, where OSM merely splits it into two ways, once
/// dodged the restriction for free. `west` adds the legal turn round at the next median
/// opening; without it the car has to turn at the side street's dead end.
fn median(west: bool) -> (Graph, VertexId, VertexId) {
    let mut b = GraphBuilder::default();
    let j = vertex(&mut b, 1, 0, 0);
    let e = vertex(&mut b, 2, 4500, 0);
    let j2 = vertex(&mut b, 3, 0, -1000);
    let e2 = vertex(&mut b, 4, 4500, -1000);
    let m = vertex(&mut b, 5, 0, 2250);
    let n = vertex(&mut b, 6, 0, 4500);
    let ej = link(&mut b, e, j, 1, 40);
    let crossing = street(&mut b, j, j2, 3);
    link(&mut b, j2, e2, 4, 40);
    street(&mut b, j, m, 5);
    street(&mut b, m, n, 6);
    if west {
        let w = vertex(&mut b, 7, -4500, 0);
        let w2 = vertex(&mut b, 8, -4500, -1000);
        link(&mut b, j, w, 2, 40);
        link(&mut b, w, w2, 8, 40);
        link(&mut b, w2, j2, 9, 40);
    }
    let mut graph = b.build().unwrap();
    graph
        .set_restrictions(vec![Restriction {
            condition: None,
            relation: 17_907_153,
            only: false,
            modes: Mode::Car.bit(),
            arcs: vec![ej, crossing],
        }])
        .unwrap();
    (graph, e, e2)
}

#[test]
fn cars_turn_back_only_at_junctions_and_dead_ends() {
    let ways = |r: &Route| r.trace.iter().map(|t| t.span.way).collect::<Vec<_>>();
    let (graph, e, e2) = median(true);
    let r = graph.route_vertices(e, e2, Mode::Car).unwrap();
    assert_eq!(ways(&r), [1, 2, 8, 9, 4]);
    assert_eq!(r.weight, r.duration_ms);
    // Walkers and cyclists may still turn round where the street is split.
    let bike = graph.route_vertices(e, e2, Mode::Bike).unwrap();
    assert_eq!(ways(&bike), [1, 3, 4]);

    let (graph, e, e2) = median(false);
    let r = graph.route_vertices(e, e2, Mode::Car).unwrap();
    assert_eq!(ways(&r), [1, 5, 6, 6, 5, 3, 4]);
    assert_eq!(r.weight - r.duration_ms, 20_000);
    let turn = graph
        .default_policy(Mode::Car)
        .route_vertices(e, e2, true)
        .unwrap();
    let rejected = &turn.trace[2].explanation.as_ref().unwrap().rejected;
    assert!(rejected.iter().any(|x| x.reason == "u_turn" && x.way == 5));
}

/// A car's arrivals at a vertex cannot share one label. The only way to `d`
/// arrives at `v` on its most expensive approach, round the one-way block, and then goes
/// back along the road the cheapest arrival came by.
#[test]
fn turning_back_round_the_block_needs_the_costlier_arrival() {
    let mut b = GraphBuilder::default();
    let s = vertex(&mut b, 1, -9000, 0);
    let u = vertex(&mut b, 2, 0, 0);
    let v = vertex(&mut b, 3, 9000, 0);
    let w = vertex(&mut b, 4, 13_500, 4500);
    let x = vertex(&mut b, 5, 13_500, -4500);
    let d = vertex(&mut b, 6, 0, -9000);
    let su = link(&mut b, s, u, 1, 40);
    street(&mut b, u, v, 2);
    link(&mut b, v, w, 3, 40);
    link(&mut b, w, x, 4, 40);
    link(&mut b, x, v, 5, 40);
    let ud = street(&mut b, u, d, 6);
    let mut graph = b.build().unwrap();
    graph
        .set_restrictions(vec![Restriction {
            condition: None,
            relation: 1,
            only: false,
            modes: Mode::Car.bit(),
            arcs: vec![su, ud],
        }])
        .unwrap();
    let policy = graph.default_policy(Mode::Car);
    let r = policy.route_vertices(s, d, false).unwrap();
    let ways: Vec<_> = r.trace.iter().map(|t| t.span.way).collect();
    assert_eq!(ways, [1, 2, 3, 4, 5, 2, 6]);
    let ends = [s, d].map(|v| graph.vertices()[v.0 as usize].coord);
    let cell = policy.matrix(&ends, &[0], &[1], 0.).unwrap().cells[0][0]
        .cost
        .unwrap();
    assert_eq!(
        (r.weight, r.duration_ms, r.distance_mm),
        (cell.weight, cell.ms, cell.mm)
    );
}

/// A track saves time here, but a car takes the paved road round unless nothing else connects.
#[test]
fn cars_keep_off_tracks_where_a_paved_road_serves() {
    let graph = |detour: bool| {
        let mut b = GraphBuilder::default();
        let s = vertex(&mut b, 1, 0, 0);
        let e = vertex(&mut b, 2, 20_000, 0);
        let m = vertex(&mut b, 3, 10_000, 40_000);
        let mut road = |from, to, way: i64, tags: &[(&str, &str)]| {
            let class = b.add_class(&access::Tags(tags).facts()).unwrap();
            let span = Span {
                way,
                first: 0,
                last: 1,
            };
            b.classified_segment(from, to, span, &[], class).unwrap();
        };
        road(s, e, 1, &[("highway", "track")]);
        if detour {
            let paved = [("highway", "residential"), ("surface", "asphalt")];
            road(s, m, 2, &paved);
            road(m, e, 3, &paved);
        }
        (b.build().unwrap(), s, e)
    };
    let ways = |g: &Graph, mode, s, e| -> Vec<i64> {
        let r = g.default_policy(mode).route_vertices(s, e, false).unwrap();
        r.trace.iter().map(|t| t.span.way).collect()
    };
    let (g, s, e) = graph(true);
    let car = g
        .default_policy(Mode::Car)
        .route_vertices(s, e, false)
        .unwrap();
    assert_eq!(ways(&g, Mode::Car, s, e), [2, 3]);
    assert!(car.duration_ms > 70_000, "the track would have been faster");
    assert_eq!(ways(&g, Mode::Bike, s, e), [1]);
    let (g, s, e) = graph(false);
    assert_eq!(ways(&g, Mode::Car, s, e), [1]);
}

/// A main road with a light against a side road beside it at the same speed. The light alone
/// must not send a car round, but a side road that saves enough time still wins.
#[test]
fn cars_keep_to_the_main_road() {
    let light = access::LIGHT[0] | access::LIGHT[1];
    let ways = |main_y: i32, side: &str| -> Vec<i64> {
        let mut b = GraphBuilder::default();
        let at = |x, y| Coord {
            lat_e7: y,
            lon_e7: x,
        };
        let s = b.vertex(1, at(0, 0), ALL).unwrap();
        let main = b.vertex(2, at(50_000, main_y), ALL | light).unwrap();
        let quiet = b.vertex(3, at(50_000, -5000), ALL).unwrap();
        let e = b.vertex(4, at(100_000, 0), ALL).unwrap();
        for (way, from, to, highway) in [
            (1, s, main, "primary"),
            (2, main, e, "primary"),
            (3, s, quiet, side),
            (4, quiet, e, side),
        ] {
            let facts =
                [("highway", highway), ("maxspeed", "50")].map(|(k, v)| (k.into(), v.into()));
            let class = b.add_class(&facts.into()).unwrap();
            let span = Span {
                way,
                first: 0,
                last: 1,
            };
            b.classified_segment(from, to, span, &[], class).unwrap();
        }
        let g = b.build().unwrap();
        let car = g.route_vertices(s, e, Mode::Car).unwrap();
        car.trace.iter().map(|t| t.span.way).collect()
    };
    assert_eq!(ways(5000, "tertiary"), [1, 2]);
    assert_eq!(ways(5000, "secondary"), [3, 4], "the light still counts");
    assert_eq!(ways(60_000, "tertiary"), [3, 4], "a long way round");
}

/// Two 111 m roads end to end, with `controls` on the vertex between them and the second
/// road leaving towards (`x`, `y`). Returns the car's time lost there, in ms.
fn lost(controls: u8, x: i32, y: i32, back: bool) -> u64 {
    let mut b = GraphBuilder::default();
    let a = vertex(&mut b, 1, 0, 0);
    let at = |x, y| Coord {
        lat_e7: y,
        lon_e7: x,
    };
    let m = b.vertex(2, at(10_000, 0), ALL | controls).unwrap();
    let z = vertex(&mut b, 3, 10_000 + x, y);
    street(&mut b, a, m, 1);
    street(&mut b, m, z, 2);
    let g = b.build().unwrap();
    let (from, to) = if back { (z, a) } else { (a, z) };
    let car = g.route_vertices(from, to, Mode::Car).unwrap();
    // The same roads by bike take as long, without the waits.
    let bike = g.route_vertices(from, to, Mode::Bike).unwrap();
    assert_eq!(car.weight, car.duration_ms);
    car.duration_ms - bike.duration_ms
}

#[test]
fn turns_lights_and_stop_signs_take_time() {
    use access::{LIGHT, STOP};
    assert_eq!(lost(0, 10_000, 0, false), 0);
    assert_eq!(lost(0, 10_000, 7000, false), 0, "a 35 degree bend");
    assert_eq!(lost(0, 0, -10_000, false), 3000, "right");
    assert_eq!(lost(0, 0, 10_000, false), 6000, "left");
    assert_eq!(lost(0, 0, 10_000, true), 3000, "the same left, back");
    let both = LIGHT[0] | LIGHT[1];
    assert_eq!(lost(both, 10_000, 0, false), 8000);
    assert_eq!(lost(both, 0, 10_000, false), 14_000, "left at a light");
    // Facing one way only.
    assert_eq!(lost(STOP[0], 10_000, 0, false), 8000);
    assert_eq!(lost(STOP[0], 10_000, 0, true), 0);
    assert_eq!(lost(STOP[1], 10_000, 0, true), 8000);
}

/// Both carriageways of a boulevard have a light, 67 m apart with a side road joining between
/// them. Crossing them is one wait; the light 78 m further on is another.
#[test]
fn lights_of_one_junction_count_once_and_survive_saving() {
    let light = access::LIGHT[0] | access::LIGHT[1];
    let mut b = GraphBuilder::default();
    let mut v = |id, x, pass| {
        let coord = Coord {
            lat_e7: 0,
            lon_e7: x,
        };
        b.vertex(id, coord, pass).unwrap()
    };
    let near = v(2, 10_000, ALL | light);
    let joins = v(6, 13_000, ALL);
    let far = v(3, 16_000, ALL | light);
    let next = v(4, 23_000, ALL | light);
    let (a, z) = (v(1, 0, ALL), v(5, 40_000, ALL));
    for (way, pair) in [a, near, joins, far, next, z].windows(2).enumerate() {
        street(&mut b, pair[0], pair[1], way as i64 + 1);
    }
    let lost = |g: &Graph| {
        let ms = |mode| g.route_vertices(a, z, mode).unwrap().duration_ms;
        ms(Mode::Car) - ms(Mode::Bike)
    };
    let mut g = b.build().unwrap();
    assert_eq!(lost(&g), 16_000);
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("lights.rr");
    g.save(&path).unwrap();
    let saved = Graph::open(&path).unwrap();
    assert_eq!((saved.format_version(), lost(&saved)), (4, 16_000));
    // Graphs built before v4 still open. RR v2 is v3 without lights.
    for version in [3, 2] {
        g.data.format = Some(version);
        g.save_old(&path).unwrap();
        let old = Graph::open(&path).unwrap();
        assert_eq!((old.format_version(), lost(&old)), (version, 16_000));
    }
    assert_eq!(size_of::<Segment>(), 48);
}

fn check_reconstructed_tables(graph: &Graph) {
    let (offsets, arcs) = graph.data.adjacency().unwrap();
    assert_eq!(graph.arc_count(), arcs.len());
    for i in 0..graph.vertices().len() {
        assert_eq!(
            graph.outgoing(VertexId(i as u32)),
            &arcs[offsets[i] as usize..offsets[i + 1] as usize]
        );
    }
    for mode in access::MODES {
        assert_eq!(
            &graph.connected(mode)[..],
            &*graph.default_policy(mode).components()
        );
    }
    for (i, v) in graph.active_vertices() {
        assert_eq!(graph.junction(v.node), Some(VertexId(i as u32)));
    }
    for (i, s) in graph.active_segments() {
        assert!(graph.way_rows(s.span.way).any(|j| i == j));
    }
}

#[test]
fn mapped_edits_match_full_tables_over_deletion_recreation_and_mode_split() {
    use std::collections::HashSet;
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("chain.rr");
    let reopen = |g: &Graph| {
        g.save(&file).unwrap();
        let next = Graph::verify(&file).unwrap();
        check_reconstructed_tables(&next);
        next
    };
    let original = reopen(&diamond(false));
    let cut = HashSet::from([10, 11]);
    let deleted = GraphBuilder::default()
        .splice(&original, &cut, &HashSet::from([2]))
        .unwrap();
    assert!(deleted.components.iter().all(|c| c.get().is_some()));
    assert_eq!(&*deleted.arcs, &*original.arcs);
    assert_ne!(deleted.edits.encode(), Vec::<u32>::new());
    let deleted = reopen(&deleted);
    assert_eq!(deleted.junction(2), None);
    assert_eq!(deleted.way_rows(10).count(), 0);
    assert_eq!(deleted.outgoing(VertexId(1)), []);

    let mut patch = GraphBuilder::default();
    let start = vertex(&mut patch, 1, 0, 0);
    let new = vertex(&mut patch, 2, 1, 0);
    let end = vertex(&mut patch, 3, 2, 0);
    link(&mut patch, start, new, 10, 40);
    link(&mut patch, new, end, 11, 40);
    let restored = patch.splice(&deleted, &cut, &HashSet::from([2])).unwrap();
    assert!(restored.components.iter().all(|c| c.get().is_some()));
    let mut graph = reopen(&restored);
    assert_eq!(graph.junction(2), Some(VertexId(6)));
    assert_eq!(graph.way_rows(10).collect::<Vec<_>>(), [5]);
    assert_eq!(graph.outgoing(VertexId(1)), []);

    // Closing and reopening the bridge only for cars splits and rejoins
    // their component, while the other modes keep their previous labels.
    for car in [0, 40] {
        let mut patch = GraphBuilder::default();
        let a = vertex(&mut patch, 3, 2, 0);
        let b = vertex(&mut patch, 5, 3, 0);
        link(&mut patch, a, b, 14, car);
        let changed = patch
            .splice(&graph, &HashSet::from([14]), &HashSet::new())
            .unwrap();
        // The isolated end of the bridge is the sole label to patch in each direction.
        let labels = changed.components[Mode::Car as usize].get().unwrap();
        assert_eq!(&**labels, &*changed.default_policy(Mode::Car).components());
        assert!(changed.components[Mode::Bike as usize].get().is_some());
        graph = reopen(&changed);
    }
}

fn chain(n: i32) -> Graph {
    let mut b = GraphBuilder::default();
    let mut a = vertex(&mut b, 1, 0, 0);
    for i in 1..n {
        let z = vertex(&mut b, i64::from(i) + 1, i * 1000, 0);
        link(&mut b, a, z, i64::from(i), 40);
        a = z;
    }
    b.build().unwrap()
}

#[test]
fn revision_reuses_displaced_tables_without_changing_their_bytes() {
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path().join("base.rr");
    let next = dir.path().join("next.rr");
    let plain = dir.path().join("plain.rr");
    let small = chain(1503);
    let large = chain(1842);
    small.save(&base).unwrap();
    large.save(&plain).unwrap();
    large.save_checked_revision(&next, &base, u64::MAX).unwrap();
    assert_eq!(
        std::fs::read(&next).unwrap(),
        std::fs::read(&plain).unwrap()
    );
    Graph::verify(&next).unwrap();
    small
        .save_checked_revision(&plain, &next, u64::MAX)
        .unwrap();
    assert_eq!(
        std::fs::read(&plain).unwrap(),
        std::fs::read(&base).unwrap()
    );
}

#[test]
fn sparse_revision_checksums_cover_edits_suffixes_and_other_bases() {
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path().join("base.rr");
    let other = dir.path().join("other.rr");
    let next = dir.path().join("next.rr");
    let plain = dir.path().join("plain.rr");
    let mut initial = chain(1503);
    let point = initial.data.points[0];
    initial.data.points.extend(&vec![point; 160_000]).unwrap();
    initial.save(&base).unwrap();
    let mut graph = Graph::verify(&base).unwrap();
    let mut cache = Vec::new();
    graph.write_update_summary(&mut cache).unwrap();
    graph.read_update_summary(cache.as_slice()).unwrap();
    // Adjacent pages, a row crossing a page, and the last partial page.
    for i in [85, 0, 127, 256, 85, 1501] {
        graph.data.segments.edit_range(i..i + 1).unwrap()[0].length_mm += 10;
    }
    let mut points = Table::new_in(Some(dir.path())).unwrap();
    points.copy_prefix(&graph.data.points).unwrap();
    // A shifted packed suffix can be cloned from scratch directly.
    let replacement = points[1];
    points.edit_range(4096..159_000).unwrap().fill(replacement);
    points.extend(&[points[0]; 1100]).unwrap();
    graph.data.points = points;
    graph.save(&plain).unwrap();
    let mut different = Graph::verify(&base).unwrap();
    different.data.vertices.edit().unwrap()[511].node += 10;
    different.save(&other).unwrap();
    for previous in [&base, &other] {
        graph
            .save_checked_revision(&next, previous, u64::MAX)
            .unwrap();
        Graph::verify(&next).unwrap();
        assert_eq!(
            std::fs::read(&next).unwrap(),
            std::fs::read(&plain).unwrap()
        );
    }
    graph.data.segments.edit_range(1..2).unwrap()[0].to = VertexId(u32::MAX);
    assert!(graph.save_checked_revision(&next, &base, u64::MAX).is_err());
    assert_eq!(
        std::fs::read(&next).unwrap(),
        std::fs::read(&plain).unwrap()
    );
}

#[test]
fn inherited_cell_counts_do_not_hide_an_invalid_changed_vertex() {
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path().join("base.rr");
    let next = dir.path().join("invalid.rr");
    chain(600).optimize().unwrap().save(&base).unwrap();
    let mut graph = Graph::verify(&base).unwrap();
    let mut summary = Vec::new();
    graph.write_update_summary(&mut summary).unwrap();
    graph.read_update_summary(summary.as_slice()).unwrap();
    let count = graph.data.summaries.as_ref().unwrap().counts.len();
    assert!(count > 0 && count < graph.vertices().len());
    graph.data.vertices.edit_range(0..1).unwrap()[0].cell = count as u32;
    assert!(graph.save_checked_revision(&next, &base, u64::MAX).is_err());
    assert!(!next.exists());
}
