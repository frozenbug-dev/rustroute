use reroute_osm::{Index, Keys, Kind, Objects};
use std::{fs, path::Path};

fn varint(out: &mut Vec<u8>, mut n: u32) {
    while n >= 128 {
        out.push(n as u8 | 128);
        n >>= 7;
    }
    out.push(n as u8);
}

fn field(out: &mut Vec<u8>, tag: u8, data: &[u8]) {
    out.push(tag << 3 | 2);
    varint(out, data.len() as u32);
    out.extend_from_slice(data);
}

fn blob(out: &mut Vec<u8>, name: &[u8], raw: &[u8]) {
    let mut body = Vec::new();
    field(&mut body, 1, raw);
    let mut header = Vec::new();
    field(&mut header, 1, name);
    header.push(3 << 3);
    varint(&mut header, body.len() as u32);
    out.extend_from_slice(&(header.len() as u32).to_be_bytes());
    out.extend(header);
    out.extend(body);
}

const COUNT: u32 = 4096;

// Like the CLI fixtures, use raw protobuf blobs. A shared tag expands to
// over 1 MiB of object records within a single OSMData block.
fn fixture() -> Vec<u8> {
    let mut pbf = Vec::new();
    let mut header = Vec::new();
    field(&mut header, 4, b"OsmSchema-V0.6");
    blob(&mut pbf, b"OSMHeader", &header);
    let mut strings = Vec::new();
    field(&mut strings, 1, b"");
    field(&mut strings, 1, b"name");
    field(&mut strings, 1, &[b'x'; 192]);
    let mut nodes = Vec::new();
    let mut ways = Vec::new();
    for id in 1..=COUNT {
        let mut node = vec![1 << 3];
        varint(&mut node, 2 * id);
        field(&mut node, 2, &[1]);
        field(&mut node, 3, &[2]);
        node.push(8 << 3);
        varint(&mut node, 2 * id);
        node.push(9 << 3);
        varint(&mut node, 2 * id - 1);
        field(&mut nodes, 1, &node);
        if id > 1 {
            let mut way = vec![1 << 3];
            varint(&mut way, id);
            field(&mut way, 2, &[1]);
            field(&mut way, 3, &[2]);
            let mut refs = Vec::new();
            varint(&mut refs, 2 * id);
            refs.push(1); // The next node ID is one less.
            field(&mut way, 8, &refs);
            field(&mut ways, 3, &way);
        }
    }
    let mut data = Vec::new();
    field(&mut data, 1, &strings);
    field(&mut data, 2, &nodes);
    field(&mut data, 2, &ways);
    blob(&mut pbf, b"OSMData", &data);
    pbf
}

fn check_pages(source: &Path, index: &Path, expected: &Objects) -> anyhow::Result<()> {
    let mut packed = Index::open(source, index)?;
    packed.verify()?;
    let wanted = Keys::from([(Kind::Node, 1), (Kind::Way, i64::from(COUNT))]);
    let selected = packed.objects(&wanted)?;
    assert_eq!(selected.len(), wanted.len());
    for key in wanted {
        assert_eq!(selected[&key], expected[&key]);
    }
    assert!(packed.bytes_read > 0 && packed.bytes_read < fs::metadata(source)?.len() / 2);

    let mut rows = Vec::new();
    packed.scan_objects(
        &[Kind::Node, Kind::Way],
        |_, batch| Ok(batch),
        |batch| {
            rows.extend(batch);
            Ok(())
        },
    )?;
    assert!(rows.iter().map(|(key, obj)| (key, obj)).eq(expected));
    Ok(())
}

#[test]
fn large_blob_has_independently_readable_pages() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path();
    let pbf = path.join("single.osm.pbf");
    fs::write(&pbf, fixture())?;
    let base = path.join("base");
    let index = base.join("base.idx");
    let original = base.join("base.objects");
    let packed = path.join("packed");
    let repacked = path.join("repacked");
    Index::ingest(&pbf, &base, 1 << 20, 16)?;
    let keys = (1..=i64::from(COUNT))
        .flat_map(|id| [(Kind::Node, id), (Kind::Way, id)])
        .collect();
    let expected = Index::open(&pbf, &index)?.objects(&keys)?;
    assert_eq!(expected.len(), 2 * COUNT as usize - 1);
    Index::pack_objects(&pbf, &index, &packed)?;
    fs::remove_file(pbf)?;
    Index::pack_objects(&packed, &index, &repacked)?;
    for source in [&original, &packed, &repacked] {
        check_pages(source, &index, &expected)?;
    }

    let mut bytes = fs::read(&packed)?;
    bytes[8] ^= 1;
    fs::write(&packed, bytes)?;
    let mut damaged = Index::open(&packed, &index)?;
    let last = (Kind::Way, i64::from(COUNT));
    assert_eq!(
        damaged.objects(&Keys::from([last]))?[&last],
        expected[&last]
    );
    assert!(damaged.objects(&Keys::from([(Kind::Node, 1)])).is_err());
    assert!(damaged.verify().is_err());
    let bad = path.join("bad");
    assert!(Index::pack_objects(&packed, &index, &bad).is_err());
    assert!(!bad.exists());
    Ok(())
}
