//! The functions whose last digit differs between platforms.
//!
//! IEEE 754 fixes the result of `+ - * /` and `sqrt`, but not of `ln`, `sin`
//! or `exp`: each C library rounds them in its own way. The demand of a run
//! depends on them. [`Math::Portable`] uses one software implementation
//! everywhere, so that a run gives the same bytes on every platform.

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum Math {
    /// The functions of the platform.
    #[default]
    Platform,
    Portable,
}

impl Math {
    pub(crate) fn ln(self, x: f64) -> f64 {
        match self {
            Self::Platform => x.ln(),
            Self::Portable => libm::log(x),
        }
    }

    pub(crate) fn exp(self, x: f64) -> f64 {
        match self {
            Self::Platform => x.exp(),
            Self::Portable => libm::exp(x),
        }
    }

    pub(crate) fn sin(self, x: f64) -> f64 {
        match self {
            Self::Platform => x.sin(),
            Self::Portable => libm::sin(x),
        }
    }

    pub(crate) fn cos(self, x: f64) -> f64 {
        match self {
            Self::Platform => x.cos(),
            Self::Portable => libm::cos(x),
        }
    }

    pub(crate) fn powf(self, x: f64, y: f64) -> f64 {
        match self {
            Self::Platform => x.powf(y),
            Self::Portable => libm::pow(x, y),
        }
    }

    pub(crate) fn powf32(self, x: f32, y: f32) -> f32 {
        match self {
            Self::Platform => x.powf(y),
            Self::Portable => libm::powf(x, y),
        }
    }

    /// As [`netweevil_core::geo::haversine_meters`].
    pub(crate) fn haversine_m(self, from: [f64; 2], to: [f64; 2]) -> f64 {
        if self == Self::Platform {
            return crate::network::haversine_m(from[0], from[1], to[0], to[1]);
        }
        let (from_lat, to_lat) = (from[1].to_radians(), to[1].to_radians());
        let half_lat = libm::sin((to[1] - from[1]).to_radians() / 2.0);
        let half_lon = libm::sin((to[0] - from[0]).to_radians() / 2.0);
        let a = half_lat * half_lat + libm::cos(from_lat) * libm::cos(to_lat) * half_lon * half_lon;
        2.0 * netweevil_core::geo::EARTH_RADIUS_M * libm::asin(a.sqrt())
    }
}
