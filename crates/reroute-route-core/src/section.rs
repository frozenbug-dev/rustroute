//! Street cross-sections, ordered left to right looking along the way.
//!
//! This mirrors rustile's `reroute-tile-streets` `CrossSection::read`, so a strip index and
//! lateral offset computed here land on the strip rustile draws at z15. Keep the two in
//! step through the shared vectors in `tests/fixtures/cross-sections.json`; rustile owns
//! the rendering, rustroute only needs strip kinds, widths, turn values and the offset of
//! the OSM line.

use crate::access::FactsRef;
use serde::Serialize;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "openapi", schema(as = StripDirection))]
pub enum Direction {
    Forward,
    Backward,
    Both,
}

use Direction::{Backward, Both, Forward};

impl Direction {
    pub(crate) fn reverse(self) -> Self {
        match self {
            Forward => Backward,
            Backward => Forward,
            Both => Both,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "snake_case", tag = "kind", content = "direction")]
pub enum Strip {
    Driving(Direction),
    Bus(Direction),
    /// A shared centre turn lane.
    Turn,
    Parking,
    CycleLane(Direction),
    CycleTrack(Direction),
    Sidewalk,
    Shoulder,
    Path,
}

impl Strip {
    pub fn traffic(self) -> Option<Direction> {
        match self {
            Self::Driving(d) | Self::Bus(d) => Some(d),
            _ => None,
        }
    }

    pub(crate) fn travel(self) -> bool {
        self.traffic().is_some() || self == Self::Turn
    }

    pub(crate) fn carriageway(self) -> bool {
        self.travel() || matches!(self, Self::Parking | Self::CycleLane(_) | Self::Shoulder)
    }
}

#[derive(Debug, Clone, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[cfg_attr(feature = "openapi", schema(as = StripPart))]
pub struct Part {
    #[serde(flatten)]
    pub strip: Strip,
    pub width: f64,
    /// Raw `turn:lanes` value for a travel lane.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub turn: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct CrossSection {
    pub parts: Vec<Part>,
    /// Metres from the left edge to the OSM line.
    pub line_offset: f64,
    /// A `placement` tag says where the line runs, so `line_offset` is not a guess.
    #[serde(skip)]
    pub placed: bool,
    #[serde(skip)]
    pub class: RoadClass,
}

/// Which roads merge and part at speed, with lanes to match.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RoadClass {
    /// One carriageway of a motorway or trunk road.
    Fast,
    /// A slip road: `highway=*_link`.
    Link,
    #[default]
    Other,
}

struct Tags<'a>(FactsRef<'a>);

fn metres(value: &str) -> Option<f64> {
    value
        .trim()
        .trim_end_matches('m')
        .trim()
        .parse::<f64>()
        .ok()
        .filter(|v| v.is_finite() && *v > 0.)
}

type Lane = (Strip, Option<String>, Option<f64>);

