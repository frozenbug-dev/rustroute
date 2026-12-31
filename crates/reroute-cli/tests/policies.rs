//! Schema 1 through import, disk storage, planning and JSON output.
use serde_json::{Value, json};
use std::{fs, path::Path, process::Command};

struct Fixture(tempfile::TempDir);

impl Fixture {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let graph = reroute_route_osm::build(
            Path::new(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/tests/fixtures/streets.osm.pbf"
            )),
            &reroute_route_osm::BuildOptions {
                sort_bytes: 512,
                temp_dir: dir.path(),
                strict: false,
            },
        )
        .unwrap();
        graph.save(&dir.path().join("graph.rr")).unwrap();
        Self(dir)
    }

    fn query(&self, trip: &Value) -> Value {
        let path = self.0.path();
        fs::write(path.join("trip.json"), serde_json::to_vec(trip).unwrap()).unwrap();
        let result = Command::new(env!("CARGO_BIN_EXE_reroute"))
            .current_dir(path)
            .args(["route", "graph.rr", "--request", "trip.json"])
            .output()
            .unwrap();
        let reply: Value = serde_json::from_slice(&result.stdout).unwrap_or_else(|_| {
            panic!(
                "missing JSON for {trip}: {:?}",
                String::from_utf8_lossy(&result.stderr)
            )
        });
        assert_eq!(reply["schema"], 1);
        assert_eq!(
            result.status.success(),
            reply.get("error").is_none(),
            "{reply}"
        );
        if let Some(trace) = reply["trace"].as_array() {
            for field in ["duration_ms", "weight"] {
                assert_eq!(
                    reply[field],
                    trace
                        .iter()
                        .map(|t| t[field].as_u64().unwrap())
                        .sum::<u64>()
                );
            }
        }
        reply
    }
}

fn trip(from: f64, to: f64) -> Value {
    json!({"schema":1,"mode":"car","locations":[[from/1000.,0.],[to/1000.,0.]],"radius_m":1})
}

fn ways(result: &Value) -> Vec<i64> {
    result["trace"]
        .as_array()
        .unwrap_or_else(|| panic!("{result}"))
        .iter()
        .map(|t| t["span"]["way"].as_i64().unwrap())
        .collect()
}

#[test]
fn preference_delay_and_ban_have_different_effects() {
    let fixture = Fixture::new();
    let run = |action: Value| {
        let mut req = trip(0., 3.);
        req["mode"] = json!("bike");
        req["explain"] = json!(true);
        req["profile"] = json!({"schema":1,"base":"bike","rules":[action]});
        fixture.query(&req)
    };
    let mut normal = trip(0., 3.);
    normal["mode"] = json!("bike");
    let base = fixture.query(&normal);
    assert_eq!(ways(&base), [10, 11, 14]);
    assert!(base["trace"][0].get("explanation").is_none());
    // A bike in mixed traffic weighs more than its duration.
    let time = base["duration_ms"].as_u64().unwrap();
    let weight = base["weight"].as_u64().unwrap();
    assert!(weight > time);
    let prefer = run(
        json!({"id":"rough","when":{"field":"surface","in":["gravel","sand"]},"weight_factor":1.4}),
    );
    assert_eq!(ways(&prefer), ways(&base));
    assert_eq!(prefer["duration_ms"], time);
    assert!(prefer["weight"].as_u64().unwrap() > weight);
    assert_eq!(prefer["trace"][0]["explanation"]["rules"], json!(["rough"]));
    assert_eq!(
        prefer["trace"][0]["explanation"]["facts"]["surface"],
        "gravel"
    );
    assert_ne!(prefer["profile_sha256"], base["profile_sha256"]);
    let delay = run(json!({"when":{"field":"way","eq":10},"delay_ms":1200}));
    assert_eq!(delay["duration_ms"], time + 1200);
    assert_eq!(delay["weight"], weight + 1200);
    let penalty = run(json!({"when":{"field":"facility","eq":"lane"},"penalty_ms":1200}));
    assert_eq!(penalty["duration_ms"], time);
    assert_eq!(penalty["weight"], weight + 1200);
    let detour = run(json!({"when":{"field":"surface","eq":"gravel"},"weight_factor":10}));
    assert_eq!(ways(&detour), [12, 13, 14]);
    let ban = run(json!({"when":{"field":"way","eq":10},"forbid":true}));
    assert_eq!(ways(&ban), ways(&detour));
    let reason = &ban["trace"][0]["explanation"]["rejected"][0];
    assert_eq!(reason["way"], 10);
    assert_eq!(reason["rules"], json!(["rule-1"]));
    assert_eq!(reason["reason"], "profile");
    let blocked = run(json!({"when":{"field":"way","eq":14},"forbid":true}));
    assert_eq!(blocked["error"]["code"], "no_destination_snap");
}

