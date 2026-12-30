use reroute_osm::{
    Changes, Index, Keys,
    Kind::{Node, Relation, Way},
    Object, RULES, Snapshot, rules,
};
use std::{fs, path::Path};
const FIXTURE: &str = "../reroute-cli/tests/fixtures/streets.osm.pbf";

#[test]
fn reverse_membership_matches_every_full_scan_edge() {
    let pbf = Path::new(FIXTURE);
    let dir = tempfile::tempdir().unwrap();
    let mut expected = std::collections::BTreeMap::<_, Keys>::new();
    osmpbf::ElementReader::from_path(pbf)
        .unwrap()
        .for_each(|e| match e {
            osmpbf::Element::Way(w) => {
                for n in w.refs() {
                    expected.entry((Node, n)).or_default().insert((Way, w.id()));
                }
            }
            osmpbf::Element::Relation(r) => {
                for m in r.members() {
                    let k = match m.member_type {
                        osmpbf::RelMemberType::Node => Node,
                        osmpbf::RelMemberType::Way => Way,
                        osmpbf::RelMemberType::Relation => Relation,
                    };
                    expected
                        .entry((k, m.member_id))
                        .or_default()
                        .insert((Relation, r.id()));
                }
            }
            _ => (),
        })
        .unwrap();
    for group in [1, 16] {
        let file = dir.path().join(format!("{group}.idx"));
        let other = file.with_extension("other");
        Index::build(pbf, &file, 1024, group, RULES, rules).unwrap();
        Index::build(pbf, &other, 1 << 20, group, RULES, rules).unwrap();
        assert_eq!(fs::read(&file).unwrap(), fs::read(other).unwrap());
        let mut index = Index::open(pbf, &file).unwrap();
        index.verify().unwrap();
        for (&key, parents) in &expected {
            assert_eq!(&index.parents(&Keys::from([key])).unwrap(), parents);
        }
        let mut changes = Changes::default();
        changes.ways.insert(10, None);
        changes.ways.insert(
            11,
            Some(Object {
                refs: vec![1, 3],
                ..Object::default()
            }),
        );
        for (id, child) in [(2000, 2001), (2001, 2000)] {
            changes.relations.insert(
                id,
                Some(Object {
                    members: vec![
                        (String::new(), "relation".into(), child),
                        (String::new(), "way".into(), 11),
                    ],
                    ..Object::default()
                }),
            );
        }
        let mut snapshot = Snapshot {
            index: &mut index,
            changes: &changes,
        };
        assert!(
            snapshot
                .parents(&Keys::from([(Node, 2)]))
                .unwrap()
                .is_empty()
        );
        let all = snapshot.ancestors(&Keys::from([(Node, 1)]), 1000).unwrap();
        assert!(
            all.contains(&(Relation, 2000))
                && all.contains(&(Relation, 2001))
                && !all.contains(&(Way, 10))
        );
        let found = snapshot
            .objects(&Keys::from([
                (Way, 10),
                (Way, 11),
                (Node, 101),
                (Relation, 101),
            ]))
            .unwrap();
        assert_eq!(found.len(), 3);
        assert_eq!(found[&(Way, 11)].refs, [1, 3]);
    }
}

#[test]
fn invalid_index_and_changed_source_fail_closed() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("base");
    fs::copy(FIXTURE, &source).unwrap();
    let file = dir.path().join("index");
    Index::build(&source, &file, 1024, 1, RULES, rules).unwrap();
    let mut index = Index::open(&source, &file).unwrap();
    assert!(index.context("unknown").is_err());
    let mut bytes = fs::read(&file).unwrap();
    bytes[0] ^= 1;
    fs::write(&file, bytes).unwrap();
    assert!(index.verify().is_err());
    fs::write(&source, b"bad").unwrap();
    assert!(Index::open(&source, &file).is_err());
}

