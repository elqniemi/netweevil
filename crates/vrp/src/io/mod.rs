//! Readers for the classic benchmark file formats.

mod solomon;
mod vrplib;

use std::path::Path;

use anyhow::{Context, Result};

use crate::model::VrpProblem;

pub use solomon::parse_solomon;
pub use vrplib::{parse_vrplib, parse_vrplib_solution};

/// How Euclidean distances are turned into matrix entries.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Rounding {
    /// Full floating-point precision.
    #[default]
    Exact,
    /// Rounded to the nearest integer, the CVRPLIB convention for the
    /// Uchoa et al. X instances.
    Nearest,
    /// Truncated to one decimal, the DIMACS convention for Solomon and
    /// Gehring-Homberger instances.
    TruncateOneDecimal,
    /// Rounded to three decimals.
    ThreeDecimals,
}

impl Rounding {
    pub(crate) fn apply(self, value: f64) -> f64 {
        match self {
            Self::Exact => value,
            Self::Nearest => (value + 0.5).floor(),
            Self::TruncateOneDecimal => (value * 10.0).floor() / 10.0,
            Self::ThreeDecimals => (value * 1000.0).round() / 1000.0,
        }
    }
}

/// A benchmark instance turned into a solver request.
#[derive(Debug, Clone)]
pub struct Instance {
    pub name: String,
    pub problem: VrpProblem,
    /// Coordinates per location, when the file gives them.
    pub coordinates: Vec<(f64, f64)>,
}

/// Reads an instance file, telling VRPLIB from Solomon format by content.
pub fn read_instance(path: &Path, rounding: Rounding) -> Result<Instance> {
    let text = std::fs::read_to_string(path)
        .with_context(|| format!("failed to read {}", path.display()))?;
    parse_instance(&text, rounding).with_context(|| format!("failed to parse {}", path.display()))
}

/// Parses instance text in VRPLIB or Solomon format.
pub fn parse_instance(text: &str, rounding: Rounding) -> Result<Instance> {
    if text.contains("NODE_COORD_SECTION") || text.contains("EDGE_WEIGHT_SECTION") {
        parse_vrplib(text, rounding)
    } else {
        parse_solomon(text, rounding)
    }
}

pub(crate) fn euclidean(coordinates: &[(f64, f64)], rounding: Rounding) -> Vec<f64> {
    let size = coordinates.len();
    let mut values = Vec::with_capacity(size * size);
    for from in coordinates {
        for to in coordinates {
            let distance = ((from.0 - to.0).powi(2) + (from.1 - to.1).powi(2)).sqrt();
            values.push(rounding.apply(distance));
        }
    }
    values
}
