//! Generic defaults and mode-specific OSM access hierarchy.
pub use crate::tags::{Facts, FactsRef};
use crate::{ALL, Mode, Purpose, Speeds, condition::Snapshot};

/// Speeds in km/h when an explicit grant opens a normally closed road class.
pub(crate) const GRANTED_KPH: [u8; 3] = [10, 10, 5];

/// Bits above the mode mask of a vertex: a traffic light, and a stop sign, facing traffic
/// that arrives along its way's direction, and against it.
pub(crate) const LIGHT: [u8; 2] = [1 << 3, 1 << 4];
pub(crate) const STOP: [u8; 2] = [1 << 5, 1 << 6];

/// The share of the speed limit a car averages, in percent. Bends, slower vehicles and
/// joining traffic keep the average below the limit; driving exactly at it made long trips 10-21 %
/// too short against OSRM (which uses the same share) and Valhalla.
const LIMIT_PERCENT: u32 = 80;

/// The average speed in km/h on a road with this limit.
fn cruise(limit: u8) -> u8 {
    ((u32::from(limit) * LIMIT_PERCENT + 50) / 100) as u8
}

/// Car speed caps in km/h by [`Tags::roughness`]: nobody drives a gravel road at the speed of
/// its class.
const ROUGH_KPH: [u8; 4] = [u8::MAX, 50, 40, 25];

/// Speed in km/h of each mode's fastest road by class. A ferry may be faster, see
/// [`Tags::ferry_bias`].
const ROAD_KPH: [u8; 3] = [104, 18, 5];
/// The tags that a build adds to a ferry, see [`Tags::crossing`].
const FERRY_KPH: &str = "ferry:kph";
const FERRY_WAIT: &str = "ferry:wait_min";
/// Speed in km/h of a ferry without a usable `duration`, by the length in metres it is for: a
/// little above the median of the 2,200 ferry ways in Europe that have one, which includes
/// casting off and mooring.
const CROSSING_KPH: [(u64, u8); 4] = [(4_000, 10), (15_000, 15), (30_000, 20), (u64::MAX, 30)];
/// No ferry is faster. A `duration` that says so is wrong: some give 15 seconds for 60 km.
const FASTEST_FERRY_KPH: f64 = 100.;
/// The wait for a ferry in minutes. Ferries on long crossings leave less often and board longer
/// in advance, so the wait is as long as the crossing, within these bounds.
const WAIT_MIN: [f64; 2] = [5., 30.];

#[derive(Debug, Default, Clone, Copy)]
pub(crate) struct Access {
    pub speed: [u8; 2],
    pub destination: [bool; 2],
    pub unresolved: [bool; 2],
    /// The posted limit for a car in km/h, 0 when unknown. Always 0 for other modes.
    pub limit: [u8; 2],
}

pub(crate) fn pairs(facts: FactsRef<'_>) -> Vec<(&str, &str)> {
    facts.iter().collect()
}

#[derive(Debug, Clone, Copy)]
pub struct Tags<'a>(pub &'a [(&'a str, &'a str)]);

pub const MODES: [Mode; 3] = [Mode::Car, Mode::Bike, Mode::Walk];

pub fn modes(key: &str) -> u8 {
    match key {
        "motorcar" | "motor_vehicle" => Mode::Car.bit(),
        "bicycle" => Mode::Bike.bit(),
        "foot" => Mode::Walk.bit(),
        "vehicle" => Mode::Bike.bit() | Mode::Car.bit(),
        "access" => ALL,
        _ => 0,
    }
}

pub(crate) fn hierarchy(mode: Mode) -> &'static [&'static str] {
    match mode {
        Mode::Car => &["motorcar", "motor_vehicle", "vehicle", "access"],
        Mode::Bike => &["bicycle", "vehicle", "access"],
        Mode::Walk => &["foot", "access"],
    }
}

