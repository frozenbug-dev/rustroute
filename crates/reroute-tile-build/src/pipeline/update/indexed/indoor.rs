//! A floor can affect a building on another tile. Join tiles that share
//! an outline or indoor element in either snapshot. Keep the whole group
//! together, without loading floors in unrelated regions for every batch.

use std::collections::{BTreeMap, BTreeSet};

use reroute_osm::{Key, Keys};

use super::{BUILDINGS, Dirty};

#[derive(Default)]
pub(super) struct Groups {
    parent: BTreeMap<u64, u64>,
    members: BTreeMap<u64, Vec<Key>>,
}

impl Groups {
    fn group(&self, mut tile: u64) -> u64 {
        while let Some(&next) = self.parent.get(&tile) {
            tile = next;
        }
        tile
    }

    /// The first posting owns the object. Later postings link groups without
    /// duplicating the object or recording every pair of overlapping tiles.
    pub(super) fn record(&mut self, owners: &mut BTreeMap<Key, u64>, tile: u64, key: Key) -> bool {
        let mut a = self.group(tile);
        let Some(&first) = owners.get(&key) else {
            owners.insert(key, a);
            self.members.entry(a).or_default().push(key);
            return true;
        };
        let mut b = self.group(first);
        if a != b {
            // Attach the smaller group to bound the depth of the parent chain.
            if self.members.get(&a).map_or(0, Vec::len) > self.members[&b].len() {
                std::mem::swap(&mut a, &mut b);
            }
            self.parent.insert(a, b);
            if let Some(keys) = self.members.remove(&a) {
                self.members.entry(b).or_default().extend(keys);
            }
        }
        false
    }

    pub(super) fn extend(&self, dirty: &Dirty, roots: &mut Keys) {
        let mut seen = BTreeSet::new();
        for (&tile, layers) in dirty {
            if layers.contains(&BUILDINGS) {
                let group = self.group(tile);
                if seen.insert(group)
                    && let Some(keys) = self.members.get(&group)
                {
                    roots.extend(keys);
                }
            }
        }
    }
}

#[test]
fn shared_rooms_and_outlines_link_tiles_but_leave_distant_buildings_alone() {
    use reroute_osm::Kind::{Node, Way};
    let mut groups = Groups::default();
    let mut owners = BTreeMap::new();
    for (tile, key) in [
        (1, (Node, 1)),
        (1, (Way, 2)),
        (2, (Way, 3)),
        (3, (Way, 3)),
        (2, (Way, 2)),
        (3, (Node, 4)),
        (4, (Node, 5)),
    ] {
        groups.record(&mut owners, tile, key);
    }
    let mut roots = Keys::new();
    groups.extend(&Dirty::from([(3, BTreeSet::from([BUILDINGS]))]), &mut roots);
    assert_eq!(
        roots,
        Keys::from([(Node, 1), (Way, 2), (Way, 3), (Node, 4)])
    );
}
