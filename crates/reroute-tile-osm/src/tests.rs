use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

use reroute_tile_core::lon_lat_to_world;

use super::*;

/// Reads the Monaco extract when present (`mise run data:monaco`).
#[test]
fn reads_monaco_when_available() {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../data/in/monaco.osm.pbf");
    if !path.exists() {
        return;
    }
    let progress = Progress::default();
    let pass1 = read_nodes_and_relations(
        &path,
        &progress,
        &NodeStoreKind::Sorted,
        Vec::new,
        |n, out: &mut Vec<i64>| out.push(n.id),
        |out| out,
        |tags| tags.contains(&("type", "multipolygon")),
    )
    .unwrap();
    let tagged: Vec<i64> = pass1.results.into_iter().flatten().collect();
    let store = pass1.nodes;
    let (done, total) = progress.get();
    assert!(total > 0 && done == total, "{done} of {total}");
    assert!(!pass1.relations.is_empty());
    assert!(store.len() > 10_000);
    assert_ne!(tagged, [] as [i64; 0]);
    let [min_lon, min_lat, max_lon, max_lat] = store.bounds().unwrap();
    // The header bbox is the extract's clip area; nodes of ways crossing it lie outside.
    let [h_min_lon, h_min_lat, h_max_lon, h_max_lat] = header_bounds(&path).unwrap().unwrap();
    assert!(h_min_lon > 7.0 && h_max_lon < 8.0 && h_min_lat > 43.0 && h_max_lat < 44.0);
    assert!(h_min_lon < h_max_lon && h_min_lat < h_max_lat);
    assert!(min_lon > 7.0 && max_lon < 8.0 && min_lat > 43.0 && max_lat < 44.0);

    let missing = AtomicUsize::new(0);
    let ways = read_ways(
        &path,
        &pass1.ways,
        Some(&store),
        &progress,
        Vec::new,
        |w, out: &mut Vec<i64>| {
            if let OsmGeometry::Way { refs } = w.geometry {
                missing.fetch_add(
                    refs.iter().filter(|r| store.get(**r).is_none()).count(),
                    Ordering::Relaxed,
                );
            }
            if !w.tags.is_empty() {
                out.push(w.id);
            }
        },
        |out| out.len(),
    )
    .unwrap();
    assert!(ways.iter().sum::<usize>() > 1_000);
    assert_eq!(missing.load(Ordering::Relaxed), 0);
}

#[test]
fn node_store_merges_unsorted_or_overlapping_chunks() {
    let chunk = |ids: &[i64]| NodeChunk {
        ids: ids.to_vec(),
        coords: ids.iter().map(|&i| [i as i32 * 10, 0]).collect(),
    };
    for chunks in [
        vec![chunk(&[5, 6]), chunk(&[1, 2, 3]), chunk(&[])],
        vec![chunk(&[3, 1]), chunk(&[2, 6, 5])],
        vec![chunk(&[1, 5]), chunk(&[2, 3, 6])],
    ] {
        let store = NodeStore::sorted(chunks, None);
        assert_eq!(store.len(), 5);
        for id in [1, 2, 3, 5, 6] {
            let p = store.get(id).unwrap();
            assert!((p[0] - lon_lat_to_world(id as f64 * 1e-6, 0.0)[0]).abs() < 1e-12);
        }
        for id in [0, 4, 7, -1] {
            assert!(store.get(id).is_none());
        }
    }
}

#[test]
fn dense_and_packed_stores_match_sorted_on_monaco() {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../data/in/monaco.osm.pbf");
    if !path.exists() {
        return;
    }
    let dir = std::env::temp_dir().join(format!("rustile-dense-{}", std::process::id()));
    let read = |kind: &NodeStoreKind| {
        read_nodes_and_relations(
            &path,
            &Progress::default(),
            kind,
            || (),
            |_, ()| {},
            |()| (),
            |_| false,
        )
        .unwrap()
    };
    let Pass1 {
        nodes: sorted,
        ways,
        ..
    } = read(&NodeStoreKind::Sorted);
    let dense = read(&NodeStoreKind::Dense(dir.clone())).nodes;
    let packed = read(&NodeStoreKind::Packed(dir.join("packed"))).nodes;
    assert_eq!(sorted.len(), dense.len());
    assert_eq!(sorted.len(), packed.len());
    assert_eq!(sorted.bounds(), dense.bounds());
    assert_eq!(sorted.bounds(), packed.bounds());
    let ids = read_ways(
        &path,
        &ways,
        Some(&packed),
        &Progress::default(),
        Vec::new,
        |w, out: &mut Vec<i64>| {
            if let OsmGeometry::Way { refs } = w.geometry {
                out.extend_from_slice(refs);
            }
        },
        |out| out,
    )
    .unwrap();
    let mut checked = 0;
    for id in ids.iter().flatten().copied().chain([0, 1, -5, i64::MAX]) {
        assert_eq!(sorted.get(id), dense.get(id), "node {id}");
        assert_eq!(sorted.get(id), packed.get(id), "node {id}");
        checked += 1;
    }
    assert!(checked > 10_000);
    drop(dense);
    drop(packed);
    assert!(!dir.join("nodes.bin").exists());
    assert!(!dir.join("packed/nodes.bin").exists());
    std::fs::remove_dir_all(&dir).unwrap();
}

/// A file whose second and fourth block of five have ways: the fixture's only block twice, with
/// blocks without elements around them.
fn five_blocks() -> Vec<u8> {
    let fixture = include_bytes!("../../reroute-cli/tests/fixtures/streets.osm.pbf");
    let data = fixture.windows(7).position(|w| w == b"OSMData").unwrap() - 6;
    let (header, data) = fixture.split_at(data);
    // Four bytes of blob: two of uncompressed data, an empty string table.
    let empty = b"\0\0\0\x0b\x0a\x07OSMData\x18\x04\x0a\x02\x0a\0";
    [header, empty, data, empty, data, empty].concat()
}

#[test]
fn a_pass_over_the_ways_reads_only_from_the_first_to_the_last() {
    let dir = std::env::temp_dir().join(format!("rustile-ways-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("five.osm.pbf");
    std::fs::write(&path, five_blocks()).unwrap();
    let pass1 = read_nodes_and_relations(
        &path,
        &Progress::default(),
        &NodeStoreKind::Sorted,
        || (),
        |_, ()| {},
        |()| (),
        |_| false,
    )
    .unwrap();
    assert_eq!(pass1.results.len(), 5);
    let progress = Progress::default();
    let mut blocks = read_ways(
        &path,
        &pass1.ways,
        Some(&pass1.nodes),
        &progress,
        || 0,
        |_, ways| *ways += 1,
        |ways| ways,
    )
    .unwrap();
    blocks.sort_unstable();
    assert_eq!(blocks, [0, 61, 61]);
    let (done, total) = progress.get();
    assert!(done == total && total < std::fs::metadata(&path).unwrap().len());

    let none = WayBlocks(None);
    let blocks = read_ways(&path, &none, None, &progress, || (), |_, ()| {}, |()| ());
    assert_eq!(blocks.unwrap(), []);
    std::fs::remove_dir_all(&dir).unwrap();
}
