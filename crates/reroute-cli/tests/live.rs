//! Live revisions change routes and matrices consistently, expire, and roll back.
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use reroute_route_osm::{BuildOptions, build};
use serde_json::{Value, json};

const INPUT: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/tests/fixtures/streets.osm.pbf"
);
const ISSUED: &str = "2026-12-19T08:00:00Z";
const DURING: &str = "2026-12-19T08:30:00Z";
const AFTER: &str = "2026-12-19T10:00:00Z";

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

fn publish(dir: &Path, store: &str, observations: &Value) -> Value {
    let feed = dir.join("feed.json");
    let body =
        json!({"schema": 1, "source": "test", "issued_at": ISSUED, "observations": observations});
    fs::write(&feed, body.to_string()).unwrap();
    let graph = dir.join("graph.rr");
    let (ok, out) = run(&[
        "live",
        "publish",
        feed.to_str().unwrap(),
        "--store",
        store,
        "--graph",
        graph.to_str().unwrap(),
    ]);
    assert!(ok, "{out}");
    out
}

/// Ways and duration of a fixture route from node 1 (0,0) to `to`.
fn route(graph: &str, mode: &str, to: &str, live: &[&str]) -> (Vec<i64>, u64, Value) {
    let mut args = vec![
        "route",
        graph,
        "--from",
        "0,0",
        "--to",
        to,
        "--mode",
        mode,
        "--radius-m",
        "5",
        "--explain",
    ];
    args.extend_from_slice(live);
    let (ok, out) = run(&args);
    assert!(ok, "{args:?}: {out}");
    let ways = out["trace"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["span"]["way"].as_i64().unwrap())
        .collect();
    (ways, out["duration_ms"].as_u64().unwrap(), out)
}