#[test]
fn zones_turns_and_partial_costs() {
    let fixture = Fixture::new();
    let mut req = trip(0., 3.);
    req["mode"] = json!("bike");
    req["connected"] = json!(true);
    req["explain"] = json!(true);
    // No node is inside the zone but the short approach crosses it.
    req["profile"] = json!({"schema":1,"base":"bike","zones":{"school":[
        [0.0004,-0.0001],[0.0006,-0.0001],[0.0006,0.0001],[0.0004,0.0001]]},
        "rules":[{"when":{"field":"zone","eq":"school"},"forbid":true},
                 {"id":"right","when":{"field":"turn","eq":"right"},"delay_ms":500}]});
    let route = fixture.query(&req);
    assert_eq!(ways(&route), [12, 13, 14]);
    assert_eq!(route["trace"][1]["explanation"]["rules"], json!(["right"]));
    assert_eq!(route["trace"][2]["explanation"]["turn"], "left");
    req["profile"]["rules"][1] = json!({"when":{"field":"turn","eq":"right"},"forbid":true});
    assert_eq!(fixture.query(&req)["error"]["code"], "no_path");
    let part = |a, b| {
        let mut t = trip(a, b);
        t["profile"] = json!({"schema":1,"base":"car","rules":[
            {"when":{"field":"highway","eq":"residential"},"speed_factor":0.8,"speed_cap_kph":20},
            {"when":{"field":"lit","missing":true},"speed_factor":0.5,"weight_factor":1.4}
        ]});
        t["explain"] = json!(true);
        fixture.query(&t)
    };
    let (a, b, whole) = (part(9., 9.4), part(9.4, 10.), part(9., 10.));
    assert_eq!(whole["trace"][0]["explanation"]["speed_kph"], 12.);
    for field in ["duration_ms", "weight", "distance_mm"] {
        assert_eq!(
            whole[field],
            a[field].as_u64().unwrap() + b[field].as_u64().unwrap()
        );
    }
}

#[test]
fn purpose_and_destination_do_not_grant_through_access() {
    let f = Fixture::new();
    assert_eq!(f.query(&trip(90., 94.))["error"]["code"], "no_path");
    assert_eq!(ways(&f.query(&trip(90., 92.5))), [90, 91, 92]);
    assert_eq!(ways(&f.query(&trip(91.5, 94.))), [91, 92, 93]);
    let mut delivery = trip(100., 102.);
    assert_eq!(f.query(&delivery)["error"]["code"], "no_origin_snap");
    delivery["context"] = json!({"purpose":"delivery"});
    assert_eq!(ways(&f.query(&delivery)), [100, 100]);
    delivery["locations"][1][0] = json!(0.103);
    assert_eq!(f.query(&delivery)["error"]["code"], "no_destination_snap");
    delivery["mode"] = json!("walk");
    assert_eq!(ways(&f.query(&delivery)), [100, 100, 102]);
}

#[test]
fn conditional_grant_closure_direction_speed_and_turn() {
    let f = Fixture::new();
    let route = |a, b, context: Value| {
        let mut t = trip(a, b);
        t["context"] = context;
        t["explain"] = json!(true);
        f.query(&t)
    };
    let wet = json!({"wet":true});
    let dry = json!({"wet":false});
    let clock = |time: &str| json!({"timezone":"Europe/Monaco","instant":time});
    assert_eq!(
        ways(&route(110., 111., clock("2026-01-05T07:00:00Z"))),
        [110]
    );
    assert!(
        route(110., 111., clock("2026-01-05T11:00:00Z"))
            .get("error")
            .is_some()
    );
    assert!(
        route(110., 111., clock("2026-01-05T16:00:00Z"))
            .get("error")
            .is_some()
    );
    assert_eq!(ways(&route(24., 25., dry.clone())), [24]);
    assert!(route(24., 25., wet.clone()).get("error").is_some());
    let reverse = route(112., 111., wet.clone());
    assert_eq!(reverse["trace"][0]["reverse"], true);
    assert_eq!(reverse["trace"][0]["explanation"]["base_kph"], 8); // 80 % of 10
    assert!(route(112., 111., dry.clone()).get("error").is_some());
    assert_eq!(ways(&route(112., 114., dry.clone())), [112, 112]);
    assert_eq!(route(112., 114., wet.clone())["error"]["code"], "no_path");
    assert_eq!(route(114., 116., wet)["error"]["code"], "no_path");
    assert_eq!(ways(&route(114., 116., dry)), [114, 115]);
    assert_eq!(route(114., 116., json!({}))["error"]["code"], "no_path");
    let unknown = route(9., 10., json!({}));
    assert_eq!(unknown["coverage"]["unresolved_nodes"], 1);
    assert_eq!(unknown["coverage"]["example_relation"], 105);
    assert_eq!(unknown["time_model"], "snapshot");
    assert_eq!(
        route(9., 10., json!({"strict":true}))["error"]["code"],
        "incomplete_coverage"
    );
}

