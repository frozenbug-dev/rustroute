//! Combined trips match exhaustive enumeration, and bikes may be pushed where walking is legal.
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use rustroute_osm::{BuildOptions, build};
use serde_json::{Value, json};

const INPUT: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/tests/fixtures/streets.osm.pbf"
);

fn graph(dir: &Path) -> PathBuf {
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

fn run(args: &[&str]) -> Value {
    let out = Command::new(env!("CARGO_BIN_EXE_rustroute"))
        .args(args)
        .output()
        .unwrap();
    let body: Value = serde_json::from_slice(&out.stdout).unwrap_or(Value::Null);
    assert!(out.status.success(), "{args:?}: {body}");
    body
}

fn point(p: &Value) -> String {
    format!("{},{}", p[0], p[1])
}

#[test]
fn park_and_walk_takes_the_best_transfer_not_the_nearest() {
    let dir = tempfile::tempdir().unwrap();
    let g = graph(dir.path());
    let g = g.to_str().unwrap();
    // The destination is on a footway. p2 is the closest car park to it, but cars reach p2
    // only by the long way round; p1 costs a longer walk and wins.
    let mut request = json!({
        "schema": 1, "from": [0.2400, 0], "to": [0.2418, 0], "modes": ["car", "walk"],
        "radius_m": 20, "steps": true,
        "transfers": [
            {"id": "p1", "location": [0.2410, 0], "park_s": 60},
            {"id": "p2", "location": [0.2422, 0], "park_s": 60},
            {"id": "p3", "location": [1, 1], "available": false},
            {"id": "p4", "location": [0.0095, 0]}
        ]
    });
    let path = dir.path().join("trip.json");
    let plan = |request: &Value| {
        fs::write(&path, request.to_string()).unwrap();
        run(&["trip", g, "--request", path.to_str().unwrap()])
    };
    let out = plan(&request);
    assert_eq!(out["transfer"]["id"], "p1");
    assert_eq!(out["vehicle"], json!({"mode": "car", "left_at": "p1"}));
    let statuses: Vec<&str> = out["candidates"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["status"].as_str().unwrap())
        .collect();
    // The unavailable, unsnappable p3 is absent from the matrix columns.
    // Its missing snap must not be attributed to the disconnected p4.
    assert_eq!(statuses, ["ok", "ok", "unavailable", "unreachable"]);
    assert_eq!(
        out["legs"][1]["steps"][0]["instruction"],
        "Head east on the footway"
    );

    // Exhaustive enumeration: route both legs through every usable transfer separately.
    let mut best: Option<(u64, String)> = None;
    for t in request["transfers"].as_array().unwrap() {
        if t["available"] == false || t["id"] == "p4" {
            continue;
        }
        let at = point(&t["location"]);
        let leg = |from: &str, to: &str, mode: &str| {
            run(&[
                "route",
                g,
                "--from",
                from,
                "--to",
                to,
                "--mode",
                mode,
                "--radius-m",
                "20",
            ])["weight"]
                .as_u64()
                .unwrap()
        };
        let total = leg("0.24,0", &at, "car") + 60_000 + leg(&at, "0.2418,0", "walk");
        let candidate = out["candidates"]
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["id"] == t["id"])
            .unwrap();
        assert_eq!(candidate["total"]["weight"].as_u64(), Some(total));
        if best.as_ref().is_none_or(|b| total < b.0) {
            best = Some((total, t["id"].as_str().unwrap().to_owned()));
        }
    }
    let (total, id) = best.unwrap();
    assert_eq!(
        (
            out["total"]["weight"].as_u64(),
            out["transfer"]["id"].as_str()
        ),
        (Some(total), Some(id.as_str()))
    );

    // A parking fee, priced by the value of time, moves the car to p2.
    request["value_of_time_per_hour"] = json!(10);
    request["transfers"][0]["fee"] = json!(5);
    assert_eq!(plan(&request)["transfer"]["id"], "p2");
    // A walking limit rules p1 out on distance alone.
    request["transfers"][0]["fee"] = json!(0);
    request["max_second_leg_m"] = json!(60);
    let out = plan(&request);
    assert_eq!(out["transfer"]["id"], "p2");
    assert_eq!(out["candidates"][0]["status"], "too_far");

    request["max_second_leg_m"] = json!(-1);
    fs::write(&path, request.to_string()).unwrap();
    let invalid = Command::new(env!("CARGO_BIN_EXE_rustroute"))
        .args(["trip", g, "--request", path.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(!invalid.status.success());
    assert!(String::from_utf8_lossy(&invalid.stdout).contains("max_second_leg_m"));
}

#[test]
fn bikes_are_pushed_by_default_or_when_the_profile_allows_it() {
    let dir = tempfile::tempdir().unwrap();
    let g = graph(dir.path());
    let g = g.to_str().unwrap();
    let route = |extra: &[&str]| {
        let mut args = vec![
            "route",
            g,
            "--from",
            "0.24,0",
            "--to",
            "0.243,0",
            "--mode",
            "bike",
            "--radius-m",
            "5",
            "--steps",
        ];
        args.extend_from_slice(extra);
        run(&args)
    };
    let ways = |r: &Value| -> Vec<(i64, bool)> {
        r["trace"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| (t["span"]["way"].as_i64().unwrap(), t["push"] == true))
            .collect()
    };
    // A profile file without `push` keeps the bike on the cycling network.
    let profile = dir.path().join("push.json");
    fs::write(&profile, r#"{"schema": 1, "base": "bike"}"#).unwrap();
    let ride = route(&["--profile", profile.to_str().unwrap()]);
    assert_eq!(ways(&ride), [(240, false), (243, false), (242, false)]);

    fs::write(
        &profile,
        r#"{"schema": 1, "base": "bike", "push": {"speed_kph": 4, "dismount_ms": 15000}}"#,
    )
    .unwrap();
    let push = route(&["--profile", profile.to_str().unwrap()]);
    assert_eq!(ways(&push), [(240, false), (241, true), (242, false)]);
    // The built-in bike pushes too.
    assert_eq!(ways(&route(&[])), ways(&push));
    // About 111 m at 4 km/h plus the dismount, against the ride around.
    let pushed = push["trace"][1]["duration_ms"].as_u64().unwrap();
    assert!((99_000..=101_000).contains(&pushed), "{pushed}");
    assert!(push["weight"].as_u64() < ride["weight"].as_u64());
    let instructions: Vec<&str> = push["legs"][0]["steps"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["instruction"].as_str().unwrap())
        .collect();
    assert_eq!(
        instructions,
        [
            "Head east on Push Street",
            "Dismount and push your bike along the footway",
            "Get back on your bike along Ride Street",
            "You have arrived"
        ]
    );

    // A push profile is only for bikes.
    fs::write(&profile, r#"{"schema": 1, "base": "car", "push": {}}"#).unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_rustroute"))
        .args([
            "route",
            g,
            "--from",
            "0.24,0",
            "--to",
            "0.243,0",
            "--mode",
            "car",
            "--profile",
        ])
        .arg(&profile)
        .output()
        .unwrap();
    assert!(!out.status.success());
}