#[test]
#[allow(clippy::too_many_lines)] // One scenario walks a revision history in order.
fn closures_speeds_turns_and_weather_follow_the_pinned_revision() {
    let dir = tempfile::tempdir().unwrap();
    let g = graph(dir.path());
    let g = g.to_str().unwrap();
    let store = dir.path().join("live");
    let s = store.to_str().unwrap();
    let bike = |live: &[&str]| route(g, "bike", "0.002,0", live);
    let car = |live: &[&str]| route(g, "car", "0.003,0", live);
    // Car cannot use gravel way 10, so closing way 13 leaves it without a path.
    let car_blocked = |live: &[&str]| {
        let mut args = vec![
            "route", g, "--from", "0,0", "--to", "0.003,0", "--mode", "car",
        ];
        args.extend_from_slice(live);
        let (ok, out) = run(&args);
        !ok && out["error"]["code"] == "no_path"
    };

    let (ways, base_ms, _) = bike(&[]);
    assert_eq!(ways, [10, 11]);
    assert_eq!(car(&[]).0, [12, 13, 14]);

    // Revision 1: mode-specific closures with an end time, plus two entries that cannot be
    // matched and must be quarantined rather than guessed.
    let r1 = publish(
        dir.path(),
        s,
        &json!([
            {"id": "works-11", "type": "closure", "modes": ["bike"], "way": 11, "direction": "both",
             "valid_until": "2026-12-19T09:00:00Z", "reason": "roadworks"},
            {"id": "works-13", "type": "closure", "modes": ["car"], "way": 13, "from_node": 3, "to_node": 4},
            {"id": "ghost", "type": "closure", "way": 99999, "direction": "both"},
            {"id": "mid", "type": "speed", "way": 21, "from_node": 27, "to_node": 23, "speed_kmh": 10}
        ]),
    );
    assert_eq!(r1["revision"], 1);
    let quarantined: Vec<&str> = r1["matched"]["quarantined"]
        .as_array()
        .unwrap()
        .iter()
        .map(|q| q["id"].as_str().unwrap())
        .collect();
    assert_eq!(quarantined, ["ghost", "mid"]);

    let at = |t| ["--live", s, "--live-at", t];
    let (ways, _, out) = bike(&at(DURING));
    // Way 13 is closed for cars only, so bikes still use it.
    assert_eq!(ways, [12, 13]);
    assert_eq!(out["live"]["revision"], 1);
    assert!(car_blocked(&at(DURING)));
    // The bike closure has expired; the open-ended car closure has not.
    let (ways, _, out) = bike(&at(AFTER));
    assert_eq!(ways, [10, 11]);
    assert_eq!(out["live"]["expired"], 1);
    assert!(car_blocked(&at(AFTER)));

    // Revision 2: replace the closures with a slow probe speed in the travelled direction.
    // A report for the opposite direction must not touch this oneway.
    publish(
        dir.path(),
        s,
        &json!([
            {"id": "works-11", "delete": true},
            {"id": "works-13", "delete": true},
            {"id": "slow", "type": "speed", "modes": ["bike"], "way": 11, "from_node": 2, "to_node": 4,
             "speed_kmh": 2, "observed_at": ISSUED},
        ]),
    );
    let (ways, _, out) = bike(&at(DURING));
    assert_eq!(ways, [12, 13]);
    assert_eq!(out["live"]["speed_arcs"], 1);
    assert_eq!(car(&at(DURING)).0, [12, 13, 14]);
    publish(
        dir.path(),
        s,
        &json!([{"id": "slow", "type": "speed", "modes": ["bike"], "way": 11, "from_node": 4,
                 "to_node": 2, "speed_kmh": 2}]),
    );
    assert_eq!(bike(&at(DURING)).0, [10, 11]);

    // Revision 4: a turn delay keeps the route but adds its time; a turn closure moves it.
    publish(
        dir.path(),
        s,
        &json!([
            {"id": "slow", "delete": true},
            {"id": "signal", "type": "turn_delay", "from_way": 10, "via_node": 2, "to_way": 11, "delay_s": 20}
        ]),
    );
    let (ways, ms, _) = bike(&at(DURING));
    assert_eq!((ways, ms), (vec![10, 11], base_ms + 20_000));
    publish(
        dir.path(),
        s,
        &json!([{"id": "signal", "type": "turn_closure", "from_way": 10, "via_node": 2, "to_way": 11}]),
    );
    assert_eq!(bike(&at(DURING)).0, [12, 13]);

    // Revision 6: rain slows bikes, and gravel way 10 more than asphalt.
    publish(
        dir.path(),
        s,
        &json!([
            {"id": "signal", "delete": true},
            {"id": "rain", "type": "weather", "bbox": [-0.01, -0.01, 0.01, 0.01], "precipitation_mm_h": 4}
        ]),
    );
    let (ways, ms, out) = bike(&at(DURING));
    assert_eq!(ways, [10, 11]);
    assert!(ms > base_ms * 115 / 100, "{ms} vs {base_ms}");
    assert_eq!(out["trace"][0]["explanation"]["wet"], true);

    // Matrices pin the same revision and agree with routes.
    let stops = dir.path().join("stops.json");
    fs::write(
        &stops,
        json!({"schema": 1, "mode": "bike", "radius_m": 5, "stop_behavior": "reset_at_service",
               "stops": [{"id": "a", "location": [0, 0]}, {"id": "b", "location": [0.002, 0]}]})
        .to_string(),
    )
    .unwrap();
    let (ok, m) = run(&[
        "matrix",
        g,
        "--request",
        stops.to_str().unwrap(),
        "--live",
        s,
        "--live-at",
        DURING,
    ]);
    assert!(ok, "{m}");
    assert_eq!(m["duration_ms"][0][1].as_u64(), Some(ms));
    assert_eq!(m["snapshot"]["live"]["revision"], 6);

    // Older revisions stay readable: pin one, or roll the pointer back.
    let pinned = ["--live", s, "--live-at", DURING, "--live-revision", "5"];
    assert_eq!(bike(&pinned).0, [12, 13]);
    let (ok, _) = run(&["live", "rollback", "--store", s, "--to", "1"]);
    assert!(ok);
    assert_eq!(bike(&at(DURING)).0, [12, 13]);
    let (_, status) = run(&["live", "status", "--store", s]);
    assert_eq!(status["current"], 1);
    assert_eq!(status["revisions"], json!([1, 2, 3, 4, 5, 6]));

    // An invalid feed publishes nothing.
    let feed = dir.path().join("bad.json");
    let bad = json!({"schema": 1, "source": "test", "issued_at": ISSUED, "observations": [
        {"id": "stop", "type": "speed", "way": 11, "direction": "forward", "speed_kmh": 0}]});
    fs::write(&feed, bad.to_string()).unwrap();
    let (ok, _) = run(&["live", "publish", feed.to_str().unwrap(), "--store", s]);
    assert!(!ok);
    let (_, status) = run(&["live", "status", "--store", s]);
    assert_eq!(status["revisions"].as_array().unwrap().len(), 6);
}