impl<'a> Tags<'a> {
    pub fn get(self, key: &str) -> Option<&'a str> {
        self.0.iter().find(|t| t.0 == key).map(|t| t.1)
    }

    /// How rough the road is to drive, from 0 (paved or unknown) through 1 (firm: compacted,
    /// `tracktype=grade2`, `smoothness=bad`) and 2 (loose: gravel, `grade3`, `very_bad`) to 3
    /// (soft: dirt, ground, grass, `grade4` and `grade5`, `horrible` and worse). The worst of
    /// the three tags counts.
    pub(crate) fn roughness(self) -> usize {
        let surface = match self.get("surface") {
            Some("compacted" | "fine_gravel") => 1,
            Some("gravel" | "unpaved" | "pebblestone") => 2,
            Some("dirt" | "earth" | "ground" | "grass" | "mud" | "sand" | "woodchips") => 3,
            _ => 0,
        };
        let grade = match self.get("tracktype") {
            Some("grade2") => 1,
            Some("grade3") => 2,
            Some("grade4" | "grade5") => 3,
            _ => 0,
        };
        let smoothness = match self.get("smoothness") {
            Some("bad") => 1,
            Some("very_bad") => 2,
            Some("horrible" | "very_horrible" | "impassable") => 3,
            _ => 0,
        };
        surface.max(grade).max(smoothness)
    }

    /// Whether this is a ferry line. One mapped on a road as well counts as a ferry.
    pub fn ferry(self) -> bool {
        self.get("route") == Some("ferry")
    }

    /// The tags that say how fast a ferry of this length is and how long one waits for it, for a
    /// build to add to [`Self::facts`]. The speed of a road follows from its class, but a ferry
    /// has a `duration`, which says nothing without the length of the way.
    pub fn crossing(self, length_mm: u64) -> [(String, String); 2] {
        let metres = length_mm as f64 / 1000.;
        let default = CROSSING_KPH
            .iter()
            .find(|(longest, _)| length_mm / 1000 <= *longest)
            .map_or(0, |c| c.1);
        let kph = self
            .get("duration")
            .and_then(minutes)
            .map(|minutes| metres / minutes * 0.06)
            // A cable ferry over a river really is that slow. A long way is not: its duration is
            // that of a whole line, of which it is a part.
            .filter(|&kph| kph <= FASTEST_FERRY_KPH && (kph >= 1. || metres < 1_000.))
            .map_or(default, |kph| kph.round().max(1.) as u8);
        let wait = (metres / f64::from(kph) * 0.06).clamp(WAIT_MIN[0], WAIT_MIN[1]);
        [
            (FERRY_KPH.to_owned(), kph.to_string()),
            (FERRY_WAIT.to_owned(), wait.round().to_string()),
        ]
    }

    fn ferry_kph(self) -> u8 {
        self.get(FERRY_KPH)
            .and_then(|v| v.parse().ok())
            .unwrap_or(CROSSING_KPH[0].1)
            .max(1)
    }

    /// How long one waits for this ferry. `None` for a road.
    pub(crate) fn ferry_wait_ms(self) -> Option<u32> {
        let minutes = self.get(FERRY_WAIT).and_then(|v| v.parse().ok());
        self.ferry()
            .then(|| 60_000 * minutes.unwrap_or(WAIT_MIN[0] as u32).min(24 * 60))
    }

    /// Weight factor for a ferry that is faster than any road of this mode, so that a metre on
    /// it weighs no less than on the best road. Otherwise A* would have to expect a pedestrian
    /// to move at the speed of a ship everywhere, and look at far more roads. It also stops a
    /// walk from riding a ferry along the coast.
    pub(crate) fn ferry_bias(self, mode: Mode) -> f64 {
        (f64::from(self.ferry_kph()) / f64::from(ROAD_KPH[mode as usize])).max(1.)
    }

    /// Whether a mode may board when no tag names it. Untagged ferries take everyone. One that
    /// lists who else may board, such as `foot=yes`, takes only those.
    fn boards(self, mode: Mode) -> bool {
        let none = |keys: &[&str]| keys.iter().all(|k| self.get(k).is_none());
        let carries_cars = ["motorcar", "motor_vehicle", "vehicle"]
            .iter()
            .any(|k| self.get(k).is_some_and(|v| v != "no" && v != "private"));
        match mode {
            Mode::Car => none(&["foot", "bicycle"]) || self.get("vehicle").is_some(),
            Mode::Bike => {
                none(&["foot"]) || carries_cars || self.get("bicycle") == Some("dismount")
            }
            Mode::Walk => true,
        }
    }

    pub fn conditional(self) -> bool {
        self.0.iter().any(|t| t.0.ends_with(":conditional"))
    }

    /// Whether this is a roundabout tagged `roundabout=yes` alone, an old spelling that some
    /// mappers still use for `junction=roundabout`.
    fn misspelt_roundabout(self) -> bool {
        self.get("roundabout") == Some("yes") && self.get("junction").is_none()
    }

    /// The tags kept in the graph.
    pub fn facts(self) -> Facts {
        // Spelt the usual way here, so that access, guidance and lanes need to know only one.
        let roundabout = self
            .misspelt_roundabout()
            .then(|| ("junction".to_owned(), "roundabout".to_owned()));
        let ferry = self.ferry();
        self.0
            .iter()
            .filter(|(k, _)| {
                let root = k.split(':').next().unwrap_or_default();
                if ferry && (*k == "route" || root == "highway") {
                    return *k == "route";
                }
                // Guidance and cross-sections: names and lane layout, without every name:*
                // translation. The section keys mirror rustile's strip parser.
                matches!(*k, "name" | "ref" | "layer" | "bridge" | "tunnel")
                    || matches!(
                        root,
                        "lanes"
                            | "turn"
                            | "destination"
                            | "change"
                            | "width"
                            | "placement"
                            | "sidewalk"
                            | "parking"
                            | "shoulder"
                            | "busway"
                            | "bus"
                            | "psv"
                            | "est_width"
                            | "lane_markings"
                            | "footway"
                            | "ramp"
                            | "covered"
                    )
                    || modes(root) != 0
                    || matches!(
                        root,
                        "highway"
                            | "motorroad"
                            | "junction"
                            | "oneway"
                            | "cycleway"
                            | "maxspeed"
                            | "surface"
                            | "smoothness"
                            | "tracktype"
                            | "lit"
                            | "toll"
                            | "timezone"
                            | "barrier"
                            | "area"
                            | "indoor"
                            | "crossing"
                    )
            })
            .map(|&(k, v)| (k.to_owned(), v.to_owned()))
            .chain(roundabout)
            .collect()
    }

    pub fn contextual(self) -> bool {
        self.0
            .iter()
            .any(|&(k, v)| k.ends_with(":conditional") || (modes(k) != 0 && v == "delivery"))
    }

    fn relevant(key: &str, mode: Mode) -> bool {
        let mut keys = key.split(':');
        match keys.next() {
            // Only the general limit binds a car; `maxspeed:hgv`, `maxspeed:advisory` and the
            // like are for other vehicles or are not limits.
            Some("maxspeed") => {
                mode == Mode::Car
                    && matches!(key, "maxspeed" | "maxspeed:forward" | "maxspeed:backward")
            }
            Some("oneway") => keys
                .next()
                .map_or(mode != Mode::Walk, |k| modes(k) & mode.bit() != 0),
            Some(k) => modes(k) & mode.bit() != 0,
            None => false,
        }
    }

    fn evaluate(
        self,
        mode: Mode,
        snapshot: &Snapshot,
        node: bool,
        reverse: bool,
    ) -> Result<Access, ()> {
        let mut updated = Vec::new();
        let tags = if self.conditional() {
            updated.extend_from_slice(self.0);
            for &(k, v) in self.0 {
                let Some(key) = k.strip_suffix(":conditional") else {
                    continue;
                };
                if !Self::relevant(key, mode) {
                    continue;
                }
                if !node && key.ends_with(if reverse { ":forward" } else { ":backward" }) {
                    continue;
                }
                let dir = key
                    .strip_suffix(":forward")
                    .or_else(|| key.strip_suffix(":backward"))
                    .unwrap_or(key);
                if (node && key != dir)
                    || !(modes(dir) != 0
                        || dir == "maxspeed"
                        || key == "oneway"
                        || key.strip_prefix("oneway:").is_some_and(|k| modes(k) != 0))
                {
                    return Err(());
                }
                match snapshot.select(v, self.get("timezone")) {
                    Ok(Some(value)) if supported_value(dir, value) => {
                        updated.retain(|(k, _)| *k != key);
                        updated.push((key, value));
                    }
                    Ok(None) => (),
                    // A speed limit only changes how fast a road is driven, never whether it is
                    // open, so an unknown condition keeps the unconditional limit. Closing the
                    // road instead shut 1,460 km of Romanian motorway tagged `80 @ wet`.
                    _ if dir == "maxspeed" => (),
                    _ => return Err(()),
                }
            }
            Tags(&updated)
        } else {
            self
        };
        if node {
            let permitted =
                tags.allowed(mode, "", tags.barrier() & mode.bit() != 0, snapshot.purpose);
            return Ok(Access {
                speed: [u8::from(permitted == Some(false)); 2],
                ..Access::default()
            });
        }
        Ok(tags.way_access(mode, snapshot.purpose).unwrap_or_default())
    }

    pub(crate) fn resolve(self, mode: Mode, snapshot: &Snapshot, node: bool) -> Access {
        let resolve = |reverse| {
            self.evaluate(mode, snapshot, node, reverse)
                .unwrap_or(Access {
                    unresolved: [true; 2],
                    ..Access::default()
                })
        };
        let mut result = resolve(false);
        if !node && self.conditional() {
            let other = resolve(true);
            result.speed[1] = other.speed[1];
            result.destination[1] = other.destination[1];
            result.unresolved[1] = other.unresolved[1];
            result.limit[1] = other.limit[1];
        }
        result
    }

    // Some(true) denotes a destination-only movement.
    fn allowed(self, mode: Mode, dir: &str, default: bool, purpose: Purpose) -> Option<bool> {
        for &key in hierarchy(mode) {
            let specific = self
                .0
                .iter()
                .find(|t| t.0.strip_prefix(key) == Some(dir) && !dir.is_empty())
                .map(|t| t.1);
            if let Some(value) = specific.or_else(|| self.get(key)) {
                let grant = matches!(
                    value,
                    "yes" | "designated" | "official" | "permissive" | "discouraged"
                );
                // Blanket access on e.g. a staircase does not imply car access.
                if !default && matches!(key, "access" | "vehicle") {
                    return None;
                }
                return match value {
                    "destination" => Some(true),
                    "delivery" if purpose == Purpose::Delivery => Some(false),
                    _ => grant.then_some(false),
                };
            }
        }
        default.then_some(false)
    }

    fn barrier(self) -> u8 {
        match self.get("barrier") {
            None
            | Some(
                "no" | "entrance" | "cattle_grid" | "toll_booth" | "border_control" | "lift_gate"
                | "gate",
            ) => ALL,
            Some("bollard" | "cycle_barrier" | "block" | "bus_trap" | "swing_gate" | "chain") => {
                Mode::Bike.bit() | Mode::Walk.bit()
            }
            Some("stile" | "turnstile" | "kissing_gate") => Mode::Walk.bit(),
            // Kerbs sit where sidewalks meet crossings: a pedestrian steps over any of
            // them, a bike rolls over all but a raised one, a car only over a flush or
            // lowered one (a driveway).
            Some("kerb") => match self.get("kerb") {
                Some("flush" | "lowered" | "no") => ALL,
                Some("raised") => Mode::Walk.bit(),
                _ => Mode::Bike.bit() | Mode::Walk.bit(),
            },
            Some(_) => 0,
        }
    }

    /// Traffic lights and stop signs on a node, as the [`LIGHT`] and [`STOP`] bits of the vertex.
    /// Mappers put them on the approach they face, `forward` or `backward` along the way. One
    /// with no direction holds traffic both ways. Lights of pedestrian crossings are left out:
    /// most stand metres from a junction's own light and would count the same stop twice.
    pub fn controls(self) -> u8 {
        let (bits, key) = match self.get("highway") {
            Some("traffic_signals") => (LIGHT, "traffic_signals:direction"),
            Some("stop") => (STOP, "direction"),
            _ => return 0,
        };
        match self.get(key).or_else(|| self.get("direction")) {
            Some("forward") => bits[0],
            Some("backward") => bits[1],
            _ => bits[0] | bits[1],
        }
    }

    pub fn pass(self) -> u8 {
        if self.contextual() {
            return 0;
        }
        let mut pass = 0;
        for mode in MODES {
            if self.allowed(mode, "", self.barrier() & mode.bit() != 0, Purpose::General)
                == Some(false)
            {
                pass |= mode.bit();
            }
        }
        pass
    }

    fn directions(self, mode: Mode, highway: &str) -> [bool; 2] {
        let override_tag = match mode {
            Mode::Car => self
                .get("oneway:motorcar")
                .or_else(|| self.get("oneway:motor_vehicle"))
                .or_else(|| self.get("oneway:vehicle")),
            Mode::Bike => self
                .get("oneway:bicycle")
                .or_else(|| self.get("oneway:vehicle")),
            Mode::Walk => self.get("oneway:foot"),
        };
        if mode == Mode::Walk && override_tag.is_none() {
            return [true; 2];
        }
        let implied = highway == "motorway" || self.get("junction") == Some("roundabout");
        let mut directions = match override_tag.or_else(|| self.get("oneway")) {
            Some("yes" | "true" | "1") => [true, false],
            Some("-1" | "reverse") => [false, true],
            Some("no" | "false" | "0") => [true, true],
            Some(_) => [false, false],
            None => [true, !implied],
        };
        if mode == Mode::Bike && override_tag.is_none() {
            for &(k, v) in self.0 {
                if matches!(
                    k,
                    "cycleway" | "cycleway:left" | "cycleway:right" | "cycleway:both"
                ) && v.starts_with("opposite")
                {
                    directions = [true, true];
                }
                if matches!(
                    k,
                    "cycleway:left:oneway" | "cycleway:right:oneway" | "cycleway:both:oneway"
                ) {
                    match v {
                        "no" => directions = [true, true],
                        "-1" => directions[1] = true,
                        "yes" => directions[0] = true,
                        _ => (),
                    }
                }
            }
        }
        directions
    }

    fn defaults(self) -> Option<[u8; 3]> {
        let highway = self.get("highway")?;
        if self.get("area") == Some("yes") || self.get("indoor") == Some("yes") {
            return None;
        }
        let mut defaults = match highway {
            // The usual European limit of 130 km/h at `LIMIT_PERCENT`.
            "motorway" => [104, 0, 0],
            "motorway_link" => [50, 0, 0],
            "trunk" => [80, 16, 5],
            "primary" => [65, 16, 5],
            "secondary" => [55, 16, 5],
            "tertiary" | "trunk_link" | "primary_link" | "secondary_link" | "tertiary_link" => {
                [45, 16, 5]
            }
            "residential" | "unclassified" | "road" => [30, 16, 5],
            "service" => [15, 14, 5],
            "living_street" => [10, 12, 5],
            "track" => [12, 11, 5],
            "cycleway" => [0, 18, 0],
            "path" => [0, 12, 5],
            "pedestrian" | "footway" | "bridleway" => [0, 0, 5],
            "steps" => [0, 0, 3],
            _ => return None,
        };
        // A bike may cross the road at a pedestrian crossing, at walking pace unless the
        // crossing is signed for bicycles.
        if highway == "footway"
            && self.get("footway") == Some("crossing")
            && self.get("bicycle").is_none()
        {
            defaults[1] = 6;
        }
        if self.get("motorroad") == Some("yes") {
            defaults[1..].fill(0);
        }
        Some(defaults)
    }

    fn ferry_access(self, mode: Mode, purpose: Purpose) -> Access {
        let mut access = Access::default();
        // Nobody walks against a one-way line.
        let directions = self.directions(if mode == Mode::Walk { Mode::Bike } else { mode }, "");
        for (i, dir) in [":forward", ":backward"].into_iter().enumerate() {
            let boards = self.boards(mode);
            let allowed = match self.get("bicycle") {
                Some("dismount") if mode == Mode::Bike => Some(false),
                _ => self.allowed(mode, dir, boards, purpose),
            };
            if directions[i]
                && let Some(destination) = allowed
            {
                access.speed[i] = self.ferry_kph();
                access.destination[i] = destination;
            }
        }
        access
    }

    fn way_access(self, mode: Mode, purpose: Purpose) -> Option<Access> {
        if self.ferry() {
            return Some(self.ferry_access(mode, purpose));
        }
        let defaults = self.defaults()?;
        let mut access = Access::default();
        let m = mode as usize;
        let directions = self.directions(mode, self.get("highway")?);
        for (i, dir) in [":forward", ":backward"].into_iter().enumerate() {
            if !directions[i] {
                continue;
            }
            let Some(destination) = self.allowed(mode, dir, defaults[m] != 0, purpose) else {
                continue;
            };
            access.destination[i] = destination;
            let mut speed = if defaults[m] > 0 {
                defaults[m]
            } else {
                GRANTED_KPH[m]
            };
            if mode == Mode::Car {
                // `maxspeed:type` names the zone when no limit is tagged, e.g. `RO:urban`.
                let cap = self
                    .get(["maxspeed:forward", "maxspeed:backward"][i])
                    .or_else(|| self.get("maxspeed"))
                    .or_else(|| self.get("maxspeed:type"))
                    .and_then(limit);
                if let Some(cap) = cap {
                    speed = speed.min(cruise(cap));
                    access.limit[i] = cap;
                }
                speed = speed.min(ROUGH_KPH[self.roughness()]);
            }
            access.speed[i] = speed;
        }
        Some(access)
    }

    /// Retain potential directions at import. Every query resolves actual permission.
    pub fn potential(self) -> Option<Speeds> {
        let defaults = if self.ferry() {
            [self.ferry_kph(); 3]
        } else {
            self.defaults()?
        };
        let mut speeds = [[0; 3]; 2];
        for mode in MODES {
            let m = mode as usize;
            let mut possible = self.way_access(mode, Purpose::Delivery)?.speed;
            if self.0.iter().any(|(k, _)| {
                k.strip_suffix(":conditional")
                    .is_some_and(|k| Self::relevant(k, mode))
            }) {
                possible = [defaults[m].max(1); 2];
            }
            for i in 0..2 {
                speeds[i][m] = possible[i];
            }
        }
        (speeds != [[0; 3]; 2]).then_some(speeds)
    }

    #[cfg(test)]
    fn speeds(self) -> Option<Speeds> {
        let mut speeds = [[0; 3]; 2];
        for mode in MODES {
            let access = self.resolve(mode, &Snapshot::default(), false);
            for (i, row) in speeds.iter_mut().enumerate() {
                if !access.destination[i] {
                    row[mode as usize] = access.speed[i];
                }
            }
        }
        (speeds != [[0; 3]; 2]).then_some(speeds)
    }
}

