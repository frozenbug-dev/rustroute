//! Matrices and exports agree with routing on the synthetic fixture.
use std::collections::{BinaryHeap, HashMap};
use std::fs;
use std::path::Path;
use std::process::Command;

use reroute_route_osm::{BuildOptions, build};
use serde_json::{Value, json};

const INPUT: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/tests/fixtures/streets.osm.pbf"
);

fn graph(dir: &Path) -> std::path::PathBuf {
    let path = dir.join("graph.rr");
    build(
        Path::new(INPUT),
        &BuildOptions {
            temp_dir: dir,
            sort_bytes: 1 << 20,
            strict: false,
        },
    )
    .unwrap()
    .save(&path)
    .unwrap();
    path
}

fn run(args: &[&str]) -> (bool, Value) {
    let out = Command::new(env!("CARGO_BIN_EXE_reroute"))
        .args(args)
        .output()
        .unwrap();
    (
        out.status.success(),
        serde_json::from_slice(&out.stdout).unwrap_or(Value::Null),
    )
}

fn rows(path: &Path) -> Vec<HashMap<String, String>> {
    let text = fs::read_to_string(path).unwrap();
    let mut lines = text.lines();
    let header: Vec<&str> = lines.next().unwrap().split(',').collect();
    lines
        .map(|l| {
            header
                .iter()
                .zip(l.split(','))
                .map(|(k, v)| ((*k).to_owned(), v.to_owned()))
                .collect()
        })
        .collect()
}

/// Least weight from vertex to vertex over the exported tables only.
fn shortest(dir: &Path, from: u32, to: u32) -> Option<(u64, Vec<i64>)> {
    let head: HashMap<u32, u32> = rows(&dir.join("states.csv"))
        .iter()
        .map(|r| {
            (
                r["state"].parse().unwrap(),
                r["head_vertex"].parse().unwrap(),
            )
        })
        .collect();
    let mut initial = Vec::new();
    let mut next: HashMap<u32, Vec<(u32, u64, i64)>> = HashMap::new();
    for r in rows(&dir.join("transitions.csv")) {
        let edge = (
            r["to_state"].parse().unwrap(),
            r["weight"].parse().unwrap(),
            r["way"].parse().unwrap(),
        );
        if r["from_state"].is_empty() {
            if r["from_vertex"].parse::<u32>().unwrap() == from {
                initial.push(edge);
            }
        } else {
            next.entry(r["from_state"].parse().unwrap())
                .or_default()
                .push(edge);
        }
    }
    let mut heap: BinaryHeap<_> = initial
        .into_iter()
        .map(|(s, w, way)| std::cmp::Reverse((w, s, None, way)))
        .collect();
    let mut parent: HashMap<u32, (Option<u32>, i64)> = HashMap::new();
    while let Some(std::cmp::Reverse((w, s, prev, way))) = heap.pop() {
        if parent.contains_key(&s) {
            continue;
        }
        parent.insert(s, (prev, way));
        if head[&s] == to {
            let mut ways = vec![];
            let mut at = Some(s);
            while let Some(x) = at {
                ways.push(parent[&x].1);
                at = parent[&x].0;
            }
            ways.reverse();
            return Some((w, ways));
        }
        for &(t, dw, way) in next.get(&s).into_iter().flatten() {
            heap.push(std::cmp::Reverse((w + dw, t, Some(s), way)));
        }
    }
    None
}

fn vertex_at(base: &Path, x: f64) -> u32 {
    let lon = (x * 0.001 * 1e7).round() as i64;
    rows(&base.join("vertices.csv"))
        .iter()
        .find(|r| r["lat_e7"] == "0" && r["lon_e7"].parse::<i64>().unwrap() == lon)
        .map(|r| r["vertex"].parse().unwrap())
        .unwrap()
}

#[test]
fn evaluated_export_round_trips_the_restricted_junction() {
    let dir = tempfile::tempdir().unwrap();
    let g = graph(dir.path());
    let g = g.to_str().unwrap();
    let base = dir.path().join("base");
    assert!(run(&["export", g, "--view", "base", "-o", base.to_str().unwrap()]).0);
    let manifest: Value =
        serde_json::from_str(&fs::read_to_string(base.join("manifest.json")).unwrap()).unwrap();
    assert_eq!(manifest["view"], "base");
    assert!(
        manifest["attribution"]
            .as_str()
            .unwrap()
            .contains("OpenStreetMap")
    );
    // The no-turn relation survives as an ordered arc sequence.
    assert!(
        rows(&base.join("restrictions.csv"))
            .iter()
            .any(|r| r["kind"] == "no")
    );
    let (s, t) = (vertex_at(&base, 0.), vertex_at(&base, 3.));
    for (mode, want) in [("car", vec![12, 13, 14]), ("bike", vec![10, 11, 14])] {
        let out = dir.path().join(mode);
        let (ok, tables) = run(&[
            "export",
            g,
            "--view",
            "evaluated",
            "--mode",
            mode,
            "-o",
            out.to_str().unwrap(),
        ]);
        assert!(ok);
        assert_eq!(tables.as_array().unwrap().len(), 2);
        let (weight, ways) = shortest(&out, s, t).unwrap();
        assert_eq!(ways, want, "{mode}");
        let (ok, route) = run(&[
            "route",
            g,
            "--from",
            "0,0",
            "--to",
            "0.003,0",
            "--radius-m",
            "1",
            "--mode",
            mode,
        ]);
        assert!(ok);
        assert_eq!(route["weight"].as_u64().unwrap(), weight);
    }
    // Re-exporting replaces the directory atomically; a foreign directory is refused.
    assert!(run(&["export", g, "--view", "base", "-o", base.to_str().unwrap()]).0);
    let foreign = dir.path().join("foreign");
    fs::create_dir(&foreign).unwrap();
    fs::write(foreign.join("keep.txt"), "x").unwrap();
    assert!(
        !run(&[
            "export",
            g,
            "--view",
            "base",
            "-o",
            foreign.to_str().unwrap()
        ])
        .0
    );
    assert!(foreign.join("keep.txt").exists());
}

