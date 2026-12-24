//! Steps, roundabouts, forks and lane guidance on the synthetic fixture.
use std::path::Path;
use std::process::Command;

use rustroute_osm::{BuildOptions, build};
use serde_json::Value;

const INPUT: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/tests/fixtures/streets.osm.pbf"
);

struct Fixture(tempfile::TempDir);

impl Fixture {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        build(
            Path::new(INPUT),
            &BuildOptions {
                temp_dir: dir.path(),
                sort_bytes: 1 << 20,
                strict: false,
            },
        )
        .unwrap()
        .save(&dir.path().join("graph.rr"))
        .unwrap();
        Self(dir)
    }

    fn route(&self, from: &str, to: &str) -> Value {
        self.route_by(from, to, "car")
    }

    fn route_by(&self, from: &str, to: &str, mode: &str) -> Value {
        let out = Command::new(env!("CARGO_BIN_EXE_rustroute"))
            .current_dir(self.0.path())
            .args([
                "route",
                "graph.rr",
                "--from",
                from,
                "--to",
                to,
                "--radius-m",
                "5",
                "--steps",
                "--lanes",
                "--mode",
                mode,
            ])
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stdout)
        );
        serde_json::from_slice(&out.stdout).unwrap()
    }
}

fn steps(route: &Value) -> &Vec<Value> {
    route["legs"][0]["steps"].as_array().unwrap()
}

fn kinds(route: &Value) -> Vec<(String, String)> {
    steps(route)
        .iter()
        .map(|s| {
            let m = &s["maneuver"];
            (
                m["type"].as_str().unwrap().to_owned(),
                m["modifier"].as_str().unwrap_or("").to_owned(),
            )
        })
        .collect()
}

/// (arrows, valid, recommended) per lane at the step's maneuver junction.
fn lanes(step: &Value) -> Vec<(String, bool, bool)> {
    step["intersections"][0]["lanes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|l| {
            let arrows: Vec<&str> = l["indications"]
                .as_array()
                .unwrap()
                .iter()
                .map(|a| a.as_str().unwrap())
                .collect();
            (
                arrows.join(";"),
                l["valid"].as_bool().unwrap(),
                l["recommended"].as_bool().unwrap(),
            )
        })
        .collect()
}

/// Steps tile the route: shared boundary points, and costs that sum to the route totals.
fn covers(route: &Value) {
    let steps = steps(route);
    let n = route["geometry"]["coordinates"].as_array().unwrap().len();
    assert_eq!(steps[0]["geometry_range"][0], 0);
    assert_eq!(steps.last().unwrap()["geometry_range"][1], n - 1);
    for pair in steps.windows(2) {
        assert_eq!(pair[0]["geometry_range"][1], pair[1]["geometry_range"][0]);
    }
    for k in ["distance_mm", "duration_ms"] {
        let sum: u64 = steps.iter().map(|s| s[k].as_u64().unwrap()).sum();
        assert_eq!(sum, route[k].as_u64().unwrap(), "{k}");
    }
}