impl<'a> Tags<'a> {
    fn get(&self, key: &str) -> Option<&'a str> {
        self.0.get(key)
    }
    fn count(&self, key: &str) -> Option<usize> {
        self.get(key)?.parse::<u8>().ok().map(usize::from)
    }
    fn side(&self, key: &str, side: &str, suffix: &str) -> Option<&'a str> {
        self.get(&format!("{key}:{side}{suffix}"))
            .or_else(|| self.get(&format!("{key}:both{suffix}")))
    }
    fn lanes(&self, key: &str) -> Vec<&'a str> {
        self.get(key)
            .filter(|s| !s.is_empty())
            .map(|s| s.split('|').collect())
            .unwrap_or_default()
    }

    fn parking(&self, side: &str) -> Option<f64> {
        let width = |s| match s {
            "parallel" => Some(2.2),
            "perpendicular" => Some(5.),
            "diagonal" => Some(4.5),
            _ => None,
        };
        match self.side("parking", side, "") {
            Some("lane" | "street_side" | "on_kerb" | "half_on_kerb" | "shoulder") => Some(
                self.side("parking", side, ":orientation")
                    .and_then(width)
                    .unwrap_or(2.2),
            ),
            Some(_) => None,
            None => match self.side("parking:lane", side, "")? {
                "marked" => Some(2.2),
                s => width(s),
            },
        }
    }

    fn side_parts(&self, left: bool, oneway: Option<Direction>, class: &str) -> Vec<Part> {
        let side = if left { "left" } else { "right" };
        let outer = left == (oneway == Some(Backward));
        let usual = oneway.unwrap_or(if left { Backward } else { Forward });
        let mut parts = Vec::new();
        let mut push = |strip, key: &str, default| {
            let width = self
                .side(key, side, ":width")
                .or_else(|| self.get(&format!("{key}:width")))
                .and_then(metres)
                .unwrap_or(default);
            parts.push(Part {
                strip,
                width,
                turn: None,
            });
        };
        let enabled = |key: &str, default| {
            self.side(key, side, "").map_or_else(
                || {
                    self.get(key)
                        .map_or(default, |v| matches!(v, "yes" | "both") || v == side)
                },
                |v| v == "yes",
            )
        };
        if enabled(
            "shoulder",
            matches!(class, "motorway" | "trunk") && oneway.is_some() && outer,
        ) {
            push(Strip::Shoulder, "shoulder", 1.5);
        }
        let cycle = self
            .side("cycleway", side, "")
            .or_else(|| {
                self.get("cycleway")
                    .filter(|v| oneway.is_none() || outer != v.starts_with("opposite"))
            })
            .unwrap_or("");
        let dir = match self.side("cycleway", side, ":oneway") {
            Some("no") => Both,
            Some("-1") => Backward,
            Some("yes") => Forward,
            _ if cycle.starts_with("opposite_") => usual.reverse(),
            _ => usual,
        };
        let cycle = cycle.trim_start_matches("opposite_");
        if cycle == "lane" {
            push(Strip::CycleLane(dir), "cycleway", 1.5);
        }
        if let Some(width) = self.parking(side) {
            push(Strip::Parking, "parking", width);
        }
        if cycle == "track" {
            push(Strip::CycleTrack(dir), "cycleway", 2.);
        }
        if enabled("sidewalk", false) {
            let wide = matches!(
                class.trim_end_matches("_link"),
                "primary" | "secondary" | "trunk"
            );
            push(Strip::Sidewalk, "sidewalk", if wide { 2. } else { 1.5 });
        }
        if left {
            parts.reverse();
        }
        parts
    }

    fn busways(&self, lanes: &mut Vec<Lane>, oneway: Option<Direction>) {
        for left in [true, false] {
            let side = if left { "left" } else { "right" };
            let outer = left == (oneway == Some(Backward));
            let tag = self.side("busway", side, "").or_else(|| {
                self.get("busway")
                    .filter(|v| oneway.is_none() || outer != v.starts_with("opposite"))
            });
            let usual = oneway.unwrap_or(if left { Backward } else { Forward });
            let d = match tag {
                Some("lane") => usual,
                Some("opposite_lane") => usual.reverse(),
                _ => continue,
            };
            let edge = if left { 0 } else { lanes.len() - 1 };
            if lanes[edge].0 == Strip::Bus(d) {
                continue;
            }
            if self.count("lanes").is_some()
                && lanes[edge].0 == Strip::Driving(d)
                && lanes.iter().filter(|l| l.0.traffic() == Some(d)).count() >= 2
            {
                lanes[edge].0 = Strip::Bus(d);
            } else {
                lanes.insert(
                    if left { 0 } else { lanes.len() },
                    (Strip::Bus(d), None, None),
                );
            }
        }
    }

    fn travel_lanes(
        &self,
        oneway: Option<Direction>,
        single: bool,
        default: usize,
        center: usize,
    ) -> Vec<Lane> {
        let mut travel = if single {
            let width = self.lanes("width:lanes").first().and_then(|w| metres(w));
            vec![(Strip::Driving(Both), None, width)]
        } else {
            let mut lanes = self.lanes_in(Backward, oneway, default, center);
            let center_width = self.lanes("width:lanes:both_ways");
            lanes.extend((0..center).map(|i| {
                (
                    Strip::Turn,
                    self.get("turn:lanes:both_ways").map(str::to_owned),
                    center_width.get(i).and_then(|w| metres(w)),
                )
            }));
            lanes.extend(self.lanes_in(Forward, oneway, default, center));
            lanes
        };
        let all = self.lanes("width:lanes");
        if oneway.is_none()
            && !single
            && all.len() == travel.len()
            && travel.iter().all(|l| l.2.is_none())
        {
            for (lane, w) in travel.iter_mut().zip(all) {
                lane.2 = metres(w);
            }
        }
        travel
    }

    fn lanes_in(
        &self,
        d: Direction,
        oneway: Option<Direction>,
        default: usize,
        center: usize,
    ) -> Vec<Lane> {
        if oneway.is_some_and(|o| o != d) {
            return Vec::new();
        }
        let suffix = |dir| {
            if dir == Forward {
                ":forward"
            } else {
                ":backward"
            }
        };
        let key = if oneway.is_some() { "" } else { suffix(d) };
        let turns = self.lanes(&format!("turn:lanes{key}"));
        let widths = self.lanes(&format!("width:lanes{key}"));
        let mut bus = self.lanes(&format!("bus:lanes{key}"));
        if bus.is_empty() {
            bus = self.lanes(&format!("psv:lanes{key}"));
        }
        let explicit = |dir| {
            let s = suffix(dir);
            self.count(&format!("lanes{s}")).or_else(|| {
                let n = self.lanes(&format!("turn:lanes{s}")).len();
                (n > 0).then_some(n)
            })
        };
        let total = self.count("lanes");
        let count = if oneway.is_some() {
            total.filter(|&n| n > 0).unwrap_or(if turns.is_empty() {
                default
            } else {
                turns.len()
            })
        } else if total == Some(2)
            && center == 0
            && matches!(self.get("oneway"), Some("no" | "false" | "0"))
            && self.get("turn:lanes:forward").is_none()
            && self.get("turn:lanes:backward").is_none()
            && matches!(
                (self.count("lanes:forward"), self.count("lanes:backward")),
                (Some(2), None) | (None, Some(2))
            )
        {
            // A two-lane road explicitly open both ways needs a lane in
            // each direction, even if one count repeats the total.
            1
        } else if let Some(n) = explicit(d) {
            n
        } else if let Some(n) = total {
            let n = n.saturating_sub(center);
            if let Some(other) = explicit(d.reverse()) {
                n.saturating_sub(other)
            } else if d == Forward {
                n.div_ceil(2)
            } else {
                n / 2
            }
        } else {
            1
        };
        let mut lanes: Vec<_> = (0..count)
            .map(|i| {
                let strip = if bus.get(i) == Some(&"designated") {
                    Strip::Bus(d)
                } else {
                    Strip::Driving(d)
                };
                let turn = turns
                    .get(i)
                    .filter(|s| !s.trim().is_empty() && **s != "none")
                    .map(|v| (*v).to_owned());
                (strip, turn, widths.get(i).and_then(|w| metres(w)))
            })
            .collect();
        if d == Backward {
            lanes.reverse();
        }
        lanes
    }
}