#[test]
fn matrix_matches_routes_and_separates_failures() {
    let dir = tempfile::tempdir().unwrap();
    let g = graph(dir.path());
    let g = g.to_str().unwrap();
    let req = dir.path().join("stops.json");
    let stops = json!([
        {"id": "s", "location": [0.0, 0.0]},
        {"id": "t", "location": [0.003, 0.0]},
        {"id": "x", "location": [0.009, 0.0]},
        {"id": "far", "location": [1.0, 1.0]},
        {"id": "s-again", "location": [0.0, 0.0]}
    ]);
    fs::write(
        &req,
        json!({"schema": 1, "mode": "car", "radius_m": 1, "stops": stops,
               "stop_behavior": "reset_at_service"})
        .to_string(),
    )
    .unwrap();
    let (ok, m) = run(&["matrix", g, "--request", req.to_str().unwrap()]);
    assert!(ok, "{m}");
    let status = |i: usize, j: usize| m["status"][i][j].as_str().unwrap().to_owned();
    assert_eq!(status(0, 1), "ok");
    assert_eq!(status(1, 0), "unreachable");
    assert_eq!(status(3, 0), "no_snap");
    assert_eq!(status(0, 3), "no_snap");
    assert_eq!(m["weight"][1][0], Value::Null);
    assert_eq!(m["sources"][4], "s-again");
    assert_eq!(m["weight"][0][1], m["weight"][4][1]);
    let (_, route) = run(&[
        "route",
        g,
        "--from",
        "0,0",
        "--to",
        "0.003,0",
        "--radius-m",
        "1",
    ]);
    for k in ["weight", "duration_ms", "distance_mm"] {
        assert_eq!(m[k][0][1], route[k], "{k}");
    }
    // A bad request is a request error, not a matrix of failures.
    fs::write(
        &req,
        json!({"schema": 1, "mode": "car", "stops": [], "stop_behavior": "reset_at_service"})
            .to_string(),
    )
    .unwrap();
    let (ok, err) = run(&["matrix", g, "--request", req.to_str().unwrap()]);
    assert!(!ok);
    assert_eq!(err["error"]["code"], "invalid_request");
}

#[test]
fn continuing_a_stop_preserves_restrictions_and_reports_missing_approaches() {
    let dir = tempfile::tempdir().unwrap();
    let g = graph(dir.path());
    let req = dir.path().join("stops.json");
    let matrix = |behavior: &str, from: f64, via: f64, to: f64| {
        fs::write(
            &req,
            json!({
                "schema": 1, "mode": "car", "radius_m": 1, "stop_behavior": behavior,
                "stops": [
                    {"id": "previous", "location": [from, 0]},
                    {"id": "source", "location": [via, 0]},
                    {"id": "target", "location": [to, 0]}
                ],
                "sources": [1], "destinations": [2]
            })
            .to_string(),
        )
        .unwrap();
        let (ok, m) = run(&[
            "matrix",
            g.to_str().unwrap(),
            "--request",
            req.to_str().unwrap(),
        ]);
        assert!(ok, "{m}");
        m["status"][0][0].clone()
    };
    for (from, via, to, status) in [
        (0.001, 0.002, 0.003, "unreachable"), // forbidden turn at the source
        (0.020, 0.0225, 0.024, "unreachable"), // active restriction inside the via way
        (0.032, 0.031, 0.030, "unreachable"), // bollard
        (0.090, 0.092, 0.094, "unreachable"), // destination-only network
        (0.009, 0.002, 0.003, "unreachable"), // disconnected approach
        (1., 0.002, 0.003, "no_snap"),
    ] {
        assert_eq!(matrix("reset_at_service", from, via, to), "ok", "{via}");
        assert_eq!(
            matrix("continue_on_arrival", from, via, to),
            status,
            "{via}"
        );
    }
}
