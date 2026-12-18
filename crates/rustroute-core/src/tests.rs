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
        (Mode::Car, 5, vec![12, 13, 14]),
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