fn placement(parts: &[Part], oneway: Option<Direction>, t: &Tags<'_>) -> f64 {
    let middle = parts
        .iter()
        .take_while(|p| !p.strip.travel())
        .map(|p| p.width)
        .sum::<f64>()
        + parts
            .iter()
            .filter(|p| p.strip.travel())
            .map(|p| p.width)
            .sum::<f64>()
            / 2.;
    let Some((position, lane)) = t
        .get(if oneway.is_some() {
            "placement"
        } else {
            "placement:forward"
        })
        .and_then(|v| v.split_once(':'))
    else {
        return middle;
    };
    let d = oneway.unwrap_or(Forward);
    let mut candidates: Vec<_> = parts
        .iter()
        .enumerate()
        .filter(|(_, p)| p.strip.traffic() == Some(d))
        .collect();
    if d == Backward {
        candidates.reverse();
    }
    let Some(&(i, p)) = lane
        .parse::<usize>()
        .ok()
        .and_then(|n| n.checked_sub(1))
        .and_then(|n| candidates.get(n))
    else {
        return middle;
    };
    let start = parts[..i].iter().map(|p| p.width).sum::<f64>();
    match position {
        "middle_of" => start + p.width / 2.,
        "left_of" | "right_of" => {
            if (position == "left_of") == (d == Forward) {
                start
            } else {
                start + p.width
            }
        }
        _ => middle,
    }
}