fn supported_value(key: &str, value: &str) -> bool {
    match key {
        "maxspeed" => limit(value).is_some(),
        k if k.starts_with("oneway") => matches!(
            value,
            "yes" | "true" | "1" | "-1" | "reverse" | "no" | "false" | "0"
        ),
        _ => matches!(
            value,
            "yes"
                | "designated"
                | "official"
                | "permissive"
                | "discouraged"
                | "destination"
                | "delivery"
                | "no"
                | "private"
                | "dismount"
                | "use_sidepath"
        ),
    }
}

/// The minutes in a `duration`: `20`, `1:30`, `01:30:00` or `PT1H30M`.
fn minutes(value: &str) -> Option<f64> {
    let number = |v: &str| v.parse::<u32>().ok().map(f64::from);
    let value = value.trim();
    let total = if let Some(mut rest) = value.strip_prefix("PT") {
        let mut total = 0.;
        while !rest.is_empty() {
            let end = rest.find(|c: char| !c.is_ascii_digit())?;
            let minutes = match &rest[end..=end] {
                "H" => 60.,
                "M" => 1.,
                "S" => 1. / 60.,
                _ => return None,
            };
            total += number(&rest[..end])? * minutes;
            rest = &rest[end + 1..];
        }
        total
    } else {
        match value.split(':').collect::<Vec<_>>()[..] {
            [m] => number(m)?,
            [h, m] => number(h)? * 60. + number(m)?,
            [h, m, s] => number(h)? * 60. + number(m)? + number(s)? / 60.,
            _ => return None,
        }
    };
    (total > 0.).then_some(total)
}

