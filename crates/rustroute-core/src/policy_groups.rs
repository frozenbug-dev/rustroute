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

pub(crate) fn group(classes: &TagStore, segments: &mut [Segment]) -> Vec<Group> {
    let (mut groups, ids) = classify(classes);
    for segment in segments {
        if segment.class != 0 {
            segment.group = ids[segment.class as usize - 1];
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
            let contextual = facts
                .iter()
                .any(|(k, v)| k.ends_with(":conditional") || v == "delivery");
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
