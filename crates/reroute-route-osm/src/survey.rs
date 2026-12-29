//! Counts of tag presence, independent of routing policy and tag values.
use osmpbf::{Element, ElementReader, RelMemberType};
use serde::Serialize;
use std::path::Path;

#[derive(Default, Debug, Serialize)]
pub struct Survey {
    pub highways: u64,
    pub roads: u64,
    pub lanes: u64,
    pub turn_lanes: u64,
    pub change_lanes: u64,
    pub turn_and_change: u64,
    pub cycleway_tags: u64,
    pub cycleways: u64,
    pub oneway_bicycle: u64,
    pub conditional: u64,
    pub restrictions: u64,
    pub via_ways: u64,
    pub connectivity: u64,
}

pub fn survey(path: &Path) -> Result<Survey, osmpbf::Error> {
    let mut s = Survey::default();
    ElementReader::from_path(path)?.for_each(|element| match element {
        Element::Way(w) => {
            let Some((_, highway)) = w.tags().find(|t| t.0 == "highway") else {
                return;
            };
            let has = |key: &str| {
                w.tags().any(|(k, _)| {
                    k == key || k.strip_prefix(key).is_some_and(|v| v.starts_with(':'))
                })
            };
            s.highways += 1;
            s.cycleways += u64::from(highway == "cycleway");
            s.cycleway_tags += u64::from(has("cycleway"));
            s.oneway_bicycle += u64::from(has("oneway:bicycle"));
            s.conditional += u64::from(w.tags().any(|(k, _)| k.ends_with(":conditional")));
            if matches!(
                highway.trim_end_matches("_link"),
                "motorway"
                    | "trunk"
                    | "primary"
                    | "secondary"
                    | "tertiary"
                    | "residential"
                    | "living_street"
                    | "service"
                    | "unclassified"
                    | "road"
            ) {
                let turn = has("turn:lanes");
                let change = has("change:lanes");
                s.roads += 1;
                s.lanes += u64::from(w.tags().any(|t| t.0 == "lanes"));
                s.turn_lanes += u64::from(turn);
                s.change_lanes += u64::from(change);
                s.turn_and_change += u64::from(turn && change);
            }
        }
        Element::Relation(r) => match r.tags().find(|t| t.0 == "type").map(|t| t.1) {
            Some("restriction") => {
                s.restrictions += 1;
                s.via_ways +=
                    u64::from(r.members().any(|m| {
                        m.member_type == RelMemberType::Way && m.role().ok() == Some("via")
                    }));
            }
            Some("connectivity") => s.connectivity += 1,
            _ => (),
        },
        _ => (),
    })?;
    Ok(s)
}