#[test]
fn roundabout_exit_fork_and_lanes() {
    let f = Fixture::new();
    let r = f.route("0.2,0", "0.217,0.0005");
    covers(&r);
    assert_eq!(
        kinds(&r),
        [
            ("depart".into(), String::new()),
            ("roundabout".into(), "straight".into()),
            ("fork".into(), "slight left".into()),
            ("arrive".into(), String::new()),
        ]
    );
    let s = steps(&r);
    assert_eq!(s[1]["maneuver"]["exit"], 2);
    // The exit points due east. The later fork must not change its bearing.
    assert_eq!(s[1]["maneuver"]["bearing_after"], 90);
    assert_eq!(s[1]["name"], "East Road");
    assert_eq!(
        s[1]["instruction"],
        "At the roundabout, take the 2nd exit onto East Road"
    );
    assert_eq!(s[2]["name"], "Upper Fork");
    // The left branch has no slight_left arrow, so the through lane serves it.
    assert_eq!(
        lanes(&s[2]),
        [
            ("through".into(), true, true),
            ("slight_right".into(), false, false)
        ]
    );
    // Passing straight through the lane-tagged junction inside the first step.
    let passed = s[0]["intersections"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["lanes"].is_array())
        .unwrap();
    let valid: Vec<bool> = passed["lanes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|l| l["valid"].as_bool().unwrap())
        .collect();
    assert_eq!(valid, [false, true, true]);

    let r = f.route("0.2,0", "0.217,-0.0005");
    assert_eq!(steps(&r)[2]["maneuver"]["modifier"], "slight right");
    assert_eq!(
        lanes(&steps(&r)[2]),
        [
            ("through".into(), false, false),
            ("slight_right".into(), true, true)
        ]
    );
}

#[test]
fn turns_pick_the_lanes_with_matching_arrows() {
    let f = Fixture::new();
    let left = f.route("0.2,0", "0.203,0.003");
    covers(&left);
    assert_eq!(kinds(&left)[1], ("turn".into(), "left".into()));
    assert_eq!(steps(&left)[1]["instruction"], "Turn left onto Left Street");
    assert_eq!(
        lanes(&steps(&left)[1]),
        [
            ("left".into(), true, true),
            ("through".into(), false, false),
            ("through;right".into(), false, false)
        ]
    );
    let right = f.route("0.2,0", "0.203,-0.003");
    assert_eq!(
        lanes(&steps(&right)[1]),
        [
            ("left".into(), false, false),
            ("through".into(), false, false),
            ("through;right".into(), true, true)
        ]
    );
    // Intersections expose every road with legal entries and the chosen exit.
    let i = &steps(&right)[1]["intersections"][0];
    assert_eq!(i["bearings"].as_array().unwrap().len(), 4);
    assert_eq!(i["entry"][i["out"].as_u64().unwrap() as usize], true);
}

#[test]
fn turn_restrictions_override_lane_arrows() {
    let f = Fixture::new();
    // A left arrow exists, but the relation bans the turn: the route detours.
    let r = f.route("0.23,0", "0.233,0.003");
    covers(&r);
    let ways: Vec<i64> = r["trace"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["span"]["way"].as_i64().unwrap())
        .collect();
    assert_eq!(ways, [230, 232, 234, 235]);
    let first = &steps(&r)[0];
    let tagged = first["intersections"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["lanes"].is_array())
        .unwrap();
    let left = &tagged["lanes"][0];
    assert_eq!(left["indications"][0], "left");
    assert_eq!(left["valid"], false);
    assert_eq!(left["recommended"], false);
    // The banned exit is not a legal entry at that junction.
    let entries = tagged["entry"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e.as_bool().unwrap())
        .count();
    assert_eq!(entries, 2);
    assert_eq!(steps(&r)[1]["instruction"], "Turn left onto Loop");

    // The legal right turn has no arrow: guidance flags the conflict instead of guessing.
    let r = f.route("0.23,0", "0.233,-0.003");
    let i = &steps(&r)[1]["intersections"][0];
    assert_eq!(i["lane_conflict"], true);
    assert!(
        i["lanes"]
            .as_array()
            .unwrap()
            .iter()
            .all(|l| l["valid"] == false)
    );
}

/// Lane chosen on the first traversal, the drawn latitude at the start, and conflicts.
fn first_lane(route: &Value) -> (u64, f64, u64) {
    let lanes = &route["lanes"];
    (
        lanes["traversals"][0]["lane"].as_u64().unwrap(),
        lanes["geometry"]["coordinates"][0][1].as_f64().unwrap(),
        lanes["conflicts"].as_u64().unwrap(),
    )
}

#[test]
fn the_route_is_drawn_in_the_lane_its_movement_needs() {
    let f = Fixture::new();
    // Main Street runs east with lanes left|through|through;right, 3 m each. Right of
    // travel is south, so lane 0 sits 3 m north of the OSM line and lane 2 3 m south.
    let metres = |lat: f64| (lat * 110_540.).round();
    let (lane, lat, conflicts) = first_lane(&f.route("0.2,0", "0.203,0.003"));
    assert_eq!((lane, metres(lat), conflicts), (0, 3., 0));
    let (lane, lat, _) = first_lane(&f.route("0.2,0", "0.203,-0.003"));
    assert_eq!((lane, metres(lat)), (2, -3.));
    // Straight on, both through lanes serve; keep right.
    let straight = f.route("0.2,0", "0.206,0");
    assert_eq!(first_lane(&straight).0, 2);
    assert_eq!(straight["lanes"]["traversals"][0]["strip"], 2);
    assert_eq!(straight["lanes"]["traversals"][0]["tagged"], true);

    // The legal right turn off West Avenue (left|through) has no arrow. The tags lose:
    // no lane is penalised, the conflict is counted and the car keeps right.
    let (lane, _, conflicts) = first_lane(&f.route("0.23,0", "0.233,-0.003"));
    assert_eq!((lane, conflicts), (1, 1));

    // Way 10 carries a cycle lane on its right: bikes ride in it, 2.25 m off the line.
    let bike = f.route_by("0,0", "0.002,0", "bike");
    let first = &bike["lanes"]["traversals"][0];
    assert_eq!(first["kind"]["kind"], "cycle_lane");
    assert_eq!(first["offset_m"], 2.25);
}

#[test]
fn ferries_reach_islands_and_are_announced() {
    let f = Fixture::new();
    let r = f.route("0.25,0", "0.272,0");
    covers(&r);
    let texts: Vec<&str> = steps(&r)
        .iter()
        .map(|s| s["instruction"].as_str().unwrap())
        .collect();
    assert_eq!(
        texts,
        [
            "Head east on Quay",
            "Take the ferry Blue Star",
            "Leave the ferry and continue on Island Road",
            "You have arrived",
        ]
    );
    assert_eq!(kinds(&r)[1].0, "ferry");
    assert_eq!(kinds(&r)[2].0, "disembark");
    // Two ways of 1.1 km at 11 km/h, and one wait of six minutes, not one for each way.
    let minutes = steps(&r)[1]["duration_ms"].as_u64().unwrap() as f64 / 60_000.;
    assert!((17.9..18.4).contains(&minutes), "{minutes}");
    let aboard = |r: &Value| {
        let trace = r["trace"].as_array().unwrap();
        trace.iter().filter(|t| t["ferry"] == true).count()
    };
    assert_eq!(aboard(&r), 2);

    // The passenger line parts from the car ferry at sea, where nobody changes ships.
    let walk = f.route_by("0.25,0", "0.261,0.011", "walk");
    assert_eq!(aboard(&walk), 2);
    assert_eq!(kinds(&walk).iter().filter(|k| k.0 == "ferry").count(), 1);

    let refused = |from: &str, to: &str, mode: &str, code: &str| {
        let out = Command::new(env!("CARGO_BIN_EXE_rustroute"))
            .current_dir(f.0.path())
            .args(["route", "graph.rr", "--radius-m", "50", "--mode", mode])
            .args(["--from", from, "--to", to])
            .output()
            .unwrap();
        let body: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(body["error"]["code"], code);
    };
    refused("0.25,0", "0.261,0.011", "car", "no_path");
    // Nobody starts a trip at sea.
    refused("0.256,0", "0.272,0", "walk", "no_origin_snap");
}
