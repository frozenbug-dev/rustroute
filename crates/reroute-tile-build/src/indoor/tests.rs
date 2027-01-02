use super::Item;
use super::resolve::{Audit, Resolved, resolve};
use super::spatial::scale;

fn shape(source: u64, kind: &str, x: f64, width: f64, levels: &[f64]) -> Item {
    let right = x + width;
    Item {
        source,
        kind: kind.into(),
        polygons: vec![vec![vec![
            [x, 0.],
            [right, 0.],
            [right, 20.],
            [x, 20.],
            [x, 0.],
        ]]],
        levels: levels.to_vec(),
        explicit: true,
        indoor: true,
        drawn_bytes: 1,
        ..Item::default()
    }
}

fn run(mut items: Vec<Item>, y: f64) -> Resolved {
    for item in &mut items {
        for p in item
            .point
            .iter_mut()
            .chain(&mut item.line)
            .chain(item.polygons.iter_mut().flatten().flatten())
        {
            *p = [0.5 + p[0] / scale(y), y + p[1] / scale(y)];
        }
    }
    resolve(&mut items, &mut Audit(None)).unwrap()
}

fn mall() -> Vec<Item> {
    vec![
        shape(1, "building", 0., 40., &[]),
        shape(5, "building", 80., 30., &[]),
        shape(9, "room", 2., 8., &[0., 1., 2.]),
        shape(13, "room", 85., 10., &[-1., 0., 1.]),
    ]
}

fn corridor(x: f64, end: f64, nodes: Vec<i64>) -> Item {
    Item {
        kind: "corridor".into(),
        source: nodes[0] as u64 + 100,
        levels: vec![1.],
        explicit: true,
        indoor: true,
        line: vec![[x, 10.], [end, 10.]],
        nodes,
        drawn_bytes: 1,
        ..Item::default()
    }
}

#[test]
fn shared_nodes_join_wings_but_crossings_do_not() {
    let mut items = mall();
    items.push(corridor(10., 60., vec![1, 2]));
    items.push(corridor(60., 100., vec![3, 4]));
    assert_eq!(run(items, 0.5).complexes.len(), 2);
    let mut items = mall();
    items.push(corridor(10., 60., vec![1, 2]));
    items.push(corridor(100., 60., vec![3, 2]));
    let result = run(items, 0.5);
    assert_eq!(result.complexes.len(), 1);
    let c = &result.complexes[0];
    assert_eq!(c.source, 1);
    assert_eq!(c.levels, [-1., 0., 1., 2.]);
    assert!((c.area_m2 - 1400.).abs() < 0.01);
    assert!((c.coverage - 360. / 1400.).abs() < 0.001);
    assert!(
        result.owners[2..]
            .iter()
            .all(|levels| levels.values().all(|id| *id == 1))
    );
}

#[test]
fn a_tunnel_and_a_single_lift_never_link_malls() {
    let mut items = mall();
    let mut tunnel = corridor(-1., 120., vec![1, 2]);
    tunnel.below = true;
    items.push(tunnel);
    items.push(Item {
        point: Some([10., 10.]),
        levels: vec![6.],
        drawn_bytes: 1,
        ..Item::default()
    });
    let result = run(items, 0.5);
    assert_eq!(result.complexes.len(), 2);
    assert!(result.owners[4].is_empty());
    assert!(!result.complexes[0].levels.contains(&6.));
}

#[test]
fn platform_under_building_keeps_its_own_floor_and_identity() {
    let mut items = mall();
    let mut platform = shape(17, "platform", 2., 18.8, &[-2.]);
    platform.names[0] = Some("Tapiola".into());
    items.push(platform);
    let result = run(items, 0.29);
    let c = result.complexes.iter().find(|c| c.source == 17).unwrap();
    assert!(c.underground);
    assert_eq!(c.levels, [-2.]);
    assert!((c.area_m2 - 376.).abs() < 0.02);
    assert_eq!(result.owners[4][&(-2f64).to_bits()], 17);
}

#[test]
fn a_directory_can_support_a_single_mezzanine_restaurant() {
    let mut items = vec![shape(1, "building", 0., 40., &[])];
    for i in 0..7 {
        let level = if i == 6 { 3.5 } else { f64::from(i / 3) };
        items.push(Item {
            source: 100 + i as u64,
            point: Some([5., 5.]),
            levels: vec![level],
            destination: Some(format!("Shop {i}")),
            drawn_bytes: 1,
            ..Item::default()
        });
    }
    let result = run(items, 0.3);
    assert_eq!(result.complexes[0].levels, [0., 1., 3.5]);
    assert!(!result.complexes[0].detailed);
}

#[test]
fn coverage_counts_overlapping_levels_once_and_respects_courtyards() {
    let mut shell = shape(1, "building", 0., 50., &[]);
    shell.polygons[0].push(vec![[5., 5.], [15., 5.], [15., 15.], [5., 15.], [5., 5.]]);
    let room = shape(5, "room", 20., 10., &[2.6, 2.8, 2.9]);
    let shop = Item {
        point: Some([10., 10.]),
        levels: vec![4.],
        destination: Some("Outside".into()),
        drawn_bytes: 1,
        ..Item::default()
    };
    let result = run(vec![shell, room, shop], 0.5);
    let c = &result.complexes[0];
    assert_eq!(c.levels, [2.6, 2.8, 2.9]);
    assert!((c.coverage - 200. / 900.).abs() < 0.001);
    assert!(result.owners[2].is_empty());
}

