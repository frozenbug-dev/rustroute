//! Conservative static defaults. Speed zero means unavailable.
use rustroute_core::{ALL, Mode, Speeds};

#[derive(Clone, Copy)]
pub(super) struct Tags<'a>(pub &'a [(&'a str, &'a str)]);

pub(super) const MODES: [Mode; 3] = [Mode::Car, Mode::Bike, Mode::Walk];

pub(super) fn modes(key: &str) -> u8 {
    match key {
        "motorcar" | "motor_vehicle" => Mode::Car.bit(),
        "bicycle" => Mode::Bike.bit(),
        "foot" => Mode::Walk.bit(),
        "vehicle" => Mode::Bike.bit() | Mode::Car.bit(),
        "access" => ALL,
        _ => 0,
    }
}

fn hierarchy(mode: Mode) -> &'static [&'static str] {
    match mode {
        Mode::Car => &["motorcar", "motor_vehicle", "vehicle", "access"],
        Mode::Bike => &["bicycle", "vehicle", "access"],
        Mode::Walk => &["foot", "access"],
    }
}

impl<'a> Tags<'a> {
    pub(super) fn get(self, key: &str) -> Option<&'a str> {
        self.0.iter().find(|t| t.0 == key).map(|t| t.1)
    }

    pub(super) fn conditional(self) -> bool {
        self.0.iter().any(|t| t.0.ends_with(":conditional"))
    }

    // A conditional grant or ban cannot safely be evaluated without a clock.
    fn uncertain(self, mode: Mode) -> bool {
        self.0.iter().any(|(key, _)| {
            let Some(prefix) = key.strip_suffix(":conditional") else {
                return false;
            };
            let mut keys = prefix.split(':');
            match keys.next() {
                Some("maxspeed") => mode == Mode::Car,
                Some("oneway") => keys
                    .next()
                    .map_or(mode != Mode::Walk, |k| modes(k) & mode.bit() != 0),
                Some(k) => modes(k) & mode.bit() != 0,
                None => false,
            }
        })
    }

    fn allowed(self, mode: Mode, dir: &str, default: bool) -> bool {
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
                return grant && (default || !matches!(key, "access" | "vehicle"));
            }
        }
        default
    }

    pub(super) fn pass(self) -> u8 {
        let defaults = match self.get("barrier") {
            None
            | Some(
                "no" | "entrance" | "cattle_grid" | "toll_booth" | "border_control" | "lift_gate"
                | "gate",
            ) => ALL,
            Some("bollard" | "cycle_barrier" | "block" | "bus_trap" | "swing_gate" | "chain") => {
                Mode::Bike.bit() | Mode::Walk.bit()
            }
            Some("stile" | "turnstile" | "kissing_gate") => Mode::Walk.bit(),
            Some(_) => 0,
        };
        let mut pass = 0;
        for mode in MODES {
            if !self.uncertain(mode) && self.allowed(mode, "", defaults & mode.bit() != 0) {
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

    pub(super) fn speeds(self) -> Option<Speeds> {
        let highway = self.get("highway")?;
        if self.get("area") == Some("yes") || self.get("indoor") == Some("yes") {
            return None;
        }
        let mut defaults = match highway {
            "motorway" => [105, 0, 0],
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
        if self.get("motorroad") == Some("yes") {
            defaults[1..].fill(0);
        }
        let mut speeds = [[0; 3]; 2];
        for mode in MODES {
            if self.uncertain(mode) {
                continue;
            }
            let m = mode as usize;
            let directions = self.directions(mode, highway);
            for (i, dir) in [":forward", ":backward"].into_iter().enumerate() {
                if !directions[i] || !self.allowed(mode, dir, defaults[m] != 0) {
                    continue;
                }
                let mut speed = if defaults[m] > 0 {
                    defaults[m]
                } else {
                    [10, 10, 5][m]
                };
                if mode == Mode::Car {
                    let cap = self
                        .get(["maxspeed:forward", "maxspeed:backward"][i])
                        .or_else(|| self.get("maxspeed"))
                        .and_then(limit);
                    if let Some(cap) = cap {
                        speed = speed.min(cap);
                    }
                }
                speeds[i][m] = speed;
            }
        }
        (speeds != [[0; 3]; 2]).then_some(speeds)
    }
}

fn limit(value: &str) -> Option<u8> {
    let value = value.trim();
    if value == "walk" {
        return Some(5);
    }
    let kmh = if let Some(mph) = value.strip_suffix("mph") {
        mph.trim().parse::<f64>().ok()? * 1.609_344
    } else {
        value.trim_end_matches("km/h").trim().parse().ok()?
    };
    (kmh.is_finite() && kmh >= 0.).then_some(kmh as u8)
}

#[cfg(test)]
mod tests {
    use super::*;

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
        assert_eq!(tags.speeds(), Some([[32, 16, 0], [50, 0, 0]]));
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
            Some([[105, 0, 0], [0; 3]])
        );
    }

    #[test]
    fn barrier_exceptions() {
        let tags = Tags(&[("barrier", "gate"), ("access", "private"), ("foot", "yes")]);
        assert_eq!(tags.pass(), Mode::Walk.bit());
        assert_eq!(Tags(&[("barrier", "wall")]).pass(), 0);
    }
}
