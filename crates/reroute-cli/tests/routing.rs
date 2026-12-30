//! Exercise an unsorted PBF without network access or external data.
use std::fs;
use std::path::Path;
use std::process::Command;

use reroute_route_core::{Coord, Graph, Mode, Route};
use reroute_route_osm::{BuildOptions, build};
use serde_json::Value;

const INPUT: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/tests/fixtures/streets.osm.pbf"
);

fn import(temp: &Path, budget: usize) -> Graph {
    build(
        Path::new(INPUT),
        &BuildOptions {
            temp_dir: temp,
            sort_bytes: budget,
            strict: false,
        },
    )
    .unwrap()
}
fn point(x: f64) -> Coord {
    Coord::from_degrees(0., x * 0.001)
}
fn ways(route: &Route) -> Vec<i64> {
    route.trace.iter().map(|t| t.span.way).collect()
}

#[test]
fn disk_join_and_reopen() {
    let dir = tempfile::tempdir().unwrap();
    let a = dir.path().join("a.rr");
    let b = dir.path().join("b.rr");
    // 128 bytes forces multiple merge passes on even the tiny fixture.
    import(dir.path(), 128).save(&a).unwrap();
    import(dir.path(), 1 << 20).save(&b).unwrap();
    assert_eq!(fs::read(&a).unwrap(), fs::read(&b).unwrap());
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 2);
    let g = Graph::open(&a).unwrap();
    assert_eq!(g.diagnostics().missing_refs, 1);
    assert_eq!(g.diagnostics().conditional_objects, 5);
    assert_eq!(g.diagnostics().unresolved_restrictions, 0);
    assert_eq!(g.diagnostics().unsupported_restrictions, 0);
    let route = |a, b, mode| g.route(point(a), point(b), mode, 1.);
    let car = route(0., 3., Mode::Car).unwrap();
    assert_eq!(ways(&car), [12, 13, 14]);
    assert_eq!(ways(&route(0., 3., Mode::Bike).unwrap()), [10, 11, 14]);
    assert_eq!(ways(&route(3., 0., Mode::Walk).unwrap()), [14, 11, 10]);
    assert!(route(3., 0., Mode::Car).is_err());
    assert!(route(0., 9., Mode::Car).is_err());
    assert!(route(1.5, 2.5, Mode::Car).is_err());
    assert_eq!(ways(&route(1.5, 2.5, Mode::Bike).unwrap()), [11, 14]);
    assert_eq!(
        car.geometry,
        [[0., 0.], [0.001, 0.002], [0.002, 0.], [0.003, 0.]]
    );
    assert_eq!(
        car.distance_mm,
        car.trace
            .iter()
            .map(|t| u64::from(t.start_mm.abs_diff(t.end_mm)))
            .sum::<u64>()
    );
    assert_eq!(
        car.duration_ms,
        car.trace.iter().map(|t| t.duration_ms).sum::<u64>()
    );
}

#[test]
fn via_way_keeps_history_across_internal_splits() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("fixture.rr");
    import(dir.path(), 512).save(&path).unwrap();
    let g = Graph::open(&path).unwrap();
    assert!(g.route(point(20.5), point(23.5), Mode::Car, 1.).is_err());
    // Riding only: the built-in bike could walk back along the via way and ride it again.
    let ride: reroute_route_core::Profile =
        serde_json::from_str(r#"{"schema": 1, "base": "bike"}"#).unwrap();
    let ride = g
        .policy(&ride, &reroute_route_core::TripContext::default())
        .unwrap();
    assert!(
        ride.route(point(20.), point(24.), 1., false, false)
            .is_err()
    );
    let other = g
        .route(Coord::from_degrees(0.001, 0.022), point(24.), Mode::Car, 1.)
        .unwrap();
    assert_eq!(ways(&other), [23, 21, 22]);
    let walk = g.route(point(24.), point(20.), Mode::Walk, 1.).unwrap();
    assert_eq!(ways(&walk), [22, 21, 21, 20]);
    assert!(walk.geometry.contains(&[0.021, -0.001]));
    assert!(g.route(point(24.), point(25.), Mode::Walk, 1.).is_err());
}

