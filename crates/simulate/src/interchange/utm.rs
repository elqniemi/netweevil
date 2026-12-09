//! WGS84 to UTM and back (Krueger series, error below a centimetre inside
//! a zone).

use serde::{Deserialize, Serialize};

const A: f64 = 6_378_137.0;
const F: f64 = 1.0 / 298.257_223_563;
const K0: f64 = 0.9996;
const FALSE_EASTING: f64 = 500_000.0;
const FALSE_NORTHING_SOUTH: f64 = 10_000_000.0;

/// A UTM zone on WGS84.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Utm {
    pub zone: u8,
    pub north: bool,
}

impl Utm {
    /// The zone that contains the point.
    pub fn for_point(lon: f64, lat: f64) -> Self {
        let zone = (((lon + 180.0) / 6.0).floor() as i32).rem_euclid(60) + 1;
        Self {
            zone: zone as u8,
            north: lat >= 0.0,
        }
    }

    pub fn epsg(&self) -> u32 {
        if self.north {
            32600 + self.zone as u32
        } else {
            32700 + self.zone as u32
        }
    }

    /// The zone of `EPSG:326xx` or `EPSG:327xx`, with or without the prefix.
    pub fn from_epsg(text: &str) -> Option<Self> {
        let code: u32 = text
            .trim()
            .trim_start_matches("EPSG:")
            .trim_start_matches("epsg:")
            .parse()
            .ok()?;
        match code {
            32601..=32660 => Some(Self {
                zone: (code - 32600) as u8,
                north: true,
            }),
            32701..=32760 => Some(Self {
                zone: (code - 32700) as u8,
                north: false,
            }),
            _ => None,
        }
    }

    fn central_meridian(&self) -> f64 {
        (self.zone as f64 * 6.0 - 183.0).to_radians()
    }

    /// Easting and northing in metres.
    pub fn forward(&self, lon: f64, lat: f64) -> (f64, f64) {
        let n = F / (2.0 - F);
        let radius = A / (1.0 + n) * (1.0 + n * n / 4.0 + n.powi(4) / 64.0);
        let alpha = [
            n / 2.0 - 2.0 * n * n / 3.0 + 5.0 * n.powi(3) / 16.0,
            13.0 * n * n / 48.0 - 3.0 * n.powi(3) / 5.0,
            61.0 * n.powi(3) / 240.0,
        ];
        let phi = lat.to_radians();
        let lambda = lon.to_radians() - self.central_meridian();
        let c = 2.0 * n.sqrt() / (1.0 + n);
        let t = (phi.sin().atanh() - c * (c * phi.sin()).atanh()).sinh();
        let xi = t.atan2(lambda.cos());
        let eta = (lambda.sin() / (1.0 + t * t).sqrt()).atanh();
        let mut easting = eta;
        let mut northing = xi;
        for (index, alpha) in alpha.iter().enumerate() {
            let j = 2.0 * (index as f64 + 1.0);
            easting += alpha * (j * xi).cos() * (j * eta).sinh();
            northing += alpha * (j * xi).sin() * (j * eta).cosh();
        }
        let false_northing = if self.north {
            0.0
        } else {
            FALSE_NORTHING_SOUTH
        };
        (
            FALSE_EASTING + K0 * radius * easting,
            false_northing + K0 * radius * northing,
        )
    }

