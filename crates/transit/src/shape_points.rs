//! The points of a shape, in half the memory where that loses nothing.

use std::fmt;

use serde::de::{SeqAccess, Visitor};
use serde::{Deserialize, Deserializer, Serialize, Serializer};

const MICRODEGREES: f64 = 1e6;

/// `[lon, lat]` points in degrees. Coordinates with at most six decimals, as
/// nearly all feeds have, are held as whole microdegrees in 8 bytes a point;
/// dividing by a million gives back the same number to the last bit. A shape
/// with any other coordinate is held as it is.
#[derive(Clone)]
pub struct TransitShapePoints(Points);

#[derive(Clone)]
enum Points {
    Micro(Vec<[i32; 2]>),
    Exact(Vec<[f64; 2]>),
}

/// Microdegrees that stand for exactly `degrees`.
#[inline]
fn micro(degrees: f64) -> Option<i32> {
    let rounded = (degrees * MICRODEGREES).round() as i32;
    (exact(rounded).to_bits() == degrees.to_bits()).then_some(rounded)
}

#[inline]
fn exact(microdegrees: i32) -> f64 {
    f64::from(microdegrees) / MICRODEGREES
}

impl Default for TransitShapePoints {
    fn default() -> Self {
        Self(Points::Micro(Vec::new()))
    }
}

impl TransitShapePoints {
    fn with_capacity(points: usize) -> Self {
        Self(Points::Micro(Vec::with_capacity(points)))
    }

    pub fn push(&mut self, point: [f64; 2]) {
        match &mut self.0 {
            Points::Micro(points) => {
                if let (Some(lon), Some(lat)) = (micro(point[0]), micro(point[1])) {
                    points.push([lon, lat]);
                } else {
                    let mut exact_points = Vec::with_capacity(points.capacity().max(1));
                    exact_points.extend(points.iter().map(|[lon, lat]| [exact(*lon), exact(*lat)]));
                    exact_points.push(point);
                    self.0 = Points::Exact(exact_points);
                }
            }
            Points::Exact(points) => points.push(point),
        }
    }

    pub fn len(&self) -> usize {
        match &self.0 {
            Points::Micro(points) => points.len(),
            Points::Exact(points) => points.len(),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    #[inline]
    pub fn get(&self, index: usize) -> [f64; 2] {
        match &self.0 {
            Points::Micro(points) => points[index].map(exact),
            Points::Exact(points) => points[index],
        }
    }

    pub fn iter(&self) -> impl DoubleEndedIterator<Item = [f64; 2]> + ExactSizeIterator + '_ {
        (0..self.len()).map(|index| self.get(index))
    }

    /// Visits all points in order, with their indexes.
    #[inline]
    pub(crate) fn for_each(&self, mut visit: impl FnMut(usize, [f64; 2])) {
        match &self.0 {
            Points::Micro(points) => points
                .iter()
                .enumerate()
                .for_each(|(index, point)| visit(index, point.map(exact))),
            Points::Exact(points) => points
                .iter()
                .enumerate()
                .for_each(|(index, point)| visit(index, *point)),
        }
    }

    pub(crate) fn shrink_to_fit(&mut self) {
        match &mut self.0 {
            Points::Micro(points) => points.shrink_to_fit(),
            Points::Exact(points) => points.shrink_to_fit(),
        }
    }
}

impl FromIterator<[f64; 2]> for TransitShapePoints {
    fn from_iter<I: IntoIterator<Item = [f64; 2]>>(points: I) -> Self {
        let points = points.into_iter();
        let mut out = Self::with_capacity(points.size_hint().0);
        points.for_each(|point| out.push(point));
        out
    }
}

impl From<Vec<[f64; 2]>> for TransitShapePoints {
    fn from(points: Vec<[f64; 2]>) -> Self {
        points.into_iter().collect()
    }
}

impl PartialEq for TransitShapePoints {
    fn eq(&self, other: &Self) -> bool {
        self.iter().eq(other.iter())
    }
}

impl fmt::Debug for TransitShapePoints {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_list().entries(self.iter()).finish()
    }
}

/// Serialized as a plain list of `[lon, lat]`.
impl Serialize for TransitShapePoints {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_seq(self.iter())
    }
}

impl<'de> Deserialize<'de> for TransitShapePoints {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct PointsVisitor;

        impl<'de> Visitor<'de> for PointsVisitor {
            type Value = TransitShapePoints;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a list of [lon, lat] points")
            }

            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                // A length from a damaged file must not allocate at will.
                let capacity = seq.size_hint().unwrap_or_default().min(1 << 16);
                let mut points = TransitShapePoints::with_capacity(capacity);
                while let Some(point) = seq.next_element()? {
                    points.push(point);
                }
                points.shrink_to_fit();
                Ok(points)
            }
        }

        deserializer.deserialize_seq(PointsVisitor)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bits(points: impl Iterator<Item = [f64; 2]>) -> Vec<[u64; 2]> {
        points.map(|point| point.map(f64::to_bits)).collect()
    }

    #[test]
    fn six_decimals_pack_without_loss() {
        // Every parsed value with up to six decimals must come back as the
        // same double, at both ends of the range and at odd places between.
        let mut source = Vec::new();
        for step in 0..200_000_i64 {
            let micro = -180_000_000 + step * 1_799 + step % 7;
            source.push([
                format!("{}", micro as f64 / 1e6).parse::<f64>().unwrap(),
                format!("{:.6}", (micro / 2) as f64 / 1e6)
                    .parse::<f64>()
                    .unwrap(),
            ]);
        }
        // "-0.000000" parses to a negative zero, which has no microdegree.
        source.retain(|point| point.iter().all(|value| value.to_bits() != 1 << 63));
        let points = source.iter().copied().collect::<TransitShapePoints>();
        assert!(matches!(points.0, Points::Micro(_)));
        assert_eq!(bits(points.iter()), bits(source.iter().copied()));
    }

    #[test]
    fn other_coordinates_stay_exact() {
        for odd in [
            [6.123_456_7, 53.0],
            [-0.0, 53.0],
            [f64::NAN, 53.0],
            [1e9, 53.0],
        ] {
            let source = vec![[6.5, 53.25], odd, [6.123456, 53.654321]];
            let points = TransitShapePoints::from(source.clone());
            assert!(matches!(points.0, Points::Exact(_)));
            assert_eq!(bits(points.iter()), bits(source.iter().copied()));
        }
    }

    #[test]
    fn serialized_form_is_a_plain_point_list() {
        for source in [vec![[6.5, 53.25], [6.6, 53.3]], vec![[0.1 + 0.2, 1.0]]] {
            let points = TransitShapePoints::from(source.clone());
            let bytes = bincode::serialize(&points).unwrap();
            assert_eq!(bytes, bincode::serialize(&source).unwrap());
            assert_eq!(
                bincode::deserialize::<TransitShapePoints>(&bytes).unwrap(),
                points
            );
            assert_eq!(
                serde_json::to_string(&points).unwrap(),
                serde_json::to_string(&source).unwrap()
            );
        }
    }
}