#[test]
fn missing_node_barrier_reverse_and_ring() {
    let dir = tempfile::tempdir().unwrap();
    let g = import(dir.path(), 4096);
    let route = |a, b, mode| g.route(point(a), point(b), mode, 1.);
    assert!(route(40., 43., Mode::Walk).is_err());
    assert!(route(40., 41., Mode::Walk).is_ok());
    assert!(route(42., 43., Mode::Walk).is_ok());
    assert!(route(32., 30., Mode::Car).is_err());
    assert!(route(32., 31.5, Mode::Car).unwrap().trace[0].reverse);
    assert!(route(31.5, 32., Mode::Car).is_err());
    assert!(route(30., 32., Mode::Bike).is_ok());
    assert!(route(32., 30., Mode::Walk).is_ok());
    let around = route(50.25, 50.75, Mode::Car).unwrap();
    assert_eq!(ways(&around), [50, 50, 50]);
    assert!(around.trace.iter().all(|t| t.reverse));
    assert!(around.geometry.contains(&[0.051, 0.001]));
    let direct = route(50.75, 50.25, Mode::Car).unwrap();
    assert!(direct.distance_mm < around.distance_mm);
    assert_eq!(direct.trace.len(), 1);
    assert_eq!(route(50.25, 50.25, Mode::Car).unwrap().duration_ms, 0);
}

fn cli() -> Command {
    Command::new(env!("CARGO_BIN_EXE_reroute"))
}

#[test]
fn cli_contract_and_strict_failure_is_atomic() {
    let dir = tempfile::tempdir().unwrap();
    let graph = dir.path().join("graph.rr");
    let args = [INPUT, "--output", graph.to_str().unwrap()];
    assert!(
        cli()
            .arg("build")
            .args(args)
            .output()
            .unwrap()
            .status
            .success()
    );
    let previous = fs::read(&graph).unwrap();
    let strict = cli()
        .arg("build")
        .args(args)
        .arg("--strict")
        .output()
        .unwrap();
    assert!(!strict.status.success());
    assert_eq!(fs::read(&graph).unwrap(), previous);
    let info = cli()
        .arg("inspect")
        .arg(&graph)
        .args(["--way", "21"])
        .output()
        .unwrap();
    let info: Value = serde_json::from_slice(&info.stdout).unwrap();
    assert_eq!(info["way"][0]["span"]["last"], 2);
    assert_eq!(info["way"][0]["geometry"]["coordinates"][1][1], -0.001);
    let request = dir.path().join("request.json");
    fs::write(
        &request,
        r#"{"schema":1,"locations":[[0,0],[0.003,0]],"mode":"bike"}"#,
    )
    .unwrap();
    let result = cli()
        .arg("route")
        .arg(&graph)
        .arg("--request")
        .arg(&request)
        .output()
        .unwrap();
    assert!(result.status.success(), "{:?}", result.stderr);
    let r: Value = serde_json::from_slice(&result.stdout).unwrap();
    assert_eq!(r["mode"], "bike");
    assert_eq!(r["geometry"]["type"], "LineString");
    assert_eq!(r["trace"][0]["span"]["way"], 10);
    for args in [
        ["--from", "181,0", "--to", "0,0"],
        ["--from", "0,0", "--to", "1,1"],
    ] {
        assert!(
            !cli()
                .arg("route")
                .arg(&graph)
                .args(args)
                .output()
                .unwrap()
                .status
                .success()
        );
    }
    let missing = cli().args(["inspect", "absent.osm.pbf"]).output().unwrap();
    assert!(!missing.status.success());
    assert!(String::from_utf8_lossy(&missing.stderr).contains("absent.osm.pbf"));
}