impl CrossSection {
    /// Read the strips of a road or path. `None` for areas, indoor ways and unknown kinds.
    pub fn read(facts: FactsRef<'_>) -> Option<Self> {
        let t = Tags(facts);
        if t.get("area") == Some("yes") || t.get("indoor") == Some("yes") {
            return None;
        }
        let highway = t.get("highway")?;
        let class = highway.trim_end_matches("_link");
        let oneway = match t.get("oneway") {
            Some("yes" | "1" | "true") => Some(Forward),
            Some("-1" | "reverse") => Some(Backward),
            None if class == "motorway"
                || matches!(t.get("junction"), Some("roundabout" | "circular")) =>
            {
                Some(Forward)
            }
            _ => None,
        };
        let width = match class {
            "motorway" => 3.75,
            "trunk" | "primary" => 3.5,
            "secondary" => 3.25,
            "service" => 2.75,
            "tertiary" | "residential" | "living_street" | "unclassified" | "road" | "busway" => 3.,
            _ => return Self::path(&t, highway, oneway),
        };
        let mut parts = t.side_parts(true, oneway, highway);
        let center = if oneway.is_none() {
            t.count("lanes:both_ways").unwrap_or(0)
        } else {
            0
        };
        let single = oneway.is_none()
            && [
                "lanes:forward",
                "lanes:backward",
                "turn:lanes:forward",
                "turn:lanes:backward",
            ]
            .iter()
            .all(|k| t.get(k).is_none())
            && t.count("lanes").map_or(class == "service", |n| n == 1);
        let default = if matches!(class, "motorway" | "trunk") {
            2
        } else {
            1
        };
        let mut travel = t.travel_lanes(oneway, single, default, center);
        if travel.is_empty() {
            return None;
        }
        if highway == "busway" {
            for lane in &mut travel {
                if let Strip::Driving(d) = lane.0 {
                    lane.0 = Strip::Bus(d);
                }
            }
        } else if !single {
            t.busways(&mut travel, oneway);
        }
        let per_lane = travel.iter().any(|lane| lane.2.is_some());
        for (strip, turn, lane_width) in travel {
            parts.push(Part {
                strip,
                width: lane_width.unwrap_or(width),
                turn,
            });
        }
        parts.extend(t.side_parts(false, oneway, highway));
        if let Some(w) = ["width:carriageway", "width", "est_width"]
            .iter()
            .find_map(|k| t.get(k).and_then(metres))
            .filter(|_| !per_lane)
        {
            let factor = w / parts
                .iter()
                .filter(|p| p.strip.carriageway())
                .map(|p| p.width)
                .sum::<f64>();
            if (0.5..=2.).contains(&factor) {
                for p in parts.iter_mut().filter(|p| p.strip.carriageway()) {
                    p.width *= factor;
                }
            }
        }
        let line_offset = placement(&parts, oneway, &t);
        Some(Self {
            parts,
            line_offset,
            placed: t.get("placement").is_some() || t.get("placement:forward").is_some(),
            class: if highway != class {
                RoadClass::Link
            } else if oneway.is_some() && matches!(class, "motorway" | "trunk") {
                RoadClass::Fast
            } else {
                RoadClass::Other
            },
        })
    }