#[test]
fn malformed_profiles_and_context_are_invalid_requests() {
    let f = Fixture::new();
    let mut req = trip(0., 3.);
    for rule in [
        json!({"when":{"field":"surface","eq":"asphalt"},"speed_factor":0}),
        json!({"when":{"field":"way","eq":"10"},"forbid":true}),
        json!({"when":{"field":"turn","eq":"circle"},"forbid":true}),
        json!({"when":{"field":"zone","eq":"missing"},"forbid":true}),
        json!({"when":{"field":"lit","eq":"yes","missing":true},"forbid":true}),
        json!({"when":{"field":"toll","eq":"yes"},"forbid":true,"delay_ms":10}),
        json!({"when":{"field":"unknown","eq":"yes"},"delay_ms":1}),
        json!({"when":{"field":"way","eq":10},"penalty_ms":-1}),
        json!({"when":{"field":"way","eq":10},"speed_factor":2}),
    ] {
        req["profile"] = json!({"schema":1,"base":"car","rules":[rule]});
        assert_eq!(f.query(&req)["error"]["code"], "invalid_request", "{req}");
    }
    req["profile"] = json!({"schema":1,"base":"walk"});
    assert_eq!(f.query(&req)["error"]["code"], "invalid_request");
    req["profile"] = json!({"schema":1,"base":"car","zones":{"z":[[0,0],[1,1],[0,1],[1,0]]},
        "rules":[{"when":{"field":"zone","eq":"z"},"forbid":true}]});
    assert_eq!(f.query(&req)["error"]["code"], "invalid_request");
    req["profile"] = Value::Null;
    req["context"] = json!({"instant":"2026-01-04T08:45:00Z","timezone":"Unknown"});
    assert_eq!(f.query(&req)["error"]["code"], "invalid_request");
}

#[test]
fn flags_and_inline_profiles_share_semantics_and_protect_inputs() {
    let f = Fixture::new();
    let dir = f.0.path();
    let path = dir.join("bike.json");
    let ctx = dir.join("context.json");
    let profile = json!({"schema":1,"base":"bike","rules":[
        {"when":{"field":"way","eq":10},"penalty_ms":500}]});
    let context = json!({"wet":false});
    let original = serde_json::to_vec(&profile).unwrap();
    fs::write(&path, &original).unwrap();
    fs::write(&ctx, serde_json::to_vec(&context).unwrap()).unwrap();
    let mut req = trip(0., 3.);
    req["profile"] = profile;
    req["mode"] = json!("bike");
    req["context"] = context;
    req["explain"] = json!(true);
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_reroute"));
    cmd.current_dir(dir).args([
        "route",
        "graph.rr",
        "--from",
        "0,0",
        "--to",
        "0.003,0",
        "--radius-m",
        "1",
        "--profile",
        "bike.json",
        "--context",
        "context.json",
        "--explain",
    ]);
    let reply = cmd.output().unwrap();
    assert!(reply.status.success());
    assert_eq!(
        serde_json::from_slice::<Value>(&reply.stdout).unwrap(),
        f.query(&req)
    );
    let failure = cmd.args(["-o", "bike.json"]).output().unwrap();
    assert!(!failure.status.success());
    assert_eq!(
        serde_json::from_slice::<Value>(&failure.stdout).unwrap()["error"]["code"],
        "output_error"
    );
    assert_eq!(fs::read(path).unwrap(), original);
}