#[test]
fn via_points_split_a_route_into_legs() {
    let dir = tempfile::tempdir().unwrap();
    let graph = dir.path().join("graph.rr");
    let built = cli()
        .arg("build")
        .args([INPUT, "--output", graph.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(built.status.success(), "{:?}", built.stderr);
    // A via point on the direct path changes nothing but splits it into two legs.
    let via = |args: &[&str]| -> Value {
        let out = cli()
            .arg("route")
            .arg(&graph)
            .args(["--mode", "bike", "--steps", "--lanes"])
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "{:?}", out.stderr);
        serde_json::from_slice(&out.stdout).unwrap()
    };
    let direct = via(&["--from", "0,0", "--to", "0.003,0"]);
    let split = via(&["--from", "0,0", "--via", "0.002,0", "--to", "0.003,0"]);
    assert_eq!(split["distance_mm"], direct["distance_mm"]);
    assert_eq!(split["snaps"].as_array().unwrap().len(), 3);
    let legs = split["legs"].as_array().unwrap();
    assert_eq!(legs.len(), 2);
    let leg_mm: u64 = legs
        .iter()
        .map(|l| l["distance_mm"].as_u64().unwrap())
        .sum();
    assert_eq!(leg_mm, split["distance_mm"].as_u64().unwrap());
    // Step geometry indices count in the joined geometry, so the second leg starts where the
    // first one arrives.
    let points = split["geometry"]["coordinates"].as_array().unwrap();
    let arrive = &legs[0]["steps"].as_array().unwrap().last().unwrap()["geometry_range"];
    let depart = &legs[1]["steps"][0]["geometry_range"];
    assert_eq!(arrive[1], depart[0]);
    assert_eq!(
        points[depart[0].as_u64().unwrap() as usize],
        split["snaps"][1]["location"]
    );
    // Out and back: the via point is visited and the route returns.
    let back = via(&["--from", "0,0", "--via", "0.003,0", "--to", "0,0"]);
    assert_eq!(
        back["distance_mm"].as_u64().unwrap(),
        2 * direct["distance_mm"].as_u64().unwrap()
    );
}

#[test]
fn speed_limits_cover_a_car_route_across_via_points() {
    let dir = tempfile::tempdir().unwrap();
    let graph = dir.path().join("graph.rr");
    import(dir.path(), 4096).save(&graph).unwrap();
    let route = |mode: &str| -> Value {
        // The road's only limit is `maxspeed:conditional=10 @ (wet)`.
        let request = dir.path().join("request.json");
        let body = serde_json::json!({"schema": 1, "mode": mode, "context": {"wet": true},
            "locations": [[0.111, 0.0], [0.1115, 0.0], [0.112, 0.0]]});
        fs::write(&request, body.to_string()).unwrap();
        let out = cli()
            .arg("route")
            .arg(&graph)
            .arg("--request")
            .arg(&request)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stdout)
        );
        serde_json::from_slice(&out.stdout).unwrap()
    };
    let car = route("car");
    let last = car["geometry"]["coordinates"].as_array().unwrap().len() - 1;
    assert_eq!(last, 2);
    // One stretch, although the via point splits the road into two legs.
    assert_eq!(
        car["speed_limits"],
        serde_json::json!([{"geometry_range": [0, last], "kph": 10}])
    );
    assert!(route("bike").get("speed_limits").is_none());
}

#[test]
fn checked_reader_rejects_bad_graphs() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("graph.rr");
    import(dir.path(), 4096).save(&file).unwrap();
    let data = fs::read(&file).unwrap();
    for size in [0, 3, 12, 87, data.len() - 1] {
        fs::write(&file, &data[..size]).unwrap();
        assert!(Graph::open(&file).is_err());
    }
    // Opening checks the page that lists the sections and what it decodes. The tables are only
    // read when a query needs them, so finding damage there takes a full check.
    for i in [0, 8, 35, 76, 4100, data.len() - 1] {
        let mut bad = data.clone();
        bad[i] ^= 0xff;
        fs::write(&file, bad).unwrap();
        assert!(Graph::verify(&file).is_err());
        assert!(Graph::open(&file).is_err() || i == data.len() - 1);
    }
}