#[test]
fn snapping_skips_a_closed_one_way_and_pushing_obeys_turn_closures() {
    let dir = tempfile::tempdir().unwrap();
    let g = graph(dir.path());
    let store = dir.path().join("live");
    let s = store.to_str().unwrap();
    publish(
        dir.path(),
        s,
        &json!([
            {"id":"closed","type":"closure","modes":["car"],"way":10,"direction":"forward"},
            {"id":"push","type":"turn_closure","modes":["bike"],"from_way":240,"via_node":241,"to_way":241}
        ]),
    );
    let query = |mode: &str, from: &str, to: &str| {
        let (ok, r) = run(&[
            "route",
            g.to_str().unwrap(),
            "--live",
            s,
            "--live-at",
            DURING,
            "--from",
            from,
            "--to",
            to,
            "--mode",
            mode,
            "--connected",
            "--radius-m",
            "60",
        ]);
        assert!(ok, "{r}");
        r["trace"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["span"]["way"].as_i64().unwrap())
            .collect::<Vec<_>>()
    };
    assert_eq!(query("car", "0.0005,0", "0.003,0"), [12, 13, 14]);
    assert_eq!(query("bike", "0.240,0", "0.243,0"), [240, 243, 242]);
}

#[test]
fn a_via_point_keeps_the_exact_forecast_horizon() {
    let dir = tempfile::tempdir().unwrap();
    let g = graph(dir.path());
    let store = dir.path().join("live");
    let s = store.to_str().unwrap();
    publish(
        dir.path(),
        s,
        &json!([
            {"id":"soon","type":"closure","way":202,"direction":"forward","valid_from":"2026-12-19T08:00:20Z"}
        ]),
    );
    let request = dir.path().join("timed.json");
    // The first leg takes 13.343 s. Way 202 is reached after 40 s, inside the original minute.
    fs::write(
        &request,
        json!({"schema":1,"mode":"car","locations":[[0.2,0],[0.201,0],[0.206,0]],
        "context":{"timezone":"UTC"},"depart_at":ISSUED,"horizon_min":1})
        .to_string(),
    )
    .unwrap();
    let check = || {
        let (ok, out) = run(&[
            "route",
            g.to_str().unwrap(),
            "--live",
            s,
            "--request",
            request.to_str().unwrap(),
        ]);
        assert!(!ok);
        assert_eq!(out["error"]["code"], "no_path");
    };
    check();
    // The observation expires before the via point. FIFO keeps a closure in
    // effect once it starts, including on the other side of a leg boundary.
    publish(
        dir.path(),
        s,
        &json!([
            {"id":"soon","delete":true},
            {"id":"early","type":"turn_closure","from_way":200,"via_node":201,"to_way":202,
             "valid_from":"2026-12-19T08:00:05Z","valid_until":"2026-12-19T08:00:10Z"}
        ]),
    );
    check();
}

#[test]
fn mid_segment_reversal_does_not_visit_the_closed_junction_ahead() {
    let dir = tempfile::tempdir().unwrap();
    let g = graph(dir.path());
    let store = dir.path().join("live");
    let s = store.to_str().unwrap();
    publish(
        dir.path(),
        s,
        &json!([{"id":"turn","type":"turn_closure","from_way":70,"via_node":70,"to_way":70}]),
    );
    let path = dir.path().join("route.json");
    let mut req = json!({"schema":1,"mode":"car","explain":true,"context":{"instant":ISSUED,"timezone":"UTC"},
        "locations":[[0.0708,0],[0.0705,0],[0.0708,0]]});
    for timed in [false, true] {
        if timed {
            req["depart_at"] = json!(ISSUED);
        }
        fs::write(&path, req.to_string()).unwrap();
        let (ok, out) = run(&[
            "route",
            g.to_str().unwrap(),
            "--live",
            s,
            "--request",
            path.to_str().unwrap(),
        ]);
        assert!(ok, "{out}");
        assert_eq!(out["trace"][1]["explanation"]["turn"], "uturn");
        assert!(out["distance_mm"].as_u64().unwrap() < 67_000);
    }
}
