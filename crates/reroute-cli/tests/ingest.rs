//! Both engines must be able to initialize after removing the original PBF.
use std::{fs, process::Command};

#[test]
fn one_import_serves_both_builds_and_a_retained_tile_revision() {
    let dir = tempfile::tempdir().unwrap();
    let path = |name: &str| dir.path().join(name);
    let run = |args: &[&str]| {
        let out = Command::new(env!("CARGO_BIN_EXE_reroute"))
            .current_dir(dir.path())
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{args:?} {}",
            String::from_utf8_lossy(&out.stderr)
        );
    };
    fs::copy(
        concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/fixtures/streets.osm.pbf"
        ),
        path("base.pbf"),
    )
    .unwrap();
    run(&["build", "base.pbf", "-o", "pbf.rr"]);
    run(&["tile", "build", "--osm", "base.pbf", "-o", "pbf.pmtiles"]);
    run(&["osm", "ingest", "base.pbf", "source"]);
    fs::remove_file(path("base.pbf")).unwrap();
    run(&["build", "source", "-o", "packed.rr"]);
    run(&["tile", "build", "--osm", "source", "-o", "packed.pmtiles"]);
    for ext in ["rr", "pmtiles"] {
        assert_eq!(
            fs::read(path(&format!("pbf.{ext}"))).unwrap(),
            fs::read(path(&format!("packed.{ext}"))).unwrap()
        );
    }
    run(&[
        "osm",
        "init",
        "source",
        "source/base.idx",
        "state",
        "--source",
        "fixture",
        "--sequence",
        "0",
    ]);
    let update = |seq: &str| {
        run(&[
            "tile",
            "update",
            "--osm",
            "source",
            "--index",
            "source/base.idx",
            "--bounds=-0.1,-0.1,0.1,0.1",
            "--source-store",
            "state",
            "--sequence",
            seq,
            "-o",
            "map.mbtiles",
        ]);
    };
    update("0");
    let old = fs::read(path("map.mbtiles")).unwrap();
    fs::write(
        path("edit.osc"),
        r#"<osmChange version="0.6"><delete><way id="15"/></delete></osmChange>"#,
    )
    .unwrap();
    run(&[
        "osm",
        "apply",
        "state",
        "edit.osc",
        "--source",
        "fixture",
        "--sequence",
        "1",
    ]);
    run(&["osm", "compact", "state"]);
    update("1");
    assert_ne!(old, fs::read(path("map.mbtiles")).unwrap());
    update("0");
}
