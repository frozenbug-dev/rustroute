//! Exercise the real CLI and read back the separate archives as a consumer would.
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::process::Command;

use reroute_tile_archive::{TileFormat, for_each_tile, summarize};
use reroute_tile_mlt::mlt_core::{Decoder, Parser, TileLayer, mvt};

const INPUT: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/layers.osm.pbf");

type Layers = BTreeMap<(u8, u32, u32, String), TileLayer>;

fn build(dir: &Path, name: &str, format: &str, flags: &[&str]) -> (BTreeSet<String>, Layers) {
    build_archive(dir, name, format, flags, "mbtiles")
}

fn build_archive(
    dir: &Path,
    name: &str,
    format: &str,
    flags: &[&str],
    extension: &str,
) -> (BTreeSet<String>, Layers) {
    let path = dir.join(format!("{name}.{extension}"));
    let out = Command::new(env!("CARGO_BIN_EXE_reroute"))
        .args(["tile", "build", "--osm", INPUT, "--format", format])
        .args(["--sort-budget", "1", "-o"])
        .arg(&path)
        .args(flags)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{name}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let summary = summarize(&path).unwrap();
    assert_eq!(
        summary.format,
        if format == "mvt" {
            TileFormat::Mvt
        } else {
            TileFormat::Mlt
        }
    );
    let z = if name == "base" { 14 } else { 15 };
    assert_eq!(summary.max_zoom, z);
    let names: BTreeSet<_> = summary.layers.into_iter().collect();
    let mut features = Layers::new();
    for_each_tile(&path, |encoding, coord, data| {
        let layers = match encoding {
            TileFormat::Mlt => Parser::default()
                .parse_layers(data)?
                .into_iter()
                .map(|layer| layer.into_tile(&mut Decoder::default()))
                .filter_map(Result::transpose)
                .collect::<Result<Vec<_>, _>>()?,
            TileFormat::Mvt => mvt::mvt_to_tile_layers(data)?,
        };
        for layer in layers {
            assert!(names.contains(layer.name()));
            let key = (coord.z, coord.x, coord.y, layer.name().to_owned());
            assert!(features.insert(key, layer).is_none());
        }
        Ok(())
    })
    .unwrap();
    (names, features)
}

#[test]
fn separate_mbtiles_keep_the_combined_layers() {
    for format in ["mlt", "mvt"] {
        let dir = tempfile::tempdir().unwrap();
        let run = |name, flags: &[&str]| build(dir.path(), name, format, flags);
        let (names, mut combined) = run("all", &["--streets", "--indoor"]);
        let (base, mut separate) = run("base", &[]);
        assert!(separate.values().any(|layer| layer.name() == "buildings"));
        // The default basemap ends at z14. A combined archive also renders base layers at z15.
        combined.retain(|(z, _, _, name), _| *z < 15 || !base.contains(name));
        let mut advertised = base;
        for (name, flag, expected) in [
            ("indoor", "--indoor-only", "indoor_points"),
            ("streets", "--streets-only", "street_parts"),
        ] {
            let (detail, layers) = run(name, &[flag]);
            assert!(advertised.is_disjoint(&detail));
            advertised.extend(detail);
            assert!(layers.keys().all(|(z, ..)| *z == 15));
            assert!(
                layers
                    .values()
                    .any(|l| l.name() == expected && l.feature_count() > 0)
            );
            separate.extend(layers);
        }
        assert_eq!(advertised, names);
        assert_eq!(separate, combined);
    }
}