    /// Longitude and latitude in degrees.
    pub fn inverse(&self, easting: f64, northing: f64) -> (f64, f64) {
        let n = F / (2.0 - F);
        let radius = A / (1.0 + n) * (1.0 + n * n / 4.0 + n.powi(4) / 64.0);
        let beta = [
            n / 2.0 - 2.0 * n * n / 3.0 + 37.0 * n.powi(3) / 96.0,
            n * n / 48.0 + n.powi(3) / 15.0,
            17.0 * n.powi(3) / 480.0,
        ];
        let delta = [
            2.0 * n - 2.0 * n * n / 3.0 - 2.0 * n.powi(3),
            7.0 * n * n / 3.0 - 8.0 * n.powi(3) / 5.0,
            56.0 * n.powi(3) / 15.0,
        ];
        let false_northing = if self.north {
            0.0
        } else {
            FALSE_NORTHING_SOUTH
        };
        let xi = (northing - false_northing) / (K0 * radius);
        let eta = (easting - FALSE_EASTING) / (K0 * radius);
        let mut xi_p = xi;
        let mut eta_p = eta;
        for (index, beta) in beta.iter().enumerate() {
            let j = 2.0 * (index as f64 + 1.0);
            xi_p -= beta * (j * xi).sin() * (j * eta).cosh();
            eta_p -= beta * (j * xi).cos() * (j * eta).sinh();
        }
        let chi = (xi_p.sin() / eta_p.cosh()).asin();
        let mut phi = chi;
        for (index, delta) in delta.iter().enumerate() {
            let j = 2.0 * (index as f64 + 1.0);
            phi += delta * (j * chi).sin();
        }
        let lambda = self.central_meridian() + eta_p.sinh().atan2(xi_p.cos());
        (lambda.to_degrees(), phi.to_degrees())
    }
}

/// Coordinates of an interchange file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CoordSystem {
    /// x is the longitude and y the latitude, in degrees.
    Wgs84,
    Utm(Utm),
}

impl CoordSystem {
    /// `EPSG:4326`, or the UTM zone of an `EPSG:326xx`/`EPSG:327xx` code.
    pub fn from_epsg(text: &str) -> Option<Self> {
        let code = text.trim();
        if code.eq_ignore_ascii_case("EPSG:4326") || code == "4326" || code == "WGS84" {
            return Some(Self::Wgs84);
        }
        Utm::from_epsg(code).map(Self::Utm)
    }

    pub fn epsg(&self) -> String {
        match self {
            Self::Wgs84 => "EPSG:4326".to_string(),
            Self::Utm(utm) => format!("EPSG:{}", utm.epsg()),
        }
    }

    pub fn forward(&self, lon: f64, lat: f64) -> (f64, f64) {
        match self {
            Self::Wgs84 => (lon, lat),
            Self::Utm(utm) => utm.forward(lon, lat),
        }
    }

    pub fn inverse(&self, x: f64, y: f64) -> (f64, f64) {
        match self {
            Self::Wgs84 => (x, y),
            Self::Utm(utm) => utm.inverse(x, y),
        }
    }

    /// Decimals that keep a centimetre.
    pub(crate) fn decimals(&self) -> usize {
        match self {
            Self::Wgs84 => 7,
            Self::Utm(_) => 2,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn utm_matches_known_points_and_inverts() {
        let utm = Utm::for_point(10.0, 50.0);
        assert_eq!((utm.zone, utm.north, utm.epsg()), (32, true, 32632));
        let (easting, northing) = utm.forward(10.0, 50.0);
        assert!((easting - 571_666.4).abs() < 2.0, "easting {easting}");
        assert!((northing - 5_539_109.8).abs() < 2.0, "northing {northing}");
        let (easting, northing) = utm.forward(9.0, 0.0);
        assert!((easting - 500_000.0).abs() < 1e-6 && northing.abs() < 1e-6);

        for (lon, lat) in [
            (6.5665, 53.2194),
            (4.9, 52.37),
            (-73.98, 40.75),
            (151.2, -33.87),
        ] {
            let utm = Utm::for_point(lon, lat);
            let (x, y) = utm.forward(lon, lat);
            let (back_lon, back_lat) = utm.inverse(x, y);
            assert!((back_lon - lon).abs() < 1e-7 && (back_lat - lat).abs() < 1e-7);
            assert_eq!(Utm::from_epsg(&format!("EPSG:{}", utm.epsg())), Some(utm));
        }
        assert_eq!(
            CoordSystem::from_epsg("EPSG:4326"),
            Some(CoordSystem::Wgs84)
        );
    }
}
