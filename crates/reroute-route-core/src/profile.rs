//! Validated schema 1 profiles. Each bit in a match mask names one rule.
use crate::{ArcId, Graph, Mode, access::FactsRef};
use anyhow::{Context, Result, ensure};
use geo::{Intersects, Line, Polygon, Validation};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashSet};

pub(super) const SCALE: u64 = 1_000_000;

#[derive(Debug, Deserialize, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(deny_unknown_fields)]
pub struct Profile {
    schema: u32,
    pub base: Mode,
    #[serde(default)]
    rules: Vec<Rule>,
    #[serde(default)]
    zones: BTreeMap<String, Vec<[f64; 2]>>,
    /// Bike only: dismount and push where riding is not allowed but walking is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub push: Option<Push>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(deny_unknown_fields)]
pub struct Push {
    /// Walking pace while pushing.
    #[serde(default = "Push::speed")]
    pub speed_kph: u8,
    /// Charged once each time the rider dismounts.
    #[serde(default = "Push::penalty")]
    pub dismount_ms: u32,
}

impl Default for Push {
    fn default() -> Self {
        Self {
            speed_kph: Self::speed(),
            dismount_ms: Self::penalty(),
        }
    }
}

impl Push {
    fn speed() -> u8 {
        4
    }
    fn penalty() -> u32 {
        15_000
    }
}

#[derive(Debug, Deserialize, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(deny_unknown_fields)]
#[cfg_attr(feature = "openapi", schema(as = ProfileRule))]
struct Rule {
    id: Option<String>,
    when: Predicate,
    forbid: Option<bool>,
    speed_cap_kph: Option<u8>,
    speed_factor: Option<f64>,
    weight_factor: Option<f64>,
    penalty_ms: Option<u32>,
    delay_ms: Option<u32>,
}

#[derive(Debug, Deserialize, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(deny_unknown_fields)]
#[cfg_attr(feature = "openapi", schema(as = ProfilePredicate))]
struct Predicate {
    field: Field,
    eq: Option<Value>,
    #[serde(rename = "in")]
    values: Option<Vec<Value>>,
    missing: Option<bool>,
}

#[derive(Debug, Deserialize, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(untagged)]
#[cfg_attr(feature = "openapi", schema(as = PredicateValue))]
enum Value {
    Text(String),
    Way(i64),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "openapi", schema(as = PredicateField))]
enum Field {
    Highway,
    /// `ferry` on a ferry line, missing on a road.
    Route,
    Surface,
    Smoothness,
    Tracktype,
    Toll,
    Lit,
    Junction,
    Facility,
    Way,
    Turn,
    Zone,
}

