//! Road classes keep all guidance tags. A policy only needs to resolve access,
//! preferences and profile rules once for classes that differ solely in guidance.

use crate::{Segment, tags::TagStore};
use bytemuck::{Pod, Zeroable};
use std::collections::HashMap;

#[derive(Debug, Clone, Copy, Pod, Zeroable)]
#[repr(C)]
pub(crate) struct Group {
    /// The lowest OSM way ID using it, to name an example in reports. `i64::MAX` when unused.
    pub first_way: i64,
    /// The number of one of its classes.
    pub representative: u32,
    /// Coverage and prediction reports count the original classes.
    pub count: u32,
    /// Whether its access depends on the trip. A row in a file has no `bool`.
    pub contextual: u32,
    pub unused: u32,
}

// Exclude only keys known to be irrelevant to policy. In particular keep
// sidewalks, contraflow, ramps and the entire access hierarchy.
fn guidance_only(key: &str) -> bool {
    matches!(
        key.split(':').next().unwrap_or_default(),
        "name"
            | "ref"
            | "lanes"
            | "turn"
            | "change"
            | "destination"
            | "width"
            | "placement"
            | "parking"
            | "shoulder"
            | "busway"
            | "bus"
            | "psv"
            | "est_width"
            | "lane_markings"
    )
}

fn contextual(key: &str, value: &str) -> bool {
    key.ends_with(":conditional") || value == "delivery"
}

pub(crate) fn group(
    classes: &TagStore,
    segments: &mut [Segment],
    previous: Option<&crate::Graph>,
) -> Vec<Group> {
    let (mut groups, mut ids) = classify(classes);
    if let Some(old) = previous {
        // Freshly cut segments have group zero. Assign surviving groups their
        // final numbers before touching any rows in the shared segment table.
        let mut mapping = vec![0; groups.len() + 1];
        let mut taken = vec![false; mapping.len()];
        for (s, prior) in segments.iter().zip(old.segments()) {
            let group = s.group as usize;
            if group != 0 && group < taken.len() && !taken[group] && s.span == prior.span {
                let slot = &mut mapping[ids[s.class as usize - 1] as usize];
                if *slot == 0 {
                    *slot = s.group;
                    taken[group] = true;
                }
            }
        }
        let mut free = (1..mapping.len()).filter(|&i| !taken[i]);
        for (g, id) in groups.clone().into_iter().zip(&mut mapping[1..]) {
            if *id == 0 {
                *id = free.next().expect("one slot per group") as u32;
            }
            groups[*id as usize - 1] = g;
        }
        for id in &mut ids {
            *id = mapping[*id as usize];
        }
    }
    for segment in segments {
        if segment.class != 0 {
            let id = ids[segment.class as usize - 1];
            if segment.group != id {
                segment.group = id;
            }
            let first = &mut groups[segment.group as usize - 1].first_way;
            *first = segment.span.way.min(*first);
        }
    }
    groups
}

pub(super) fn classify(classes: &TagStore) -> (Vec<Group>, Vec<u32>) {
    let mut groups = Vec::new();
    let mut index = HashMap::new();
    let mut ids = Vec::with_capacity(classes.len());
    for (i, facts) in classes.iter().enumerate() {
        let key: Vec<_> = facts.iter().filter(|(k, _)| !guidance_only(k)).collect();
        let id = *index.entry(key).or_insert_with(|| {
            let contextual = facts.iter().any(|(k, v)| contextual(k, v));
            groups.push(Group {
                representative: i as u32 + 1,
                count: 0,
                contextual: contextual.into(),
                first_way: i64::MAX,
                unused: 0,
            });
            groups.len() as u32
        });
        groups[id as usize - 1].count += 1;
        ids.push(id);
    }
    (groups, ids)
}

#[derive(Clone, Copy)]
struct TagRole {
    guidance: bool,
    contextual: bool,
}

fn match_groups(
    usage: &mut [crate::class_usage::Class],
    previous: &[Group],
    mut key: impl FnMut(u32, &mut Vec<u32>),
) -> (Vec<u32>, usize) {
    // Only the classes without surviving references need their policy key
    // matched. Compare those keys with one representative per surviving group.
    let mut wanted = HashMap::new();
    let mut missing = Vec::new();
    let mut present = vec![0; previous.len() + 1];
    let mut count = 0;
    for (i, c) in usage.iter().enumerate().skip(1) {
        if c.group == 0 {
            let mut row = Vec::new();
            key(i as u32, &mut row);
            wanted.insert(row, 0);
            missing.push(i);
        } else if present[c.group as usize] == 0 {
            present[c.group as usize] = i as u32;
            count += 1;
        }
    }
    let mut remaining = wanted.len();
    let mut row = Vec::new();
    for (i, &id) in present.iter().enumerate().skip(1) {
        if remaining == 0 {
            break;
        }
        if id != 0 {
            key(id, &mut row);
            if let Some(slot) = wanted.get_mut(&row)
                && *slot == 0
            {
                *slot = i as u32;
                remaining -= 1;
            }
        }
    }
    for i in missing {
        key(i as u32, &mut row);
        let slot = wanted.get_mut(&row).expect("new group");
        if *slot == 0 {
            *slot = present.len() as u32;
            present.push(0);
            count += 1;
        }
        usage[i].group = *slot;
    }
    (present, count)
}

/// Recover canonical groups from the surviving segments' policy IDs. A group
/// number is reserved exactly when some unchanged segment still uses it.
pub(super) fn restore(
    classes: &TagStore,
    usage: &mut [crate::class_usage::Class],
    previous: &[Group],
    unchanged: impl Fn(usize) -> bool,
) -> Vec<Group> {
    // Compare the interned pair IDs directly. Decode each referenced pair
    // once to distinguish guidance tags and contextual policy rules.
    let mut roles = vec![None; classes.pair_ends.len()];
    let mut role = |id: u32| {
        *roles[id as usize].get_or_insert_with(|| {
            let (key, value) = classes.split_pair(id);
            TagRole {
                guidance: guidance_only(key),
                contextual: contextual(key, value),
            }
        })
    };
    let key = |id, row: &mut Vec<u32>| {
        row.clear();
        row.extend(
            classes
                .numbers(id)
                .iter()
                .copied()
                .filter(|&p| !role(p).guidance),
        );
    };
    let (present, count) = match_groups(usage, previous, key);
    // A surviving high number can fall outside the shortened table. Assign
    // it and new groups their free slots in order of first class.
    let mut remap = vec![0; present.len()];
    let mut free = (1..=count).filter(|&i| present[i] == 0);
    let mut groups = vec![Group::zeroed(); count];
    for (i, c) in usage.iter_mut().enumerate().skip(1) {
        let id = c.group as usize;
        let slot = &mut remap[id];
        if *slot == 0 {
            *slot = if id <= count && present[id] != 0 {
                c.group
            } else {
                free.next().expect("a slot per group") as u32
            };
            let representative = i as u32;
            let contextual = if unchanged(i)
                && let Some(old) = previous.get(id - 1)
                && old.representative == representative
            {
                old.contextual
            } else {
                u32::from(
                    classes
                        .numbers(representative)
                        .iter()
                        .any(|&p| role(p).contextual),
                )
            };
            groups[*slot as usize - 1] = Group {
                representative,
                first_way: i64::MAX,
                contextual,
                ..Group::zeroed()
            };
        }
        c.group = *slot;
        let group = &mut groups[*slot as usize - 1];
        group.count += 1;
        if !c.deferred() {
            group.first_way = group.first_way.min(c.first_way);
        }
        if c.count() == 0 {
            c.group = 0;
        }
    }
    groups
}