#[test]
fn only_rules_constrain_early_exits_and_u_turns_preserve_continuation() {
    let dir = tempfile::tempdir().unwrap();
    let g = import(dir.path(), 4096);
    let branch = Coord::from_degrees(0.001, 0.062);
    assert!(g.route(point(60.), branch, Mode::Car, 1.).is_err());
    assert!(g.route(point(60.), branch, Mode::Bike, 1.).is_ok());
    assert!(g.route(point(61.), branch, Mode::Car, 1.).is_ok());
    assert!(g.route(point(60.), point(64.), Mode::Car, 1.).is_ok());
    assert!(g.route(point(70.), point(72.), Mode::Car, 1.).is_ok());
    let turns: Vec<_> = g
        .restrictions()
        .iter()
        .filter(|r| r.relation == 104)
        .collect();
    assert_eq!(turns.len(), 2);
    for turn in turns {
        assert_eq!(turn.arcs[0].segment(), turn.arcs[1].segment());
        assert_ne!(turn.arcs[0].reverse(), turn.arcs[1].reverse());
    }
    assert!(g.route(point(80.), point(82.), Mode::Walk, 1.).is_err());
}

#[test]
fn through_points_keep_the_approach_barriers_and_one_shared_snap() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("graph.rr");
    import(dir.path(), 4096).save(&path).unwrap();
    let via = |from: &str, mid: &str, to: &str| {
        let out = cli()
            .arg("route")
            .arg(&path)
            .args([
                "--mode",
                "car",
                "--connected",
                "--radius-m",
                "1",
                "--from",
                from,
                "--via",
                mid,
                "--to",
                to,
                "--explain",
                "--steps",
            ])
            .output()
            .unwrap();
        serde_json::from_slice::<Value>(&out.stdout).unwrap()
    };
    // The cheapest approach to node 4 cannot turn onto 14. Keep the more expensive one.
    let r = via("0,0", "0.002,0", "0.003,0");
    let trace = r["trace"].as_array().unwrap();
    assert_eq!(
        trace
            .iter()
            .map(|t| t["span"]["way"].as_i64().unwrap())
            .collect::<Vec<_>>(),
        [12, 13, 14]
    );
    assert!(trace[2]["explanation"]["turn"].is_string());
    for (a, v, b) in [
        ("0.032,0", "0.031,0", "0.030,0"),  // bollard
        ("0.080,0", "0.081,0", "0.082,0"),  // distinct vertices at the same coordinate
        ("0.090,0", "0.092,0", "0.094,0"),  // destination-only network
        ("0.020,0", "0.0225,0", "0.024,0"), // inside a restricted via way
    ] {
        assert_eq!(
            via(a, v, b)["error"]["code"],
            "no_path",
            "{a} via {v} to {b}"
        );
    }
}

fn network(g: &Graph) -> Vec<String> {
    let mut roads = Vec::new();
    for (i, s) in g.active_segments() {
        let id = reroute_route_core::SegmentId(i as u32);
        let ends = [s.from, s.to].map(|v| {
            let v = g.vertices()[v.0 as usize];
            (v.node, v.pass)
        });
        roads.push(format!(
            "{:?} {ends:?} {:?} {:?} {:?}",
            s.span,
            s.speeds,
            g.shape(id),
            g.facts(id).unwrap().to_owned()
        ));
    }
    for r in g.restrictions() {
        let spans = r
            .arcs
            .iter()
            .map(|a| (g.segments()[a.segment().0 as usize].span, a.reverse()))
            .collect::<Vec<_>>();
        roads.push(format!("{} {} {} {spans:?}", r.relation, r.only, r.modes));
    }
    roads.sort();
    roads
}

