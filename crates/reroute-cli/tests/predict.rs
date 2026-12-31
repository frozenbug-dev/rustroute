//! Departure-time routes and matrices: typical speeds by local time, live closures that start
//! during the trip, forecast horizons, matrix parity and request validation.
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use reroute_route_osm::{BuildOptions, build};
use serde_json::{Value, json};

const INPUT: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/tests/fixtures/streets.osm.pbf"
);
/// Wednesday 16 December 2026, 03:00 and 08:30 in Bucharest (UTC+2).
const NIGHT: &str = "2026-12-16T01:00:00Z";
const RUSH: &str = "2026-12-16T06:30:00Z";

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

/// Way 11 crawls through the weekday morning rush, for bikes only.
fn typical(dir: &Path) -> String {
    let path = dir.join("typical.json");
    let body = json!({
        "schema": 1, "timezone": "Europe/Bucharest", "modes": ["bike"],
        "profiles": {"jam": [{"days": ["mo", "tu", "we", "th", "fr"], "from": "08:00", "to": "09:00",
                              "speed_factor": 0.05}]},
        "ways": [{"way": 11, "direction": "both", "profile": "jam"}]
    });
    fs::write(&path, body.to_string()).unwrap();
    path.to_str().unwrap().to_owned()
}

fn bike(g: &str, extra: &[&str]) -> Value {
    let mut args = vec![
        "route",
        g,
        "--from",
        "0,0",
        "--to",
        "0.002,0",
        "--mode",
        "bike",
        "--radius-m",
        "5",
        "--explain",
    ];
    args.extend_from_slice(extra);
    let (ok, out) = run(&args);
    assert!(ok, "{args:?}: {out}");
    out
}

fn ways(route: &Value) -> Vec<i64> {
    route["trace"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["span"]["way"].as_i64().unwrap())
        .collect()
}

#[test]
fn departure_time_follows_typical_speeds_and_live_closures() {
    let dir = tempfile::tempdir().unwrap();
    let g = graph(dir.path());
    let g = g.to_str().unwrap();
    let t = typical(dir.path());

    let snapshot = bike(g, &[]);
    let night = bike(g, &["--depart-at", NIGHT, "--typical", &t]);
    assert_eq!(night["time_model"], "time_dependent");
    assert_eq!(ways(&night), [10, 11]);
    assert_eq!(night["weight"], night["duration_ms"]);
    let (a, b) = (
        night["duration_ms"].as_u64().unwrap(),
        snapshot["duration_ms"].as_u64().unwrap(),
    );
    assert!(a.abs_diff(b) <= 2, "{a} vs {b}");
    assert_eq!(night["context"]["instant"], NIGHT);
    assert_eq!(night["context"]["timezone"], "Europe/Bucharest");
    assert_eq!(night["prediction"]["typical_ways"], 2);
    let arrive: jiff::Timestamp = night["arrive_at"].as_str().unwrap().parse().unwrap();
    let depart: jiff::Timestamp = NIGHT.parse().unwrap();
    assert_eq!(
        (arrive - depart).total(jiff::Unit::Millisecond).unwrap() as u64,
        a
    );

    let rush = bike(g, &["--depart-at", RUSH, "--typical", &t]);
    assert_eq!(ways(&rush), [12, 13]);
    // Cars are not in the pattern's modes, so their route ignores it.
    let (ok, car) = run(&[
        "route",
        g,
        "--from",
        "0,0",
        "--to",
        "0.003,0",
        "--mode",
        "car",
        "--depart-at",
        RUSH,
        "--typical",
        &t,
    ]);
    assert!(ok, "{car}");
    assert_eq!(car["prediction"]["typical_profiles"], 0);
}

#[test]
fn closures_that_start_during_the_trip_apply_within_the_horizon() {
    let dir = tempfile::tempdir().unwrap();
    let g = graph(dir.path());
    let g = g.to_str().unwrap();
    let t = typical(dir.path());
    // A closure on way 11 that starts 20 s after departure is in force when the rider gets
    // there; one that starts after the trip is not, and neither is one past the horizon.
    let store = dir.path().join("live");
    let s = store.to_str().unwrap();
    let feed = dir.path().join("feed.json");
    fs::write(
        &feed,
        json!({"schema": 1, "source": "test", "issued_at": NIGHT, "observations": [
            {"id": "soon", "type": "closure", "modes": ["bike"], "way": 11, "direction": "both",
             "valid_from": "2026-12-16T01:00:20Z"}
        ]})
        .to_string(),
    )
    .unwrap();
    let (ok, out) = run(&["live", "publish", feed.to_str().unwrap(), "--store", s]);
    assert!(ok, "{out}");
    let closed = bike(g, &["--depart-at", NIGHT, "--live", s, "--typical", &t]);
    assert_eq!(ways(&closed), [12, 13]);
    assert_eq!(closed["prediction"]["live_snapshots"], 2);
    assert_eq!(closed["prediction"]["closures"], 2);
    let later = bike(
        g,
        &[
            "--depart-at",
            "2026-12-16T00:50:00Z",
            "--live",
            s,
            "--typical",
            &t,
        ],
    );
    assert_eq!(ways(&later), [10, 11]);
    let blind = bike(
        g,
        &[
            "--depart-at",
            NIGHT,
            "--live",
            s,
            "--horizon-min",
            "0",
            "--typical",
            &t,
        ],
    );
    assert_eq!(ways(&blind), [10, 11]);
    // The snapshot route at the same instant does not see the closure yet.
    let (ok, snap) = run(&[
        "route",
        g,
        "--from",
        "0,0",
        "--to",
        "0.002,0",
        "--mode",
        "bike",
        "--radius-m",
        "5",
        "--explain",
        "--live",
        s,
        "--live-at",
        NIGHT,
    ]);
    assert!(ok, "{snap}");
    assert_eq!(ways(&snap), [10, 11]);
}