    fn path(t: &Tags<'_>, highway: &str, oneway: Option<Direction>) -> Option<Self> {
        let walk = if highway == "sidewalk"
            || highway == "footway" && t.get("footway") == Some("sidewalk")
        {
            Strip::Sidewalk
        } else {
            Strip::Path
        };
        let strip = match highway {
            "cycleway" => Strip::CycleTrack(oneway.unwrap_or(Both)),
            "path" | "bridleway"
                if t.get("bicycle") == Some("designated")
                    && t.get("foot") != Some("designated") =>
            {
                Strip::CycleTrack(Both)
            }
            "footway" | "pedestrian" | "sidewalk" | "path" | "bridleway" | "steps" => walk,
            _ => return None,
        };
        let allowed = |key| matches!(t.get(key), Some("yes" | "designated" | "permissive"));
        let shared = t.get("footway") != Some("crossing")
            && t.get("cycleway") != Some("crossing")
            && match highway {
                "cycleway" => allowed("foot"),
                "footway" | "pedestrian" | "sidewalk" => {
                    allowed("bicycle") && t.get("foot") != Some("no")
                }
                "path" => allowed("foot") && allowed("bicycle"),
                _ => false,
            };
        let width = t
            .get("width")
            .or_else(|| t.get("est_width"))
            .and_then(metres)
            .unwrap_or(match highway {
                _ if shared => 3.,
                "pedestrian" => 5.,
                "path" | "bridleway" => 1.5,
                _ => 2.,
            });
        let part = |strip, width| Part {
            strip,
            width,
            turn: None,
        };
        Some(Self {
            parts: if shared {
                vec![
                    part(walk, width / 2.),
                    part(Strip::CycleTrack(oneway.unwrap_or(Both)), width / 2.),
                ]
            } else {
                vec![part(strip, width)]
            },
            line_offset: width / 2.,
            placed: false,
            class: RoadClass::Other,
        })
    }

    /// Metres from the OSM line to the centre of strip `i`, positive to the right looking
    /// along the way.
    pub fn offset(&self, i: usize) -> f64 {
        let start: f64 = self.parts[..i].iter().map(|p| p.width).sum();
        start + self.parts[i].width / 2. - self.line_offset
    }

    /// The one direction traffic takes on a carriageway, or none on a two-way road.
    pub(crate) fn oneway(&self) -> Option<Direction> {
        let mut directions = self.parts.iter().filter_map(|p| p.strip.traffic());
        let first = directions.next().filter(|&d| d != Both)?;
        directions.all(|d| d == first).then_some(first)
    }

    pub(crate) fn lanes(&self, direction: Direction) -> usize {
        self.parts
            .iter()
            .filter(|p| p.strip.traffic() == Some(direction))
            .count()
    }

    /// Metres from the OSM line to the centre of a lane added outside the outermost one, on
    /// the left or right of the way.
    pub(crate) fn outside(&self, left: bool) -> f64 {
        (0..self.parts.len())
            .filter(|&i| self.parts[i].strip.travel())
            .map(|i| self.offset(i) * if left { -1. } else { 1. } + self.parts[i].width)
            .fold(0., f64::max)
    }