#[test]
fn patch_matches_independent_full_snapshot() {
    use reroute_route_osm::{Changes, update};
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    let path = dir.join("edit.osc");
    fs::write(
        &path,
        r#"<osmChange version="0.6">
      <delete><way id="15"/><relation id="101"/></delete>
      <modify><node id="3" lat="0.003" lon="0.001"/></modify>
      <create>
        <node id="300" lat="-0.002" lon="0.021"/>
        <way id="300"><nd ref="27"/><nd ref="300"/><tag k="highway" v="residential"/>
          <tag k="oneway" v="no"/><tag k="name" v="A &amp; B"/></way>
        <relation id="300"><member type="way" ref="20" role="from"/>
         <member type="node" ref="21" role="via"/><member type="way" ref="21" role="to"/>
         <tag k="type" v="restriction"/><tag k="restriction" v="no_right_turn"/></relation>
      </create></osmChange>"#,
    )
    .unwrap();
    let options = BuildOptions {
        sort_bytes: 128,
        temp_dir: dir,
        strict: false,
    };
    let reference = build(
        &Path::new(INPUT).with_file_name("updated.osm.pbf"),
        &options,
    )
    .unwrap();
    for group in [1, 16] {
        let index = dir.join(format!("{group}.idx"));
        reroute_osm::Index::build(
            Path::new(INPUT),
            &index,
            1024,
            group,
            reroute_osm::RULES,
            reroute_osm::rules,
        )
        .unwrap();
        let objects = index.with_extension("objects");
        reroute_osm::Index::pack_objects(Path::new(INPUT), &index, &objects).unwrap();
        for base in [Path::new(INPUT), objects.as_path()] {
            let original = import(dir, 128);
            let mut changes = Changes::default();
            let patched = reroute_route_osm::update_with_index(
                base,
                Some(&index),
                &original.source_sha256(),
                original,
                &mut changes,
                Changes::read(&path).unwrap(),
                &options,
            )
            .unwrap();
            assert_eq!(network(&patched), network(&reference));
            assert_eq!(patched.diagnostics(), reference.diagnostics());
        }
    }
    let original = import(dir, 128);
    let base = original.source_sha256();
    let mut changes = Changes::default();
    let patched = update(
        Path::new(INPUT),
        &base,
        original,
        &mut changes,
        Changes::read(&path).unwrap(),
        &options,
    )
    .unwrap();
    assert_eq!(network(&patched), network(&reference));
    assert_eq!(patched.diagnostics(), reference.diagnostics());
    for mode in [Mode::Car, Mode::Bike, Mode::Walk] {
        let route = |g: &Graph| g.route(point(0.), point(3.), mode, 1.).unwrap();
        assert_eq!(ways(&route(&patched)), ways(&route(&reference)));
    }
    fs::write(&path,r#"<osmChange version="0.6"><delete><way id="300"/><node id="300"/><relation id="300"/></delete></osmChange>"#).unwrap();
    let merged = update(
        Path::new(INPUT),
        &base,
        patched,
        &mut changes,
        Changes::read(&path).unwrap(),
        &options,
    )
    .unwrap();
    assert_eq!(merged.way_segments(21).count(), 2);
    assert!(
        !merged
            .active_vertices()
            .any(|(_, v)| v.node == 27 || v.node == 300)
    );
}

fn shared_graph(dir: &Path) {
    use reroute_osm::{Index, RULES, Store, rules};
    let source = dir.join("shared");
    let index = dir.join("base.idx");
    Index::build(Path::new(INPUT), &index, 1024, 1, RULES, rules).unwrap();
    Store::init(
        &source,
        &Index::open(Path::new(INPUT), &index).unwrap(),
        "local".into(),
        0,
    )
    .unwrap();
    import(dir, 128).save(&dir.join("base.rr")).unwrap();
    graph_command(
        dir,
        &["publish", "base.rr", "--source", "local", "--sequence", "0"],
        true,
    );
}

fn graph_command(dir: &Path, args: &[&str], success: bool) -> Value {
    let out = cli()
        .current_dir(dir)
        .args(["graph", "--store", "graph"])
        .args(args)
        .output()
        .unwrap();
    assert_eq!(
        out.status.success(),
        success,
        "{args:?} {}",
        String::from_utf8_lossy(&out.stderr)
    );
    if success {
        serde_json::from_slice(&out.stdout).unwrap()
    } else {
        Value::Null
    }
}

fn shared_update(dir: &Path, files: &[&str], end: u64, success: bool) -> Value {
    let end = end.to_string();
    let mut args = vec!["update"];
    args.extend_from_slice(files);
    args.extend([
        "--base",
        INPUT,
        "--index",
        "base.idx",
        "--source-store",
        "shared",
        "--source",
        "local",
        "--sequence",
        &end,
    ]);
    graph_command(dir, &args, success)
}

#[test]
fn shared_source_update_and_rollback() {
    use reroute_osm::Store;
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    shared_graph(dir);
    let source = dir.join("shared");
    let graph = dir.join("graph");
    let edit = dir.join("batch.osc");
    for n in [1, 2] {
        fs::write(&edit,format!(r#"<osmChange version="0.6"><modify><node id="3" lat="0.00{}" lon="0.001"/></modify></osmChange>"#,n+2)).unwrap();
        Store::apply(&source, "local", n, &edit).unwrap();
        let apply = || shared_update(dir, &["batch.osc"], n, true);
        let next = apply();
        assert_eq!(next["active"]["sequence"], n);
        assert_eq!(next, apply());
        assert_eq!(
            graph_command(dir, &["rollback"], true)["active"]["sequence"],
            n - 1
        );
        assert_eq!(apply()["active"]["sequence"], n);
    }
    assert!(
        fs::read_dir(graph).unwrap().all(|e| !e
            .unwrap()
            .file_name()
            .to_string_lossy()
            .ends_with(".gz"))
    );
}

#[test]
fn shared_minutes_publish_one_graph_with_the_last_edit_of_each_object() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    shared_graph(dir);
    let apply = |files: &[&str], end| {
        let paths = files.iter().map(|name| dir.join(name)).collect::<Vec<_>>();
        reroute_osm::Store::apply_batch(&dir.join("shared"), "local", end, &paths, u64::MAX)
            .unwrap();
    };
    fs::write(
        dir.join("empty"),
        r#"<osmChange version="0.6"></osmChange>"#,
    )
    .unwrap();
    graph_command(
        dir,
        &[
            "update",
            "empty",
            "empty",
            "--base",
            INPUT,
            "--source",
            "local",
            "--sequence",
            "2",
        ],
        false,
    );
    let mut files = ["empty"; 15];
    apply(&files, 15);
    let empty = shared_update(dir, &files, 15, true);
    assert_eq!(empty["number"], 2);
    assert_eq!(empty["active"]["sequence"], 15);
    assert_eq!(
        network(&Graph::verify(&dir.join("graph/graph-2.rr")).unwrap()),
        network(&import(dir, 128))
    );

    fs::write(
        dir.join("first"),
        r#"<osmChange version="0.6">
        <delete><way id="15"/><relation id="101"/></delete>
        <modify><node id="3" lat="0.004" lon="0.001"/></modify>
        <create><node id="300" lat="-0.002" lon="0.021"/>
          <way id="300"><nd ref="21"/><nd ref="300"/><tag k="highway" v="residential"/></way>
        </create></osmChange>"#,
    )
    .unwrap();
    fs::write(
        dir.join("last"),
        r#"<osmChange version="0.6">
        <modify><node id="3" lat="0.003" lon="0.001"/>
          <way id="300"><nd ref="27"/><nd ref="300"/><tag k="highway" v="residential"/>
          <tag k="oneway" v="no"/><tag k="name" v="A &amp; B"/></way></modify>
        <create><relation id="300"><member type="way" ref="20" role="from"/>
         <member type="node" ref="21" role="via"/><member type="way" ref="21" role="to"/>
         <tag k="type" v="restriction"/><tag k="restriction" v="no_right_turn"/></relation>
        </create></osmChange>"#,
    )
    .unwrap();
    files[0] = "first";
    files[14] = "last";
    apply(&files, 30);
    shared_update(dir, &files[1..], 30, false);
    files.reverse();
    shared_update(dir, &files, 30, false);
    files.reverse();
    assert_eq!(graph_command(dir, &["status"], true), empty);
    let next = shared_update(dir, &files, 30, true);
    assert_eq!(next["number"], 3);
    assert_eq!(next["active"]["sequence"], 30);
    assert_eq!(next, shared_update(dir, &files, 30, true));

    let before = fs::read(dir.join("graph/graph-3.rr")).unwrap();
    let patched = Graph::verify(&dir.join("graph/graph-3.rr")).unwrap();
    let reference = build(
        &Path::new(INPUT).with_file_name("updated.osm.pbf"),
        &BuildOptions {
            temp_dir: dir,
            sort_bytes: 128,
            strict: false,
        },
    )
    .unwrap();
    assert_eq!(network(&patched), network(&reference));
    assert_eq!(patched.diagnostics(), reference.diagnostics());
    assert_eq!(
        graph_command(dir, &["rollback"], true)["active"],
        empty["active"]
    );
    shared_update(dir, &files, 30, true);
    assert_eq!(before, fs::read(dir.join("graph/graph-5.rr")).unwrap());
}