#[test]
fn matrix_cells_equal_departure_time_routes() {
    let dir = tempfile::tempdir().unwrap();
    let g = graph(dir.path());
    let g = g.to_str().unwrap();
    let t = typical(dir.path());
    let request = dir.path().join("stops.json");
    fs::write(
        &request,
        json!({"schema": 1, "mode": "bike", "radius_m": 5, "stop_behavior": "reset_at_service",
               "depart_at": RUSH,
               "stops": [{"id": "a", "location": [0, 0]}, {"id": "b", "location": [0.002, 0]}]})
        .to_string(),
    )
    .unwrap();
    let (ok, m) = run(&[
        "matrix",
        g,
        "--request",
        request.to_str().unwrap(),
        "--typical",
        &t,
    ]);
    assert!(ok, "{m}");
    assert_eq!(m["objective"], "arrival");
    assert_eq!(m["snapshot"]["time_model"], "time_dependent");
    let rush = bike(g, &["--depart-at", RUSH, "--typical", &t]);
    assert_eq!(m["duration_ms"][0][1], rush["duration_ms"]);
}

#[test]
fn departure_requests_are_validated() {
    let dir = tempfile::tempdir().unwrap();
    let g = graph(dir.path());
    let g = g.to_str().unwrap();
    let fail = |args: &[&str]| {
        let (ok, out) = run(args);
        assert!(!ok, "{args:?} should fail: {out}");
        out["error"]["message"].as_str().unwrap().to_owned()
    };
    let base = [
        "route", g, "--from", "0,0", "--to", "0.002,0", "--mode", "bike",
    ];
    // Without a typical file or context there is no zone for OSM time conditions.
    let message = fail(&[&base[..], &["--depart-at", NIGHT]].concat());
    assert!(message.contains("timezone"), "{message}");
    let message = fail(&[&base[..], &["--depart-at", "yesterday"]].concat());
    assert!(message.contains("depart_at"), "{message}");
    let request = dir.path().join("r.json");
    fs::write(
        &request,
        json!({"schema": 1, "mode": "bike", "locations": [[0, 0], [0.002, 0]], "depart_at": NIGHT,
               "context": {"instant": RUSH, "timezone": "Europe/Bucharest"}})
        .to_string(),
    )
    .unwrap();
    let message = fail(&["route", g, "--request", request.to_str().unwrap()]);
    assert!(message.contains("context.instant"), "{message}");
    let bad = dir.path().join("bad.json");
    fs::write(
        &bad,
        json!({"schema": 1, "timezone": "Europe/Bucharest", "profiles": {"x": [
            {"days": ["mo"], "from": "07:00", "to": "08:00", "speed_factor": 1.5}]}})
        .to_string(),
    )
    .unwrap();
    let message = fail(
        &[
            &base[..],
            &["--depart-at", NIGHT, "--typical", bad.to_str().unwrap()],
        ]
        .concat(),
    );
    assert!(message.contains("speed_factor"), "{message}");
}

#[test]
fn a_leg_after_a_via_point_departs_when_the_previous_leg_arrives() {
    let dir = tempfile::tempdir().unwrap();
    let g = graph(dir.path());
    let g = g.to_str().unwrap();
    let t = typical(dir.path());
    let route = |from: &str, via: Option<&str>, to: &str, at: &str| {
        let mut args = vec!["route", g, "--from", from, "--to", to, "--mode", "bike"];
        args.extend([
            "--radius-m",
            "5",
            "--steps",
            "--depart-at",
            at,
            "--typical",
            &t,
        ]);
        if let Some(via) = via {
            args.extend(["--via", via]);
        } else if from == "0.002,0" {
            // Replay the return with the same eastbound approach as the
            // continuous route. The bike continues to node 5 before turning.
            args.extend(["--heading-deg", "90"]);
        }
        let (ok, out) = run(&args);
        assert!(ok, "{args:?}: {out}");
        out
    };
    let ms = |v: &Value| v["duration_ms"].as_u64().unwrap();
    // Leave just early enough that the outward leg arrives as the 08:00 local jam on way 11
    // starts, so only the return leg runs into it.
    let jam: jiff::Timestamp = "2026-12-16T06:00:00Z".parse().unwrap();
    let out = route("0,0", None, "0.002,0", "2026-12-16T05:00:00Z");
    let depart = jam - jiff::SignedDuration::from_millis(ms(&out) as i64);
    let both = route("0,0", Some("0.002,0"), "0,0", &depart.to_string());
    let legs = both["legs"].as_array().unwrap();
    assert_eq!(ms(&legs[0]), ms(&out));
    let late = route("0.002,0", None, "0,0", &jam.to_string());
    assert_eq!(ways(&late)[..2], [14, 14]);
    let early = route("0.002,0", None, "0,0", "2026-12-16T05:00:00Z");
    assert_ne!(ms(&late), ms(&early), "the jam must matter for this test");
    assert_eq!(ms(&legs[1]), ms(&late));
    assert_eq!(ms(&both), ms(&out) + ms(&late));
    let arrive: jiff::Timestamp = both["arrive_at"].as_str().unwrap().parse().unwrap();
    assert_eq!(
        (arrive - depart).total(jiff::Unit::Millisecond).unwrap() as u64,
        ms(&both)
    );
}
