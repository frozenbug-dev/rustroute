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
