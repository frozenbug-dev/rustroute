//! Road classes keep all guidance tags. A policy only needs to resolve access,
//! preferences and profile rules once for classes that differ solely in guidance.

use crate::{Facts, Segment, Speeds};
use std::collections::HashMap;

#[derive(Debug)]
pub(crate) struct Group {
    pub representative: usize,
    /// Coverage and prediction reports count the original classes.
    pub count: usize,
    pub contextual: bool,
    pub first_segment: Option<usize>,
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

pub(crate) fn group(classes: &[(Facts, Speeds)], segments: &mut [Segment]) -> Vec<Group> {
    let mut groups = Vec::new();
    let mut index = HashMap::new();
    let mut ids = Vec::with_capacity(classes.len());
    for (i, (facts, _)) in classes.iter().enumerate() {
        let key: Vec<_> = facts.iter().filter(|(k, _)| !guidance_only(k)).collect();
        let id = *index.entry(key).or_insert_with(|| {
            let contextual = facts
                .iter()
                .any(|(k, v)| k.ends_with(":conditional") || v == "delivery");
            groups.push(Group {
                representative: i,
                count: 0,
                contextual,
                first_segment: None,
            });
            groups.len() as u32
        });
        groups[id as usize - 1].count += 1;
        ids.push(id);
    }
    for (i, segment) in segments.iter_mut().enumerate() {
        if segment.class != 0 {
            segment.group = ids[segment.class as usize - 1];
            groups[segment.group as usize - 1]
                .first_segment
                .get_or_insert(i);
        }
    }
    groups
}
