//! Exercise an unsorted PBF without network access or external data.
use std::fs;
use std::path::Path;
use std::process::Command;

use rustroute_core::{Coord, Graph, Mode, Route};
use rustroute_osm::{BuildOptions, build};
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
    let ride: rustroute_core::Profile =
        serde_json::from_str(r#"{"schema": 1, "base": "bike"}"#).unwrap();
    let ride = g
        .policy(&ride, &rustroute_core::TripContext::default())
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
    Command::new(env!("CARGO_BIN_EXE_rustroute"))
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
fn checked_reader_rejects_bad_graphs() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("graph.rr");
    import(dir.path(), 4096).save(&file).unwrap();
    let data = fs::read(&file).unwrap();
    for size in [0, 3, 12, 87, data.len() - 1] {
        fs::write(&file, &data[..size]).unwrap();
        assert!(Graph::open(&file).is_err());
    }
    for i in [0, 8, 35, 76, data.len() - 1] {
        let mut bad = data.clone();
        bad[i] ^= 0xff;
        fs::write(&file, bad).unwrap();
        assert!(Graph::open(&file).is_err());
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