#[test]
fn mbtiles_only_keeps_an_interrupted_build_on_request() {
    for keep in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("city.mbtiles");
        let work = dir.path().join("city.mbtiles.tmp");
        let part = dir.path().join("city.mbtiles.part");
        let mut command = Command::new(env!("CARGO_BIN_EXE_reroute"));
        command
            .env("RUST_LOG", "info")
            .args(["tile", "build", "--osm", INPUT, "--sort-budget", "1", "-o"])
            .arg(&path);
        if keep {
            command.arg("--keep-checkpoint");
        }

        // Block the archive writer after rendering, with the old archive still in place.
        std::fs::write(&path, b"old archive").unwrap();
        std::fs::create_dir(&part).unwrap();
        assert!(!command.output().unwrap().status.success());
        assert_eq!(std::fs::read(&path).unwrap(), b"old archive");
        assert_eq!(work.join("features/manifest").exists(), keep);
        std::fs::remove_dir(&part).unwrap();

        let retry = command.output().unwrap();
        let log = format!(
            "{}{}",
            String::from_utf8_lossy(&retry.stderr),
            String::from_utf8_lossy(&retry.stdout)
        );
        assert!(retry.status.success(), "{log}");
        assert_eq!(log.contains("resuming from the checkpoint"), keep, "{log}");
        assert_eq!(summarize(&path).unwrap().max_zoom, 14);
        assert!(!part.exists() && !work.exists());
    }
}

#[test]
fn fjall_rejects_an_unsupported_checkpoint() {
    let dir = tempfile::tempdir().unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_reroute"))
        .args([
            "tile",
            "build",
            "--osm",
            INPUT,
            "--store",
            "fjall",
            "--keep-checkpoint",
            "-o",
        ])
        .arg(dir.path().join("city.mbtiles"))
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("--keep-checkpoint requires --store spill")
    );
}

#[test]
fn wings_share_one_picker_across_the_tile_seam_and_keep_the_metro_separate() {
    use reroute_tile_mlt::mlt_core::PropValue;
    let dir = tempfile::tempdir().unwrap();
    for format in ["mvt", "mlt"] {
        let (names, layers) = build(dir.path(), format, format, &["--indoor-only"]);
        let (pm_names, pm_layers) =
            build_archive(dir.path(), format, format, &["--indoor-only"], "pmtiles");
        assert_eq!(names, pm_names);
        assert_eq!(layers, pm_layers);
        let (_, mut combined) =
            build_archive(dir.path(), "indoor-base", format, &["--indoor"], "pmtiles");
        combined.retain(|(_, _, _, name), _| name.starts_with("indoor_"));
        assert_eq!(combined, layers);
        assert!(names.contains("indoor_complexes"));
        assert!(!names.contains("indoor_buildings"));
        let mut wings = BTreeSet::new();
        let mut station = false;
        for ((_, x, _, _), layer) in &layers {
            let fields = layer.property_names();
            assert!(!fields.iter().any(|k| k == "building"));
            for feature in layer.features() {
                let get = |key: &str| {
                    fields
                        .iter()
                        .position(|k| k == key)
                        .map(|i| &feature.properties()[i])
                };
                let string = |key| match get(key) {
                    Some(PropValue::Str(Some(s))) => Some(s.as_str()),
                    _ => None,
                };
                if layer.name() == "indoor_complexes" {
                    match string("complex_id") {
                        Some("w10") => {
                            wings.insert(x);
                            assert_eq!(string("levels"), Some("-1;0;1;2.5"));
                            assert_eq!(get("default_level"), Some(&PropValue::F64(Some(0.))));
                            assert_eq!(get("underground"), Some(&PropValue::Bool(Some(false))));
                        }
                        Some("w60") => {
                            station = true;
                            assert_eq!(string("levels"), Some("-2"));
                            assert_eq!(get("underground"), Some(&PropValue::Bool(Some(true))));
                        }
                        id => panic!("unexpected complex {id:?}"),
                    }
                } else if string("source_id") == Some("n5") {
                    assert_eq!(string("complex_id"), None);
                } else if string("kind") == Some("platform") {
                    assert_eq!(string("complex_id"), Some("w60"));
                } else {
                    assert_eq!(string("complex_id"), Some("w10"));
                }
            }
        }
        assert_eq!(wings.len(), 2);
        assert!(station);
    }
}