    /// Outer lanes that only turn off or end, on the left and right of the way: their
    /// number and width. A lane that turns across oncoming traffic does not count, as the
    /// road usually widens to both sides for it.
    pub(crate) fn pockets(&self) -> [(usize, f64); 2] {
        const RIGHT: [&str; 4] = ["right", "slight_right", "sharp_right", "merge_to_left"];
        const LEFT: [&str; 4] = ["left", "slight_left", "sharp_left", "merge_to_right"];
        let mut result = [(0, 0.); 2];
        if self.placed {
            return result;
        }
        let only = |p: &&&Part, allowed: &[&str]| {
            p.turn
                .as_deref()
                .is_some_and(|t| t.split(';').all(|v| allowed.contains(&v.trim())))
        };
        let sum = |(n, w): (usize, f64), p: &&Part| (n + 1, w + p.width);
        let oneway = self.oneway();
        for direction in [Forward, Backward] {
            // Lanes from left to right as the driver sees them.
            let mut lanes: Vec<&Part> = self
                .parts
                .iter()
                .filter(|p| p.strip.traffic() == Some(direction))
                .collect();
            if direction == Backward {
                lanes.reverse();
            }
            let right = lanes.iter().rev().take_while(|p| only(p, &RIGHT));
            let right = right.fold((0, 0.), sum);
            let left = if oneway.is_some() {
                let left = lanes.iter().take_while(|p| only(p, &LEFT));
                left.fold((0, 0.), sum)
            } else {
                (0, 0.)
            };
            // Without a lane that carries on there is nothing to line up.
            if left.0 + right.0 >= lanes.len() {
                continue;
            }
            for (pocket, on_right) in [(left, false), (right, true)] {
                if pocket.0 > 0 {
                    result[usize::from(on_right == (direction == Forward))] = pocket;
                }
            }
        }
        result
    }

    /// Whether the roads at its ends can move this one sideways.
    pub(crate) fn has_pockets(&self) -> bool {
        self.pockets().iter().any(|p| p.0 > 0)
            || (self.class == RoadClass::Fast && !self.placed && self.parts.len() > 2)
    }
}

#[cfg(test)]
mod tests {
    use super::{CrossSection, Direction, Strip};
    use crate::access::Facts;

    fn name(s: Strip) -> String {
        let d = |d: Direction| match d {
            Direction::Forward => "forward",
            Direction::Backward => "backward",
            Direction::Both => "both",
        };
        match s {
            Strip::Driving(x) => format!("driving:{}", d(x)),
            Strip::Bus(x) => format!("bus:{}", d(x)),
            Strip::CycleLane(x) => format!("cycle_lane:{}", d(x)),
            Strip::CycleTrack(x) => format!("cycle_track:{}", d(x)),
            Strip::Turn => "turn".into(),
            Strip::Parking => "parking".into(),
            Strip::Sidewalk => "sidewalk".into(),
            Strip::Shoulder => "shoulder".into(),
            Strip::Path => "path".into(),
        }
    }

    /// Expectations were produced by rustile's own `CrossSection::read` on the same tags.
    /// Regenerate them there when either parser changes.
    #[test]
    fn strips_match_rustile() {
        let vectors: serde_json::Value =
            serde_json::from_str(include_str!("section-vectors.json")).unwrap();
        for v in vectors.as_array().unwrap() {
            let facts: Facts = v["tags"]
                .as_object()
                .unwrap()
                .iter()
                .map(|(k, x)| (k.clone(), x.as_str().unwrap().to_owned()))
                .collect();
            let s = CrossSection::read(facts.view()).unwrap();
            let parts: Vec<serde_json::Value> = s
                .parts
                .iter()
                .map(|p| {
                    serde_json::json!([name(p.strip), (p.width * 1000.).round() / 1000., p.turn])
                })
                .collect();
            assert_eq!(
                serde_json::Value::from(parts),
                v["expect"]["parts"],
                "{}",
                v["name"]
            );
            assert!(
                (s.line_offset - v["expect"]["line_offset"].as_f64().unwrap()).abs() < 1e-3,
                "{}",
                v["name"]
            );
        }
    }
}