fn limit(value: &str) -> Option<u8> {
    let value = value.trim();
    if value == "walk" {
        return Some(5);
    }
    if let Some(kmh) = zone_limit(value) {
        return Some(kmh);
    }
    let kmh = if let Some(mph) = value.strip_suffix("mph") {
        mph.trim().parse::<f64>().ok()? * 1.609_344
    } else {
        value.trim_end_matches("km/h").trim().parse().ok()?
    };
    (kmh.is_finite() && kmh >= 0.).then_some(kmh as u8)
}

/// Statutory car limits in km/h for OSM zone codes such as `RO:urban`, for Romania and its
/// neighbours and the countries of the other extracts we route on. A code missing here, or one
/// without a general limit such as `DE:motorway`, leaves the class speed uncapped.
fn zone_limit(code: &str) -> Option<u8> {
    let (country, zone) = code.split_once(':')?;
    let kmh = match (country, zone) {
        (_, "living_street") => 20,
        (_, "urban") => 50,
        ("RO" | "HU" | "BG" | "MD" | "UA" | "IT", "rural") => 90,
        ("RS" | "FR", "rural") => 80,
        ("DE" | "AT", "rural") | ("RO" | "RS", "trunk") => 100,
        ("HU" | "IT", "trunk") => 110,
        ("RO" | "RS" | "HU" | "UA" | "AT" | "FR" | "IT", "motorway") => 130,
        ("BG", "motorway") => 140,
        _ => return None,
    };
    Some(kmh)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::TripContext;

    #[test]
    fn rough_roads_are_driven_slower() {
        let car = |tags: &[(&str, &str)]| Tags(tags).speeds().map(|s| s[0][0]);
        assert_eq!(
            car(&[("highway", "secondary"), ("surface", "asphalt")]),
            Some(55)
        );
        assert_eq!(
            car(&[("highway", "secondary"), ("surface", "compacted")]),
            Some(50)
        );
        assert_eq!(
            car(&[("highway", "secondary"), ("surface", "gravel")]),
            Some(40)
        );
        assert_eq!(
            car(&[("highway", "secondary"), ("surface", "dirt")]),
            Some(25)
        );
        assert_eq!(
            car(&[("highway", "secondary"), ("smoothness", "horrible")]),
            Some(25)
        );
        assert_eq!(
            car(&[("highway", "track"), ("tracktype", "grade1")]),
            Some(12)
        );
        let bike = Tags(&[("highway", "secondary"), ("surface", "dirt")]).speeds();
        assert_eq!(bike.map(|s| s[0][1]), Some(16));
    }

    #[test]
    fn cars_average_a_share_of_the_limit() {
        let car = |highway, limit| {
            let tags = [("highway", highway), ("maxspeed", limit)];
            Tags(&tags).speeds().map(|s| s[0][0])
        };
        assert_eq!(car("motorway", "130"), Some(104));
        assert_eq!(car("motorway", "100"), Some(80));
        assert_eq!(car("primary", "50"), Some(40));
        // The class speed is already an average, so a high limit does not lower it.
        assert_eq!(car("primary", "90"), Some(65));
        // A tiny limit slows a road without closing it.
        assert_eq!(car("service", "1"), Some(1));
    }

    #[test]
    fn zone_codes_cap_car_speeds() {
        let car = |tags: &[(&str, &str)]| Tags(tags).speeds().map(|s| s[0][0]);
        assert_eq!(
            car(&[("highway", "primary"), ("maxspeed", "RO:urban")]),
            Some(40)
        );
        assert_eq!(
            car(&[("highway", "trunk"), ("maxspeed", "RO:urban")]),
            Some(40)
        );
        assert_eq!(
            car(&[("highway", "trunk"), ("maxspeed", "RO:trunk")]),
            Some(80)
        );
        assert_eq!(
            car(&[("highway", "motorway"), ("maxspeed", "BG:motorway")]),
            Some(104)
        );
        assert_eq!(
            car(&[("highway", "primary"), ("maxspeed:type", "RO:urban")]),
            Some(40)
        );
        // A tagged number wins over the zone.
        let tagged = [
            ("highway", "primary"),
            ("maxspeed", "60"),
            ("maxspeed:type", "RO:urban"),
        ];
        assert_eq!(car(&tagged), Some(48));
        assert_eq!(
            car(&[("highway", "motorway"), ("maxspeed", "DE:motorway")]),
            Some(104)
        );
        assert_eq!(
            car(&[("highway", "primary"), ("maxspeed", "XX:urban")]),
            Some(40)
        );
        assert_eq!(
            car(&[("highway", "primary"), ("maxspeed", "XX:rural")]),
            Some(65)
        );
    }

    #[test]
    fn specificity_direction_and_speed() {
        let tags = Tags(&[
            ("highway", "primary"),
            ("access", "private"),
            ("vehicle", "yes"),
            ("bicycle:backward", "no"),
            ("motor_vehicle", "no"),
            ("motorcar", "yes"),
            ("maxspeed", "50"),
            ("maxspeed:forward", "20 mph"),
        ]);
        assert_eq!(tags.speeds(), Some([[26, 16, 0], [40, 0, 0]]));
        assert_eq!(
            Tags(&[("highway", "steps"), ("bicycle", "dismount")]).speeds(),
            Some([[0, 0, 3]; 2])
        );
        assert_eq!(
            Tags(&[("highway", "service"), ("access", "destination")]).speeds(),
            None
        );
        assert_eq!(
            Tags(&[("highway", "service"), ("access:conditional", "no @ (wet)")]).speeds(),
            None
        );
    }

    #[test]
    fn roundabout_and_mode_specific_direction() {
        let tags = Tags(&[
            ("highway", "residential"),
            ("junction", "roundabout"),
            ("oneway:bicycle", "no"),
            ("oneway:foot", "-1"),
        ]);
        assert_eq!(tags.speeds(), Some([[30, 16, 0], [0, 16, 5]]));
        let tags = Tags(&[
            ("highway", "residential"),
            ("oneway", "yes"),
            ("cycleway", "opposite_lane"),
        ]);
        assert_eq!(tags.speeds(), Some([[30, 16, 5], [0, 16, 5]]));
        assert_eq!(
            Tags(&[("highway", "motorway")]).speeds(),
            Some([[104, 0, 0], [0; 3]])
        );
    }

    #[test]
    fn a_roundabout_spelt_the_old_way_is_kept_as_a_junction() {
        let kept = |tags: &[(&str, &str)]| {
            let facts = Tags(tags).facts();
            facts.view().get("junction").map(str::to_owned)
        };
        let road = ("highway", "secondary");
        let old = ("roundabout", "yes");
        assert_eq!(kept(&[road, old]).as_deref(), Some("roundabout"));
        assert_eq!(kept(&[road, ("roundabout", "no")]), None);
        // The usual tag says more precisely what it is.
        let circular = kept(&[road, old, ("junction", "circular")]);
        assert_eq!(circular.as_deref(), Some("circular"));
    }

    #[test]
    fn bikes_cross_at_pedestrian_crossings() {
        let crossing = [("highway", "footway"), ("footway", "crossing")];
        assert_eq!(Tags(&crossing).speeds(), Some([[0, 6, 5], [0, 6, 5]]));
        let signed = [crossing[0], crossing[1], ("bicycle", "yes")];
        assert_eq!(Tags(&signed).speeds(), Some([[0, 10, 5], [0, 10, 5]]));
        let banned = [crossing[0], crossing[1], ("bicycle", "no")];
        assert_eq!(Tags(&banned).speeds(), Some([[0, 0, 5], [0, 0, 5]]));
        let sidewalk = [("highway", "footway"), ("footway", "sidewalk")];
        assert_eq!(Tags(&sidewalk).speeds(), Some([[0, 0, 5], [0, 0, 5]]));
    }
    #[test]
    fn controls_face_the_tagged_direction() {
        let light = ("highway", "traffic_signals");
        assert_eq!(Tags(&[light]).controls(), LIGHT[0] | LIGHT[1]);
        let backward = [light, ("traffic_signals:direction", "backward")];
        assert_eq!(Tags(&backward).controls(), LIGHT[1]);
        let stop = [("highway", "stop"), ("direction", "forward")];
        assert_eq!(Tags(&stop).controls(), STOP[0]);
        let crossing = [("highway", "crossing"), ("crossing", "traffic_signals")];
        assert_eq!(Tags(&crossing).controls(), 0);
    }
    #[test]
    fn barrier_exceptions() {
        let tags = Tags(&[("barrier", "gate"), ("access", "private"), ("foot", "yes")]);
        assert_eq!(tags.pass(), Mode::Walk.bit());
        assert_eq!(Tags(&[("barrier", "wall")]).pass(), 0);
    }
    #[test]
    fn kerbs_pass_by_height() {
        let kerb = |k: &'static str| Tags(&[("barrier", "kerb"), ("kerb", k)]).pass();
        assert_eq!(kerb("lowered"), ALL);
        assert_eq!(kerb("flush"), ALL);
        assert_eq!(kerb("raised"), Mode::Walk.bit());
        assert_eq!(
            Tags(&[("barrier", "kerb")]).pass(),
            Mode::Bike.bit() | Mode::Walk.bit()
        );
    }
    #[test]
    fn ferries_take_who_their_tags_say() {
        let takes = |tags: &[(&str, &str)]| {
            let all = [&[("route", "ferry"), ("ferry:kph", "20")], tags].concat();
            let resolve = |mode| Tags(&all).resolve(mode, &Snapshot::default(), false);
            MODES.map(|mode| resolve(mode).speed == [20; 2])
        };
        assert_eq!(takes(&[]), [true; 3]);
        assert_eq!(takes(&[("foot", "yes")]), [false, false, true]);
        assert_eq!(
            takes(&[("foot", "yes"), ("bicycle", "yes")]),
            [false, true, true]
        );
        assert_eq!(
            takes(&[("foot", "yes"), ("bicycle", "dismount")]),
            [false, true, true]
        );
        assert_eq!(
            takes(&[("foot", "yes"), ("motor_vehicle", "yes")]),
            [true; 3]
        );
        assert_eq!(takes(&[("motor_vehicle", "no")]), [false, true, true]);
        assert_eq!(
            takes(&[("motorcar", "yes"), ("foot", "no")]),
            [true, true, false]
        );
        assert_eq!(
            takes(&[("vehicle", "no"), ("foot", "yes")]),
            [false, false, true]
        );
        assert_eq!(takes(&[("access", "private")]), [false; 3]);
        let oneway = Tags(&[("route", "ferry"), ("oneway", "yes")]);
        let walk = oneway.resolve(Mode::Walk, &Snapshot::default(), false);
        assert_eq!(walk.speed, [10, 0]);
        // Bus routes and the like are not ferries, and a road keeps only its own tags.
        let road = Tags(&[("highway", "primary"), ("route", "bus")]);
        assert_eq!(road.facts().view().keys().collect::<Vec<_>>(), ["highway"]);
        let both = Tags(&[("highway", "primary"), ("route", "ferry")]);
        assert_eq!(both.facts().view().keys().collect::<Vec<_>>(), ["route"]);
    }

    #[test]
    fn a_crossing_takes_its_duration_unless_that_makes_no_sense() {
        let crossing = |km: f64, duration: &str| {
            let tags = [("route", "ferry"), ("duration", duration)];
            let [(_, kph), (_, wait)] = Tags(&tags).crossing((km * 1e6) as u64);
            (kph.parse::<u8>().unwrap(), wait.parse::<u8>().unwrap())
        };
        // Dover to Calais.
        assert_eq!(crossing(42., "01:30"), (28, 30));
        for same in ["1:30", "90", "01:30:00", "PT1H30M", "PT90M"] {
            assert_eq!(crossing(42., same), (28, 30), "{same}");
        }
        assert_eq!(crossing(4., "00:20"), (12, 20));
        // A cable ferry, slower than walking.
        assert_eq!(crossing(0.05, "00:05"), (1, 5));
        // Seconds taken for hours, a part of a longer line, and nonsense.
        assert_eq!(crossing(60., "00:00:15"), (30, 30));
        assert_eq!(crossing(2., "05:00"), (10, 12));
        for unknown in ["", "0", "1,5", "PT", "PT5", "P1D", "soon", "::"] {
            assert_eq!(crossing(20., unknown), (20, 30), "{unknown}");
        }
    }

    #[test]
    fn unknown_speed_conditions_keep_the_road_open_at_its_usual_limit() {
        let trunk = |k: &'static str, v: &'static str| {
            [
                ("highway", "trunk"),
                ("oneway", "yes"),
                ("maxspeed", "70"),
                (k, v),
            ]
        };
        let wet = TripContext {
            wet: Some(true),
            ..TripContext::default()
        };
        let wet = wet.snapshot().unwrap();
        let unknown = Snapshot::default();
        let car = |tags: &[(&str, &str)], snapshot: &Snapshot| {
            let access = Tags(tags).resolve(Mode::Car, snapshot, false);
            (access.speed, access.unresolved)
        };
        let limit = trunk("maxspeed:conditional", "50 @ wet");
        assert_eq!(car(&limit, &unknown), ([56, 0], [false; 2]));
        assert_eq!(car(&limit, &wet), ([40, 0], [false; 2]));
        let snow = trunk("maxspeed:conditional", "40 @ snow");
        assert_eq!(car(&snow, &wet), ([56, 0], [false; 2]));
        let truck = trunk("maxspeed:hgv:conditional", "30 @ (maxweightrating>7.5)");
        assert_eq!(car(&truck, &unknown), ([56, 0], [false; 2]));
        // Access conditions stay conservative: unknown still closes.
        let access = trunk("access:conditional", "no @ wet");
        assert_eq!(car(&access, &unknown), ([0, 0], [true; 2]));
    }

    #[test]
    fn posted_limits_follow_direction_zone_and_condition() {
        let limit = |tags: &[(&str, &str)], mode, snapshot: &Snapshot| {
            Tags(tags).resolve(mode, snapshot, false).limit
        };
        let unknown = Snapshot::default();
        let car = |tags: &[(&str, &str)]| limit(tags, Mode::Car, &unknown);
        let road = ("highway", "primary");
        assert_eq!(car(&[road, ("maxspeed", "50")]), [50; 2]);
        assert_eq!(car(&[road, ("maxspeed", "RO:urban")]), [50; 2]);
        assert_eq!(car(&[road, ("maxspeed:type", "RO:rural")]), [90; 2]);
        let split = [road, ("maxspeed", "50"), ("maxspeed:backward", "30")];
        assert_eq!(car(&split), [50, 30]);
        // Unknown stays unknown instead of falling back to the class speed.
        assert_eq!(car(&[road]), [0; 2]);
        assert_eq!(car(&[road, ("maxspeed", "signals")]), [0; 2]);
        assert_eq!(car(&[road, ("maxspeed", "DE:motorway")]), [0; 2]);
        // A rough surface slows the car but does not change the sign.
        let rough = [road, ("maxspeed", "90"), ("surface", "dirt")];
        assert_eq!(car(&rough), [90; 2]);
        assert_eq!(
            limit(&[road, ("maxspeed", "50")], Mode::Bike, &unknown),
            [0; 2]
        );
        let wet = TripContext {
            wet: Some(true),
            ..TripContext::default()
        };
        let backward = [
            road,
            ("maxspeed", "90"),
            ("maxspeed:backward:conditional", "60 @ wet"),
        ];
        assert_eq!(car(&backward), [90; 2]);
        assert_eq!(
            limit(&backward, Mode::Car, &wet.snapshot().unwrap()),
            [90, 60]
        );
    }

    #[test]
    fn unresolved_direction_keeps_the_other_direction_and_modes_open() {
        let tags = Tags(&[
            ("highway", "residential"),
            ("motorcar:forward:conditional", "no @ (PH)"),
        ]);
        let car = tags.resolve(Mode::Car, &Snapshot::default(), false);
        assert_eq!(car.speed, [0, 30]);
        assert_eq!(car.unresolved, [true, false]);
        let bike = tags.resolve(Mode::Bike, &Snapshot::default(), false);
        assert_eq!(bike.speed, [16, 16]);
        assert_eq!(bike.unresolved, [false, false]);
    }
}