#[test]
fn push_obeys_profile_bans_for_search_and_snaps() {
    let f = Fixture::new();
    let mut req = trip(240., 243.);
    req["mode"] = json!("bike");
    req["profile"] = json!({"schema":1,"base":"bike","push":{},"rules":[
        {"when":{"field":"highway","eq":"footway"},"forbid":true}
    ]});
    assert_eq!(ways(&f.query(&req)), [240, 243, 242]);
    req["locations"][1] = json!([0.2415, 0]);
    assert_eq!(f.query(&req)["error"]["code"], "no_destination_snap");
}

#[test]
fn inserting_a_waypoint_does_not_change_departure_access() {
    let f = Fixture::new();
    let mut req = trip(110., 111.);
    // Way 110 closes at 17:00, while the car is already on it.
    req["depart_at"] = json!("2026-12-16T16:59:55Z");
    req["context"] = json!({"timezone":"UTC"});
    let direct = f.query(&req);
    assert_eq!(ways(&direct), [110]);
    req["locations"] = json!([[0.11, 0], [0.1105, 0], [0.111, 0]]);
    let via = f.query(&req);
    assert_eq!(ways(&via), [110, 110]);
    assert_eq!(via["arrive_at"], direct["arrive_at"]);
}

#[test]
fn interior_waypoints_divide_one_traversal_without_repeating_entry_costs() {
    let f = Fixture::new();
    let mut req = trip(240., 243.);
    req["mode"] = json!("bike");
    req["steps"] = json!(true);
    req["lanes"] = json!(true);
    req["explain"] = json!(true);
    req["profile"] = json!({"schema":1,"base":"bike","push":{},"rules":[
        {"when":{"field":"way","eq":241},"delay_ms":910,"penalty_ms":23,"speed_cap_kph":3}
    ]});
    let direct = f.query(&req);
    assert_eq!(ways(&direct), [240, 241, 242]);
    let e = &direct["trace"][1]["explanation"];
    assert_eq!(e["delay_ms"], 910);
    assert_eq!(e["penalty_ms"], 15_023);
    assert_eq!(e["speed_kph"], 3.0);
    req["locations"] = json!([[0.24, 0], [0.2412, 0], [0.2412, 0], [0.2417, 0], [0.243, 0]]);
    let split = f.query(&req);
    assert_eq!(ways(&split), [240, 241, 241, 241, 242]);
    for field in ["weight", "duration_ms", "distance_mm"] {
        assert_eq!(direct[field], split[field], "{field}");
    }
    assert_eq!(split["legs"][1]["duration_ms"], 0);
    for i in [2, 3] {
        assert_eq!(split["trace"][i]["explanation"]["penalty_ms"], 0);
        assert_eq!(split["trace"][i]["explanation"]["delay_ms"], 0);
    }
}

#[test]
fn vias_continue_in_the_arrival_direction_until_a_legal_turn_back() {
    let f = Fixture::new();
    let mut back = trip(70.1, 70.1);
    back["explain"] = json!(true);
    back["steps"] = json!(true);
    back["locations"] = json!([[0.0701, 0], [0.0705, 0], [0.0705, 0], [0.0701, 0]]);
    let route = f.query(&back);
    // The repeated via retains the eastbound approach. Relation 104 forbids
    // reversing at node 71, so the first legal U-turn is at node 72.
    assert_eq!(route["legs"][1]["distance_mm"], 0);
    assert_eq!(route["trace"][1]["reverse"], false);
    let points = route["geometry"]["coordinates"].as_array().unwrap();
    assert!(points.contains(&json!([0.072, 0.0])));
    let turn = &route["trace"][3]["explanation"];
    assert_eq!(turn["turn"], "uturn");
    assert_eq!(turn["penalty_ms"], 20_000);

    // A dead end leaves no forward option. Only the direction preference
    // may be relaxed, so a profile can still make the return impossible.
    back["locations"] = json!([[0.0701, 0], [0.070, 0], [0.0701, 0]]);
    let returned = f.query(&back);
    assert_eq!(returned["trace"][1]["explanation"]["turn"], "uturn");
    back["profile"] = json!({"schema":1,"base":"car","rules":[
        {"when":{"field":"turn","eq":"uturn"},"forbid":true}
    ]});
    assert_eq!(f.query(&back)["error"]["code"], "no_path");
    back["locations"] = json!([[0.0701, 0], [0.0705, 0], [0.0701, 0]]);
    assert_eq!(f.query(&back)["error"]["code"], "no_path");
}