#[test]
fn physical_area_threshold_is_latitude_independent() {
    for y in [0.29, 0.36, 0.5] {
        for (width, count) in [(19.9, 0), (20., 1), (20.1, 1)] {
            let result = run(vec![shape(1, "room", 0., width, &[0.])], y);
            assert_eq!(result.complexes.len(), count);
        }
    }
}

#[test]
fn disconnected_corridors_and_repeated_places_cannot_create_a_venue() {
    let shops = || {
        (0..3).map(|i| Item {
            source: 200 + i,
            point: Some([10., 10.]),
            levels: vec![0., 1.],
            destination: Some(format!("Shop {i}")),
            drawn_bytes: 1,
            ..Item::default()
        })
    };
    for (node, count) in [(2, 1), (3, 0)] {
        let mut items = vec![
            shape(1, "building", 0., 50., &[]),
            corridor(1., 13., vec![1, 2]),
            corridor(13., 25., vec![node, 4]),
        ];
        items.extend(shops());
        assert_eq!(run(items, 0.5).complexes.len(), count);
    }
}

#[test]
fn floor_outlines_and_sparse_rooms_do_not_count_as_full_coverage() {
    for (width, count) in [(1.99, 0), (2., 1), (2.01, 1)] {
        let result = run(
            vec![
                shape(1, "building", 0., 40., &[]),
                shape(5, "level", 0., 40., &[0.]),
                shape(9, "room", 1., width, &[1.]),
            ],
            0.29,
        );
        assert_eq!(result.complexes.len(), count);
        if count > 0 {
            assert_eq!(result.complexes[0].levels, [1.]);
        }
    }
}

#[test]
fn one_source_can_have_two_owners_on_different_levels() {
    let mut items = mall();
    items.push(shape(17, "platform", 2., 25., &[-2.]));
    items.push(Item {
        source: 20,
        point: Some([10., 10.]),
        levels: vec![-2., 1.],
        drawn_bytes: 1,
        ..Item::default()
    });
    let result = run(items, 0.29);
    assert_eq!(result.owners[5][&(-2f64).to_bits()], 17);
    assert_eq!(result.owners[5][&1f64.to_bits()], 1);
}

#[test]
fn a_quarter_surface_coverage_opens_on_the_default_floor() {
    for (width, underground) in [(9.96, true), (10., false), (10.04, false)] {
        let mut station = shape(1, "area", 0., 40., &[0.]);
        station.below = true;
        let hall = shape(5, "area", 0., width, &[0.]);
        let result = run(vec![station, hall], 0.29);
        assert_eq!(result.complexes.len(), 1);
        assert_eq!(result.complexes[0].underground, underground);
    }
}

#[test]
fn a_weak_wing_attaches_once_and_cannot_bridge_two_venues() {
    let mut items = mall();
    items.push(shape(17, "building", 50., 20., &[]));
    items.push(shape(21, "room", 52., 0.5, &[1.]));
    items.push(corridor(10., 55., vec![1, 2]));
    let result = run(items, 0.5);
    assert_eq!(result.complexes.len(), 2);
    assert_eq!(result.owners[5][&1f64.to_bits()], 1);

    let mut items = mall();
    items.push(shape(17, "building", 50., 20., &[]));
    items.push(shape(21, "room", 52., 0.5, &[1.]));
    items.push(corridor(10., 55., vec![1, 2]));
    items.push(corridor(60., 100., vec![3, 4]));
    let result = run(items, 0.5);
    assert_eq!(result.complexes.len(), 2);
    assert!(result.owners[5].is_empty());
}

#[test]
fn truncated_indoor_pieces_fail_instead_of_silently_losing_ownership() {
    use reroute_tile_sort::{Backend, FeatureStore};
    let dir = std::env::temp_dir().join(format!("indoor-truncated-{}", std::process::id()));
    let store = FeatureStore::create(&dir, Backend::Spill { budget: 1 << 20 }).unwrap();
    let mut record = vec![0; 16];
    record.extend(5u32.to_le_bytes());
    for bytes in [&record[..19], &record[..]] {
        assert!(super::replay(bytes, &super::BTreeMap::new(), &mut store.writer()).is_err());
    }
    store.remove();
}

#[test]
fn long_evidence_uses_the_whole_bounds_even_for_giant_outlines() {
    use super::{Bounds, Groups, Record};
    let bounds = |points: &[[f64; 2]]| Bounds::of(points.iter());
    let record = Record {
        bounds: bounds(&[[0.25, 0.25], [0.75, 0.75]]),
        source: 1,
        offset: 0,
        metadata: 0,
        pieces: 0,
    };
    let groups = Groups::new(&[record]);
    assert!(groups.near(bounds(&[[0.63, 0.63]])));
    assert!(groups.near(bounds(&[[0.1, 0.1], [0.9, 0.9]])));
    assert!(!groups.near(bounds(&[[0.2, 0.1]])));
}