pub(crate) fn facility(facts: FactsRef<'_>) -> &'static str {
    if facts.get("highway").is_some_and(|s| s == "cycleway") {
        return "cycleway";
    }
    let mut lane = false;
    for key in [
        "cycleway",
        "cycleway:both",
        "cycleway:left",
        "cycleway:right",
    ] {
        match facts.get(key) {
            Some("track" | "opposite_track") => return "track",
            Some("lane" | "opposite_lane") => lane = true,
            _ => (),
        }
    }
    if lane { "lane" } else { "mixed_traffic" }
}

impl Field {
    fn value(self, facts: FactsRef<'_>) -> Option<&str> {
        let key = match self {
            Self::Highway => "highway",
            Self::Route => "route",
            Self::Surface => "surface",
            Self::Smoothness => "smoothness",
            Self::Tracktype => "tracktype",
            Self::Toll => "toll",
            Self::Lit => "lit",
            Self::Junction => "junction",
            Self::Facility => return Some(facility(facts)),
            Self::Way | Self::Turn | Self::Zone => return None,
        };
        facts.get(key)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "snake_case")]
pub enum Turn {
    Straight,
    Left,
    Right,
    Uturn,
}

fn bearing(g: &Graph, arc: ArcId, incoming: bool) -> Option<f64> {
    let line = g.shape(arc.segment());
    let reverse = arc.reverse() ^ incoming;
    let (a, b) = if reverse {
        let a = *line.last()?;
        (a, *line.iter().rev().find(|&&p| p != a)?)
    } else {
        let a = line[0];
        (a, *line.iter().find(|&&p| p != a)?)
    };
    let (a, b) = if incoming { (b, a) } else { (a, b) };
    let x = ((b.lon() - a.lon() + 180.).rem_euclid(360.) - 180.) * a.lat().to_radians().cos();
    Some(x.atan2(b.lat() - a.lat()).to_degrees())
}

/// Signed change in travel direction at the junction, in degrees. Only the
/// adjacent shape pieces describe the approach and departure on curved roads.
pub(super) fn turn_degrees(g: &Graph, incoming: ArcId, arc: ArcId) -> Option<f64> {
    if incoming.segment() == arc.segment() && incoming != arc {
        return Some(-180.);
    }
    Some((bearing(g, arc, false)? - bearing(g, incoming, true)? + 180.).rem_euclid(360.) - 180.)
}

pub(super) fn turn(g: &Graph, incoming: ArcId, arc: ArcId) -> Option<Turn> {
    let angle = turn_degrees(g, incoming, arc)?;
    Some(if angle.abs() >= 150. {
        Turn::Uturn
    } else if angle.abs() < 30. {
        Turn::Straight
    } else if angle.is_sign_positive() {
        Turn::Right
    } else {
        Turn::Left
    })
}

#[derive(Debug)]
struct Action {
    id: String,
    forbid: bool,
    cap: u8,
    speed: u64,
    weight: u64,
    penalty: u32,
    delay: u32,
}

#[derive(Debug)]
struct ClassTest {
    field: Field,
    values: Vec<String>,
    mask: u64,
}

#[derive(Debug, Default)]
pub(super) struct Program {
    pub(super) has_bans: bool,
    actions: Vec<Action>,
    tests: Vec<ClassTest>,
    ways: BTreeMap<i64, u64>,
    zones: Vec<(Polygon<f64>, u64)>,
    pub(super) turns: [u64; 4],
}

fn fixed(value: Option<f64>, max: f64) -> Result<u64> {
    let v = value.unwrap_or(1.);
    ensure!(
        (0.001..=max).contains(&v),
        "factor must be in [0.001, {max}]"
    );
    Ok((v * SCALE as f64).round() as u64)
}

impl Program {
    pub(super) fn has_class_tests(&self) -> bool {
        !self.tests.is_empty()
    }

    pub(super) fn discounts_weight(&self) -> bool {
        self.actions.iter().any(|a| a.weight < SCALE)
    }
}

pub(super) fn multiply(a: u64, b: u64) -> u64 {
    ((u128::from(a) * u128::from(b) + u128::from(SCALE / 2)) / u128::from(SCALE)) as u64
}

impl Rule {
    fn action(&self, index: usize) -> Result<Action> {
        let id = self
            .id
            .clone()
            .unwrap_or_else(|| format!("rule-{}", index + 1));
        ensure!(!id.trim().is_empty() && id.len() <= 64, "invalid rule id");
        let costs = self.speed_cap_kph.is_some()
            || self.speed_factor.is_some()
            || self.weight_factor.is_some()
            || self.delay_ms.is_some()
            || self.penalty_ms.is_some();
        ensure!(
            self.forbid == Some(true) && !costs || self.forbid.is_none() && costs,
            "{id} requires either forbid=true or cost actions"
        );
        ensure!(
            self.speed_cap_kph != Some(0),
            "{id} requires a positive speed cap"
        );
        Ok(Action {
            id,
            forbid: self.forbid.is_some(),
            cap: self.speed_cap_kph.unwrap_or(u8::MAX),
            speed: fixed(self.speed_factor, 1.)?,
            weight: fixed(self.weight_factor, 100.)?,
            delay: self.delay_ms.unwrap_or_default(),
            penalty: self.penalty_ms.unwrap_or_default(),
        })
    }
}

impl Profile {
    /// The built-in profile of a mode. The built-in bike pushes where it may not ride, so
    /// short gaps in the cycling network (a few metres against a one-way, a footway between
    /// two cycle paths) cost a dismount rather than a detour. A profile file opts in.
    pub fn new(base: Mode) -> Self {
        Self {
            schema: 1,
            base,
            rules: Vec::new(),
            zones: BTreeMap::new(),
            push: (base == Mode::Bike).then(Push::default),
        }
    }

    pub fn digest(&self) -> String {
        use sha2::{Digest, Sha256};
        format!(
            "{:x}",
            Sha256::digest(serde_json::to_vec(self).expect("serializable profile"))
        )
    }

    pub(super) fn built_in(&self) -> bool {
        self.rules.is_empty() && self.zones.is_empty() && self.push == Self::new(self.base).push
    }

    pub(super) fn program(&self) -> Result<Program> {
        ensure!(self.schema == 1, "unsupported profile schema");
        if let Some(push) = self.push {
            ensure!(self.base == Mode::Bike, "push applies to bike profiles");
            ensure!(
                (1..=10).contains(&push.speed_kph),
                "push speed must be 1 to 10 km/h"
            );
        }
        ensure!(
            self.rules.len() <= 64 && self.zones.len() <= 16,
            "too many rules or zones"
        );
        let mut program = Program::default();
        let mut names = HashSet::new();
        let mut zones = BTreeMap::new();
        let (mut slowest, mut lowest, mut highest) = (SCALE, SCALE, SCALE);
        for (i, rule) in self.rules.iter().enumerate() {
            let action = rule.action(i)?;
            ensure!(
                names.insert(action.id.clone()),
                "duplicate rule id {}",
                action.id
            );
            slowest = multiply(slowest, action.speed);
            lowest = multiply(lowest, action.weight.min(SCALE));
            highest = multiply(highest, action.weight.max(SCALE));
            ensure!(
                slowest >= 1000 && lowest >= 1000 && highest <= SCALE * 1000,
                "combined factors exceed profile bounds"
            );
            program.has_bans |= action.forbid;
            program.actions.push(action);
            program.add_test(&rule.when, 1 << i, &mut zones)?;
        }
        for (name, ring) in &self.zones {
            let mask = zones
                .remove(name)
                .with_context(|| format!("unused zone {name}"))?;
            ensure!(
                (3..=256).contains(&ring.len())
                    && ring
                        .iter()
                        .all(|[x, y]| (-180.0..=180.).contains(x) && (-90.0..=90.).contains(y)),
                "invalid polygon for {name}"
            );
            let polygon = Polygon::new(ring.clone().into(), vec![]);
            ensure!(
                polygon.is_valid()
                    && polygon
                        .exterior()
                        .lines()
                        .all(|l| (l.end.x - l.start.x).abs() <= 180.),
                "invalid or antimeridian-crossing zone {name}"
            );
            program.zones.push((polygon, mask));
        }
        ensure!(zones.is_empty(), "undefined zone in profile");
        Ok(program)
    }
}

impl Program {
    fn add_test(
        &mut self,
        p: &Predicate,
        mask: u64,
        zones: &mut BTreeMap<String, u64>,
    ) -> Result<()> {
        let vals = match (&p.eq, &p.values, p.missing) {
            (Some(value), None, None) => std::slice::from_ref(value),
            (None, Some(v), None) if (1..=64).contains(&v.len()) => v.as_slice(),
            (None, None, Some(true))
                if !matches!(
                    p.field,
                    Field::Way | Field::Turn | Field::Zone | Field::Facility
                ) =>
            {
                &[]
            }
            _ => anyhow::bail!(
                "choose one of eq, in (1 to 64 values), or missing=true on a nullable field"
            ),
        };
        let mut values = Vec::new();
        for v in vals {
            match (p.field, v) {
                (Field::Way, Value::Way(id)) => *self.ways.entry(*id).or_default() |= mask,
                (Field::Way, _) | (_, Value::Way(_)) => {
                    anyhow::bail!("only way predicates use integer IDs")
                }
                (field, Value::Text(s)) => {
                    ensure!(!s.is_empty() && s.len() <= 128, "invalid predicate value");
                    match field {
                        Field::Turn => {
                            let t = match s.as_str() {
                                "left" => Turn::Left,
                                "right" => Turn::Right,
                                "straight" => Turn::Straight,
                                "uturn" => Turn::Uturn,
                                _ => anyhow::bail!("invalid turn {s}"),
                            };
                            self.turns[t as usize] |= mask;
                        }
                        Field::Zone => *zones.entry(s.clone()).or_default() |= mask,
                        Field::Facility => {
                            ensure!(
                                matches!(
                                    s.as_str(),
                                    "track" | "lane" | "mixed_traffic" | "cycleway"
                                ),
                                "invalid facility {s}"
                            );
                            values.push(s.clone());
                        }
                        _ => values.push(s.clone()),
                    }
                }
            }
        }
        if !matches!(p.field, Field::Way | Field::Turn | Field::Zone) {
            self.tests.push(ClassTest {
                field: p.field,
                values,
                mask,
            });
        }
        Ok(())
    }

    pub(super) fn class(&self, facts: FactsRef<'_>) -> u64 {
        let mut mask = 0;
        for test in &self.tests {
            let matched = test.field.value(facts).map_or(test.values.is_empty(), |v| {
                test.values.iter().any(|s| s == v)
            });
            if matched {
                mask |= test.mask;
            }
        }
        mask
    }

    pub(super) fn dynamic(&self, g: &Graph, incoming: Option<ArcId>, arc: ArcId) -> u64 {
        let mut mask = self
            .ways
            .get(&g.segment(arc).span.way)
            .copied()
            .unwrap_or_default();
        if self.turns != [0; 4]
            && let Some(t) = incoming.and_then(|prev| turn(g, prev, arc))
        {
            mask |= self.turns[t as usize];
        }
        for (polygon, bits) in &self.zones {
            if g.shape(arc.segment())
                .windows(2)
                .any(|p| intersects(polygon, p[0].position(), p[1].position()))
            {
                mask |= bits;
            }
        }
        mask
    }

    fn selected(&self, mut mask: u64) -> impl Iterator<Item = &Action> {
        std::iter::from_fn(move || {
            if mask == 0 {
                return None;
            }
            let i = mask.trailing_zeros();
            mask &= mask - 1;
            Some(&self.actions[i as usize])
        })
    }

    pub(super) fn ids(&self, mask: u64) -> Vec<String> {
        self.selected(mask).map(|a| a.id.clone()).collect()
    }

    pub(super) fn bans(&self, mask: u64) -> Vec<String> {
        self.selected(mask)
            .filter(|a| a.forbid)
            .map(|a| a.id.clone())
            .collect()
    }

    pub(super) fn apply(&self, mask: u64, speed: u8) -> Option<Metric> {
        if speed == 0 {
            return None;
        }
        let mut result = Metric {
            speed: u64::from(speed) * SCALE,
            weight: SCALE,
            delay: 0,
            penalty: 0,
        };
        let mut cap = u8::MAX;
        let mut factor = SCALE;
        for action in self.selected(mask) {
            if action.forbid {
                return None;
            }
            cap = cap.min(action.cap);
            factor = multiply(factor, action.speed);
            result.weight = multiply(result.weight, action.weight);
            result.delay += u64::from(action.delay);
            result.penalty += u64::from(action.penalty);
        }
        result.speed = (u64::from(speed) * factor).min(u64::from(cap) * SCALE);
        Some(result)
    }
}

// Split a dateline crossing, so it cannot spuriously intersect a zone at Greenwich.
fn intersects(zone: &Polygon<f64>, a: [f64; 2], b: [f64; 2]) -> bool {
    if (b[0] - a[0]).abs() <= 180. {
        return zone.intersects(&Line::new(a, b));
    }
    let dx = 360. * a[0].signum();
    let shifted = [b[0] + dx, b[1]];
    zone.intersects(&Line::new(a, shifted)) || zone.intersects(&Line::new([a[0] - dx, a[1]], b))
}

#[derive(Debug, Clone, Copy)]
pub(super) struct Metric {
    pub speed: u64,
    pub weight: u64,
    pub delay: u64,
    pub penalty: u64,
}

impl Metric {
    /// Round cumulative travel and objective independently before differencing.
    pub(super) fn cost(self, start: u32, end: u32) -> (u64, u64) {
        let d = self.speed * 10;
        let at = |mm: u32, factor: u64| {
            // Normal speed and preference factors fit in u64 even on the
            // longest segment. Very large custom weights need the wider path.
            if let Some(n) = (u64::from(mm) * 36)
                .checked_mul(factor)
                .and_then(|n| n.checked_add(d / 2))
            {
                n / d
            } else {
                ((u128::from(mm) * 36 * u128::from(factor) + u128::from(d / 2)) / u128::from(d))
                    as u64
            }
        };
        let delta = |f| {
            if start == 0 || end == 0 {
                at(start.max(end), f)
            } else {
                at(start, f).abs_diff(at(end, f))
            }
        };
        let ms = delta(SCALE);
        let weight = if self.weight == SCALE {
            ms
        } else {
            delta(self.weight)
        };
        (ms + self.delay, weight + self.delay + self.penalty)
    }
}
