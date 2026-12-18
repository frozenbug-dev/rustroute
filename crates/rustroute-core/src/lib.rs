//! Core types for rustroute: the routing graph and its building blocks.

/// A WGS84 coordinate, stored as fixed-point degrees × 10⁷ (the OSM PBF resolution).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Coord {
    pub lat_e7: i32,
    pub lon_e7: i32,
}

impl Coord {
    pub fn from_degrees(lat: f64, lon: f64) -> Self {
        Self {
            lat_e7: (lat * 1e7).round() as i32,
            lon_e7: (lon * 1e7).round() as i32,
        }
    }

    pub fn lat(self) -> f64 {
        f64::from(self.lat_e7) * 1e-7
    }

    pub fn lon(self) -> f64 {
        f64::from(self.lon_e7) * 1e-7
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn coord_round_trips() {
        let c = Coord::from_degrees(43.737_9, 7.424_6);
        assert!((c.lat() - 43.737_9).abs() < 1e-7);
        assert!((c.lon() - 7.424_6).abs() < 1e-7);
    }
}
