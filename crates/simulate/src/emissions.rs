//! Fuel and CO2 from link speeds.
//!
//! This is an average-speed model: the CO2 per kilometre of a vehicle is a
//! function of its mean speed over a link, high in stop-and-go traffic,
//! lowest near 65 km/h and rising again at motorway speeds. The default
//! curves are round figures for a present-day fleet, for comparing
//! scenarios. They are not certified emission factors.

use netweevil_core::TravelMode;
use serde::{Deserialize, Serialize};

/// `co2_g_per_km = scale * (a / v + b + c * v^2)` with `v` in km/h.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct EmissionModel {
    pub a: f64,
    pub b: f64,
    pub c: f64,
    pub scale: f64,
    /// Grams of CO2 from one litre of fuel.
    pub co2_g_per_litre: f64,
}

const PETROL_CO2_G_PER_LITRE: f64 = 2392.0;
const DIESEL_CO2_G_PER_LITRE: f64 = 2640.0;

impl EmissionModel {
    pub const NAME: &'static str = "average_speed_v1";

    /// Passenger car: about 250 g/km at 15 km/h, 169 g/km at 65 km/h and
    /// 190 g/km at 120 km/h.
    pub const CAR: Self = Self {
        a: 1844.7,
        b: 126.26,
        c: 0.003_358_6,
        scale: 1.0,
        co2_g_per_litre: PETROL_CO2_G_PER_LITRE,
    };

    /// The model of a travel mode. Bicycles and pedestrians have none.
    pub fn for_mode(mode: TravelMode) -> Option<Self> {
        let scaled = |scale: f64, co2_g_per_litre: f64| Self {
            scale,
            co2_g_per_litre,
            ..Self::CAR
        };
        match mode {
            TravelMode::Car | TravelMode::Taxi => Some(Self::CAR),
            TravelMode::Hgv => Some(scaled(4.0, DIESEL_CO2_G_PER_LITRE)),
            TravelMode::Bus => Some(scaled(5.0, DIESEL_CO2_G_PER_LITRE)),
            TravelMode::Motorcycle => Some(scaled(0.6, PETROL_CO2_G_PER_LITRE)),
            TravelMode::Moped => Some(scaled(0.35, PETROL_CO2_G_PER_LITRE)),
            TravelMode::Bicycle | TravelMode::Foot => None,
        }
    }

    pub fn co2_g_per_km(&self, speed_kph: f64) -> f64 {
        let v = speed_kph.clamp(5.0, 130.0);
        self.scale * (self.a / v + self.b + self.c * v * v)
    }

    /// CO2 in grams and fuel in litres of one traversal.
    pub fn for_traversal(&self, length_m: f64, travel_s: f64) -> (f64, f64) {
        if length_m <= 0.0 {
            return (0.0, 0.0);
        }
        let speed_kph = if travel_s > 0.0 {
            length_m / travel_s * 3.6
        } else {
            130.0
        };
        let co2_g = self.co2_g_per_km(speed_kph) * length_m / 1000.0;
        (co2_g, co2_g / self.co2_g_per_litre)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EmissionSummary {
    /// Name of the emission model.
    pub model: String,
    pub co2_kg: f64,
    pub fuel_l: f64,
    pub fleets: Vec<FleetEmissions>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FleetEmissions {
    pub fleet_id: String,
    pub vehicle_km: f64,
    pub co2_kg: f64,
    pub fuel_l: f64,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn car_curve_is_lowest_at_moderate_speed() {
        let car = EmissionModel::CAR;
        let at = |v| car.co2_g_per_km(v);
        assert!((at(15.0) - 250.0).abs() < 1.0);
        assert!((at(120.0) - 190.0).abs() < 1.0);
        assert!(at(65.0) < at(30.0) && at(65.0) < at(110.0));
        // Below 5 km/h the rate stays at the 5 km/h value.
        assert_eq!(at(1.0), at(5.0));
        let (co2_g, fuel_l) = car.for_traversal(1000.0, 60.0);
        assert!((co2_g - at(60.0)).abs() < 1e-9);
        assert!((fuel_l - co2_g / 2392.0).abs() < 1e-12);
        assert!(EmissionModel::for_mode(TravelMode::Bicycle).is_none());
        assert!(
            EmissionModel::for_mode(TravelMode::Hgv)
                .unwrap()
                .co2_g_per_km(60.0)
                > 3.0 * at(60.0)
        );
    }
}