#[test]
fn shared_runs_keep_old_snapshots_and_reject_bad_publications() {
    use reroute_osm::Store;
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    let pbf = Path::new(FIXTURE);
    let path = dir.join("index");
    Index::build(pbf, &path, 1024, 1, RULES, rules).unwrap();
    let index = Index::open(pbf, &path).unwrap();
    Store::init(dir, &index, "local".into(), 10).unwrap();
    let edit = dir.join("edit.osc");
    Store::checkpoint(dir, "tiles".into(), Some(10)).unwrap();
    let mut pinned = None;
    for n in 11..=20 {
        fs::write(&edit,format!(r#"<osmChange version="0.6"><modify><node id="3" lat="{n}" lon="1"/></modify></osmChange>"#)).unwrap();
        assert!(Store::apply(dir, "other", n, &edit).is_err());
        assert!(Store::apply(dir, "local", n + 1, &edit).is_err());
        assert!(Store::apply(dir, "local", n - 1, &edit).is_err());
        if n > 11 {
            assert!(Store::apply(dir, "local", n, &edit).is_err());
            Store::checkpoint(dir, "tiles".into(), Some(n - 1)).unwrap();
        }
        assert!(Store::apply_limited(dir, "local", n, &edit, 1).is_err());
        assert_eq!(Store::status(dir).unwrap().current.sequence, n - 1);
        let next = Store::apply(dir, "local", n, &edit).unwrap();
        Store::apply(dir, "local", n, &edit).unwrap();
        let prior = Store::before(
            dir,
            index.source(),
            "local",
            n,
            next.current.digest.as_ref().unwrap(),
        )
        .unwrap();
        if n > 11 {
            assert_eq!(
                prior.nodes[&3].as_ref().unwrap().lat,
                (n as i32 - 1) * 10_000_000
            );
        }
        let current = Store::snapshot(dir, &index, n).unwrap();
        if n == 11 {
            pinned = Some(current);
        }
    }
    assert_eq!(pinned.unwrap().nodes[&3].as_ref().unwrap().lat, 110_000_000);
    assert!(Store::snapshot(dir, &index, 18).is_err());
    Store::checkpoint(dir, "tiles".into(), None).unwrap();
    fs::write(&edit, "broken").unwrap();
    assert!(Store::apply(dir, "local", 21, &edit).is_err());
    assert_eq!(Store::status(dir).unwrap().current.sequence, 20);
    let files = fs::read_dir(dir)
        .unwrap()
        .filter_map(Result::ok)
        .filter(|e| e.file_name().to_string_lossy().starts_with("run-"))
        .collect::<Vec<_>>();
    assert_eq!(files.len(), 3);
    for file in files {
        fs::write(file.path(), "damaged").unwrap();
    }
    assert!(Store::snapshot(dir, &index, 20).is_err());
}

#[test]
fn consecutive_minutes_publish_one_replayable_revision() -> anyhow::Result<()> {
    use flate2::{Compression, write::GzEncoder};
    use reroute_osm::Store;
    use std::io::Write;
    let temp = tempfile::tempdir()?;
    let dir = temp.path();
    let pbf = Path::new(FIXTURE);
    let path = dir.join("index");
    Index::build(pbf, &path, 1024, 1, RULES, rules)?;
    let index = Index::open(pbf, &path)?;
    Store::init(dir, &index, "local".into(), 100)?;
    Store::checkpoint(dir, "tiles".into(), Some(100))?;
    let single = dir.join("sequential");
    Store::init(&single, &index, "local".into(), 100)?;
    let mut files = Vec::new();
    for n in 1..=15 {
        let file = dir.join(format!("{n}.osc"));
        let edit = format!(
            r#"<osmChange version="0.6"><modify><node id="3" lat="{n}" lon="1" version="{n}"/></modify><delete><way id="{n}"/></delete></osmChange>"#
        );
        if n % 2 == 0 {
            let mut gzip = GzEncoder::new(fs::File::create(&file)?, Compression::fast());
            gzip.write_all(edit.as_bytes())?;
            gzip.finish()?;
        } else {
            fs::write(&file, edit)?;
        }
        Store::apply(&single, "local", 100 + n, &file)?;
        files.push(file);
    }

    let apply =
        |files: &[std::path::PathBuf]| Store::apply_batch(dir, "local", 115, files, u64::MAX);
    assert!(apply(&files[1..]).is_err());
    assert!(Store::apply_batch(dir, "local", 115, &files, 1).is_err());
    files.swap(0, 1);
    assert!(apply(&files).is_err()); // Stale version across documents.
    files.swap(0, 1);
    let last = fs::read(&files[14])?;
    fs::write(&files[14], b"<osmChange")?;
    assert!(apply(&files).is_err());
    assert_eq!(Store::status(dir)?.current.sequence, 100);
    fs::write(&files[14], last)?;

    let result = apply(&files)?;
    assert_eq!(result.previous.unwrap().sequence, 100);
    assert_eq!(result.current.sequence, 115);
    assert_eq!(Store::snapshot(dir, &index, 100)?, Changes::default());
    assert!(Store::snapshot(dir, &index, 114).is_err());
    assert_eq!(
        Store::snapshot(dir, &index, 115)?,
        Store::snapshot(&single, &index, 115)?
    );
    let digest = result.current.digest.unwrap();
    let readers = |start| Store::batch_readers(dir, index.source(), "local", start, 115, &digest);
    readers(100)?;
    assert!(readers(114).is_err());
    assert_eq!(apply(&files)?.current.digest.unwrap(), digest);
    files.swap(0, 1);
    assert!(apply(&files).is_err()); // Reordering an already applied batch changes its identity.
    assert!(Store::apply(dir, "local", 116, &files[0]).is_err()); // Tiles still at 100.
    Ok(())
}

#[test]
fn deleted_geometry_still_reports_old_coverage_and_parents() {
    let dir = tempfile::tempdir().unwrap();
    let pbf = Path::new(FIXTURE);
    let path = dir.path().join("idx");
    Index::build(pbf, &path, 1024, 1, RULES, rules).unwrap();
    let mut index = Index::open(pbf, &path).unwrap();
    let mut after = Changes::default();
    after.ways.insert(11, None);
    after.relations.insert(101, None);
    let edited = Keys::from([(Way, 11)]);
    let before = Changes::default();
    let impact = index.impact(&before, &after, &edited, 100, &[]).unwrap();
    assert!(impact.affected.contains(&(Relation, 101)));
    assert!(impact.before.objects.iter().any(|(k, _)| *k == (Node, 2)));
    assert!(impact.after.absent.contains(&(Way, 11)));
    let filtered = index
        .impact(&before, &after, &edited, 100, &["multipolygon".into()])
        .unwrap();
    assert_eq!(filtered.affected, impact.affected);
    assert!(filtered.before.objects.len() < impact.before.objects.len());
    assert!(index.impact(&before, &after, &edited, 1, &[]).is_err());
}

#[test]
fn changes_preserve_precise_coordinates_and_reject_stale_replacements() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("batch.osc");
    let node = r#"<node id="90" version="3" lat="-12.123456789" lon="4.123456789"/>"#;
    fs::write(
        &file,
        format!(r#"<osmChange version="0.6"><modify>{node}</modify></osmChange>"#),
    )
    .unwrap();
    let changes = Changes::read(&file).unwrap();
    let record = changes.nodes[&90].as_ref().unwrap();
    assert_eq!(
        record.precise_lat_lon,
        Some([-12_123_456_789, 4_123_456_789])
    );
    assert_eq!(record.version, Some(3));
    fs::write(
        &file,
        format!(r#"<osmChange version="0.6"><modify>{node}{node}</modify></osmChange>"#),
    )
    .unwrap();
    assert!(Changes::read(&file).is_err());
}

#[test]
fn packed_source_survives_removal_of_the_pbf_and_detects_damage() {
    let dir = tempfile::tempdir().unwrap();
    let pbf = dir.path().join("base.pbf");
    fs::copy(FIXTURE, &pbf).unwrap();
    let path = dir.path().join("base.idx");
    let objects = dir.path().join("base.objects");
    Index::build(&pbf, &path, 1024, 16, RULES, rules).unwrap();
    let mut original = Index::open(&pbf, &path).unwrap();
    let keys: Keys = [Node, Way, Relation]
        .into_iter()
        .flat_map(|kind| (1..=1000).map(move |id| (kind, id)))
        .collect();
    let expected = original.objects(&keys).unwrap();
    let parents = original.parents(&keys).unwrap();
    let bounds = reroute_osm::pbf::header_bounds(&pbf).unwrap();
    drop(original);
    Index::pack_objects(&pbf, &path, &objects).unwrap();
    assert!(Index::pack_objects(&pbf, &path, &objects).is_err());
    let wrong = dir.path().join("wrong.idx");
    Index::build(
        &Path::new(FIXTURE).with_file_name("updated.osm.pbf"),
        &wrong,
        1024,
        16,
        RULES,
        rules,
    )
    .unwrap();
    assert!(Index::open(&objects, &wrong).is_err());
    fs::remove_file(pbf).unwrap();
    let mut packed = Index::open(&objects, &path).unwrap();
    assert!(packed.packed());
    assert_eq!(packed.packed_bounds(), bounds);
    packed.verify().unwrap();
    assert_eq!(packed.objects(&keys).unwrap(), expected);
    assert_eq!(packed.parents(&keys).unwrap(), parents);
    let mut bytes = fs::read(&objects).unwrap();
    bytes[8] ^= 1;
    fs::write(&objects, &bytes).unwrap();
    assert!(packed.verify().is_err());
    assert!(packed.objects(&keys).is_err());
    let last = bytes.len() - 1;
    bytes[last] ^= 1;
    fs::write(&objects, bytes).unwrap();
    assert!(Index::open(&objects, &path).is_err());
}

#[test]
fn compact_preserves_tombstones_checkpoints_and_rollback() {
    use reroute_osm::Store;
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    let base = dir.join("source");
    let edit = dir.join("changes.osc");
    Index::ingest(Path::new(FIXTURE), &base, 1024, 16).unwrap();
    assert!(Index::ingest(Path::new(FIXTURE), &base, 1024, 16).is_err());
    let index = Index::bundle(&base).unwrap();
    Store::init(dir, &index, "local".into(), 0).unwrap();
    let mut expected = Changes::default();
    let mut previous = Changes::default();
    for (i, body) in [
        r#"<modify><node id="3" lat="1" lon="2"/><way id="5"><nd ref="3"/><nd ref="7"/></way></modify>"#,
        r#"<delete><way id="5"/><relation id="3"/></delete>"#,
        r#"<delete><node id="3"/></delete><modify><way id="5"><nd ref="4"/><nd ref="7"/></way></modify>"#,
    ]
    .iter()
    .enumerate()
    {
        fs::write(
            &edit,
            format!("<osmChange version=\"0.6\">{body}</osmChange>"),
        )
        .unwrap();
        previous = expected.clone();
        expected.merge(Changes::read(&edit).unwrap());
        Store::apply(dir, "local", i as u64 + 1, &edit).unwrap();
    }
    let pinned = Store::reader(dir, &index, 3).unwrap();
    let older = Store::reader(dir, &index, 2).unwrap();
    assert_eq!(
        pinned.differences(&older).unwrap(),
        Keys::from([(Node, 3), (Way, 5)])
    );
    Store::checkpoint(dir, "tiles".into(), Some(2)).unwrap();
    let manifest = dir.join("source.json");
    let before = fs::read(&manifest).unwrap();
    assert!(Store::compact(dir, 1).is_err());
    assert_eq!(before, fs::read(&manifest).unwrap());
    let result = Store::compact(dir, u64::MAX).unwrap();
    assert_eq!(result.consumers["tiles"], 2);
    assert_eq!(
        serde_json::to_value(result).unwrap()["current"]["runs"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(Store::snapshot(dir, &index, 2).unwrap(), previous);
    assert_eq!(Store::snapshot(dir, &index, 3).unwrap(), expected);
    assert_eq!(Store::edit(dir, &index, &edit).unwrap().0, previous);
    Store::apply(dir, "local", 3, &edit).unwrap();
    Store::compact(dir, u64::MAX).unwrap();
    assert!(Store::apply(dir, "local", 4, &edit).is_err());
    Store::checkpoint(dir, "tiles".into(), Some(3)).unwrap();
    Store::apply(dir, "local", 4, &edit).unwrap();
    assert_eq!(Store::snapshot(dir, &index, 4).unwrap(), expected);
    // The pinned runs survive both compaction and retirement from the manifest.
    assert!(Store::reader(dir, &index, 2).is_err());
    for (reader, reference) in [(&older, &previous), (&pinned, &expected)] {
        assert_eq!(
            reader.fingerprint(index.source()).unwrap(),
            reference.fingerprint(index.source()).unwrap()
        );
        assert!(reader.differences(reference).unwrap().is_empty());
        assert!(reader.differences(reader).unwrap().is_empty());
    }
}

#[test]
fn legacy_overlay_is_readable_before_and_after_compaction() {
    use reroute_osm::Store;
    use sha2::{Digest, Sha256};
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    let base = dir.join("base");
    Index::ingest(Path::new(FIXTURE), &base, 1024, 16).unwrap();
    let index = Index::bundle(&base).unwrap();
    let mut changes = Changes::default();
    changes.nodes.insert(1, None);
    changes.ways.insert(
        1,
        Some(Object {
            refs: vec![2, 3],
            ..Object::default()
        }),
    );
    let mut compressed = Vec::new();
    changes.save(&mut compressed).unwrap();
    let checksum = format!("{:x}", Sha256::digest(&compressed));
    fs::write(dir.join(format!("run-{checksum}.gz")), compressed).unwrap();
    let manifest = serde_json::json!({
        "version":1,"base":index.source(),"source":"fixture",
        "current":{"sequence":9,"digest":null,"runs":[{"checksum":checksum,"level":0}]},
        "previous":null
    });
    fs::write(
        dir.join("source.json"),
        serde_json::to_vec(&manifest).unwrap(),
    )
    .unwrap();
    assert_eq!(Store::snapshot(dir, &index, 9).unwrap(), changes);
    Store::compact(dir, u64::MAX).unwrap();
    assert_eq!(Store::snapshot(dir, &index, 9).unwrap(), changes);
    assert!(!dir.join(format!("run-{checksum}.gz")).exists());
}

#[test]
fn archived_records_preserve_tombstones_and_read_legacy_maps() {
    use reroute_osm::Reader;
    let mut changes = Changes::default();
    changes.nodes.insert(1, Some(Object::default()));
    changes.ways.insert(42, None);
    changes.relations.insert(42, Some(Object::default()));
    for legacy in [true, false] {
        let mut file = tempfile::tempfile().unwrap();
        if legacy {
            changes.save(&mut file).unwrap();
        } else {
            Reader::save(&changes, &mut file).unwrap();
        }
        let reader = Reader::from_records(file).unwrap();
        assert!(reader.differences(&changes).unwrap().is_empty());
        let mut next = changes.clone();
        next.ways.clear();
        next.relations.insert(41, None);
        assert_eq!(
            reader.differences(&next).unwrap(),
            Keys::from([(Way, 42), (Relation, 41)])
        );
    }
}

#[test]
fn selective_reads_verify_the_directory_and_only_the_pages_they_use() {
    use reroute_osm::{Overlay, Store};
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    let source = dir.join("base");
    Index::ingest(Path::new(FIXTURE), &source, 1024, 16).unwrap();
    let index = Index::bundle(&source).unwrap();
    Store::init(dir, &index, "local".into(), 0).unwrap();
    let edit = dir.join("edit.osc");
    fs::write(
        &edit,
        r#"<osmChange version="0.6"><delete><node id="3"/><way id="10"/></delete></osmChange>"#,
    )
    .unwrap();
    Store::apply(dir, "local", 1, &edit).unwrap();
    let find = |prefix: &str| {
        fs::read_dir(dir)
            .unwrap()
            .flatten()
            .find(|e| e.file_name().to_string_lossy().starts_with(prefix))
            .unwrap()
            .path()
    };
    let run = find("run-");
    let mut bytes = fs::read(&run).unwrap();
    *bytes.last_mut().unwrap() ^= 1;
    fs::write(run, bytes).unwrap();
    let reader = Store::reader(dir, &index, 1).unwrap();
    let select = |key| reader.select(&mut Keys::from([key]), &mut |_, _| unreachable!());
    select((Node, 3)).unwrap();
    assert!(select((Way, 10)).is_err());
    assert!(Store::compact(dir, u64::MAX).is_err());
    fs::write(find("reroute-pages-"), "damaged").unwrap();
    assert!(Store::reader(dir, &index, 1).is_err());
}

#[test]
fn parent_ways_filter_grouped_candidates_and_apply_the_requested_overlay() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("packed");
    Index::ingest(Path::new(FIXTURE), &source, 1024, 16).unwrap();
    let mut index = Index::bundle(&source).unwrap();
    let nodes = Keys::from([(Node, 1), (Node, 2), (Node, 3)]);
    let base = Changes::default();
    let mut changes = Changes::default();
    changes.ways.insert(10, None);
    changes.ways.insert(
        11,
        Some(Object {
            refs: vec![99],
            ..Object::default()
        }),
    );
    changes.ways.insert(
        500,
        Some(Object {
            refs: vec![2],
            ..Object::default()
        }),
    );
    changes.relations.insert(
        501,
        Some(Object {
            members: vec![("via".into(), "node".into(), 1)],
            ..Object::default()
        }),
    );
    for overlay in [&base, &changes, &base] {
        let mut view = Snapshot {
            index: &mut index,
            changes: overlay,
        };
        let all = view.parents(&nodes).unwrap();
        for exclude in [Keys::new(), Keys::from([(Way, 10), (Way, 500)])] {
            let expected: Keys = all
                .difference(&exclude)
                .copied()
                .filter(|k| k.0 == Way)
                .collect();
            assert_eq!(view.parent_ways(&nodes, &exclude).unwrap(), expected);
        }
        let ways = view.parent_ways(&nodes, &Keys::new()).unwrap();
        let objects = view.objects(&ways).unwrap();
        assert_eq!(objects.len(), ways.len());
        assert_eq!(objects.contains_key(&(Way, 500)), !overlay.ways.is_empty());
    }
}
