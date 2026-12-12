//! Terrain tiles of the loaded dataset's height file, for the 3D view of
//! the browser app. The server console reads prepared tiles from
//! `.netweevil/terrain/`; the browser has none, so the tiles are sampled
//! here from the raster an import stored.

use std::f64::consts::PI;

use anyhow::{Result, ensure};
use netweevil_core::RasterCrs;
use netweevil_core::elevation::ElevationRasterHeader;
use netweevil_ingest::ElevationSampler;
use serde::Deserialize;
use serde_json::{Value, json};

/// Pixels along a tile's side.
pub(crate) const TILE_SIZE: usize = 256;
/// Deepest zoom tiles are cut for; deeper views stretch these.
const MAX_ZOOM: u8 = 15;
/// Width of a 256 pixel tile's pixel at zoom 0 on the equator, in metres.
const ZOOM_0_PIXEL_M: f64 = 156_543.034;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct TileRequest {
    z: u8,
    x: u32,
    y: u32,
}

/// What the page needs to know about the raster to draw it as terrain.
pub(crate) fn describe(dataset_id: &str, sampler: &ElevationSampler, lat: f64) -> Value {
    let ElevationRasterHeader { source, .. } = sampler.header();
    let resolution_m = sampler.cell_size_m(lat);
    let name = source.path.rsplit(['/', '\\']).next().unwrap_or_default();
    json!({
        "available": true,
        "dataset_id": dataset_id,
        "name": name,
        "resolution_m": resolution_m,
        "vertical_datum": source.vertical_datum,
        "crs": match &source.crs {
            RasterCrs::Geographic => "EPSG:4326",
            RasterCrs::Proj4 { definition, label } => label.as_deref().unwrap_or(definition),
        },
        "maxzoom": max_zoom(resolution_m, lat),
        "tile_size": TILE_SIZE,
    })
}

/// First zoom whose pixels are no larger than a cell of the raster.
fn max_zoom(resolution_m: f64, lat: f64) -> u8 {
    (0..MAX_ZOOM)
        .find(|zoom| {
            ZOOM_0_PIXEL_M * lat.to_radians().cos() / f64::from(1_u32 << zoom) <= resolution_m
        })
        .unwrap_or(MAX_ZOOM)
}

/// One Web Mercator tile as RGBA bytes in the Terrarium encoding, or `None`
/// when the raster has no height inside it. Positions without a height take
/// the nearest one, as in `scripts/prepare_hong_kong_terrain.py`: the edge
/// of the raster would otherwise show as a cliff down to zero.
pub(crate) fn tile(sampler: &ElevationSampler, request: &TileRequest) -> Result<Option<Vec<u8>>> {
    ensure!(request.z <= 24, "zoom {} is above 24", request.z);
    let tiles = 1_u32 << request.z;
    ensure!(
        request.x < tiles && request.y < tiles,
        "tile {}/{}/{} does not exist",
        request.z,
        request.x,
        request.y
    );
    let mut heights = vec![f64::NAN; TILE_SIZE * TILE_SIZE];
    let world = f64::from(tiles) * TILE_SIZE as f64;
    for (row, line) in heights
        .as_chunks_mut::<TILE_SIZE>()
        .0
        .iter_mut()
        .enumerate()
    {
        let v = (f64::from(request.y) * TILE_SIZE as f64 + row as f64 + 0.5) / world;
        let lat = (PI * (1.0 - 2.0 * v)).sinh().atan().to_degrees();
        for (column, height) in line.iter_mut().enumerate() {
            let u = (f64::from(request.x) * TILE_SIZE as f64 + column as f64 + 0.5) / world;
            if let Some(value) = sampler.sample(u * 360.0 - 180.0, lat)? {
                *height = value;
            }
        }
    }
    Ok(fill_gaps(&mut heights, TILE_SIZE).then(|| encode(&heights)))
}

/// Gives every `NaN` the nearest height of its row, and a row without any
/// height the nearest row that has one. Returns `false` when all are `NaN`.
fn fill_gaps(heights: &mut [f64], width: usize) -> bool {
    let mut filled_rows = Vec::new();
    for (row, line) in heights.chunks_exact_mut(width).enumerate() {
        let known: Vec<usize> = (0..width).filter(|&i| line[i].is_finite()).collect();
        if known.is_empty() {
            continue;
        }
        filled_rows.push(row);
        if known.len() == width {
            continue;
        }
        let mut next = 0;
        for column in 0..width {
            while next + 1 < known.len()
                && known[next + 1].abs_diff(column) < known[next].abs_diff(column)
            {
                next += 1;
            }
            line[column] = line[known[next]];
        }
    }
    if filled_rows.is_empty() {
        return false;
    }
    for row in 0..heights.len() / width {
        if filled_rows.binary_search(&row).is_err() {
            let nearest = *filled_rows
                .iter()
                .min_by_key(|known| known.abs_diff(row))
                .expect("a row has heights");
            heights.copy_within(nearest * width..(nearest + 1) * width, row * width);
        }
    }
    true
}

/// `height = red * 256 + green + blue / 256 - 32768`, opaque.
fn encode(heights: &[f64]) -> Vec<u8> {
    let mut pixels = Vec::with_capacity(heights.len() * 4);
    for height in heights {
        let value = ((height + 32_768.0) * 256.0)
            .round()
            .clamp(0.0, 16_777_215.0) as u32;
        let [_, red, green, blue] = value.to_be_bytes();
        pixels.extend([red, green, blue, 255]);
    }
    pixels
}

#[cfg(test)]
mod tests {
    use netweevil_core::elevation::{
        DemFormat, DemSourceInfo, ELEVATION_RASTER_SCHEMA_VERSION, RasterGrid,
    };

    use super::*;

    fn decode(pixel: &[u8]) -> f64 {
        f64::from(pixel[0]) * 256.0 + f64::from(pixel[1]) + f64::from(pixel[2]) / 256.0 - 32_768.0
    }

    /// Heights equal to the longitude times 100, on a 0.01 degree grid
    /// around Groningen.
    fn with_plane(name: &str, check: impl FnOnce(&ElevationSampler)) {
        let grid = RasterGrid {
            columns: 40,
            rows: 40,
            min_x: 6.4,
            max_y: 53.4,
            cell_width: 0.01,
            cell_height: 0.01,
        };
        let header = ElevationRasterHeader {
            schema_version: ELEVATION_RASTER_SCHEMA_VERSION,
            source: DemSourceInfo {
                path: "uploads/plane.asc".into(),
                format: DemFormat::AsciiGrid,
                crs: RasterCrs::Geographic,
                vertical_datum: Some("NAP".into()),
                grid,
            },
            grid,
            tile_size: 256,
        };
        let values = (0..40 * 40)
            .map(|cell| grid.cell_center(cell % 40, 0).0 * 100.0)
            .collect();
        let path = std::env::temp_dir().join(format!("nw-terrain-{name}-{}", std::process::id()));
        netweevil_persist::write_elevation_raster(&path, &header, &[values]).unwrap();
        check(&ElevationSampler::open(&path).unwrap());
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn a_tile_holds_the_heights_at_its_pixels() {
        with_plane("tile", |sampler| {
            // Zoom 12 tile 2122/1329 covers 6.504 to 6.592 east at Groningen.
            let request = TileRequest {
                z: 12,
                x: 2122,
                y: 1329,
            };
            let pixels = tile(sampler, &request).unwrap().unwrap();
            assert_eq!(pixels.len(), TILE_SIZE * TILE_SIZE * 4);
            let lon = |column: f64| (2122.0 + (column + 0.5) / 256.0) / 4096.0 * 360.0 - 180.0;
            for column in [0_usize, 100, 255] {
                let pixel = (128 * TILE_SIZE + column) * 4;
                let height = decode(&pixels[pixel..pixel + 4]);
                assert!(
                    (height - lon(column as f64) * 100.0).abs() < 0.01,
                    "{height}"
                );
                assert_eq!(pixels[pixel + 3], 255);
            }
        });
    }

    #[test]
    fn a_tile_without_heights_is_absent_and_an_edge_takes_the_nearest() {
        with_plane("edge", |sampler| {
            let away = TileRequest { z: 12, x: 0, y: 0 };
            assert!(tile(sampler, &away).unwrap().is_none());
            let beyond = TileRequest { z: 1, x: 2, y: 0 };
            assert!(tile(sampler, &beyond).is_err());
            // The raster is a corner of this tile; no pixel may fall to zero.
            let wide = TileRequest {
                z: 8,
                x: 132,
                y: 83,
            };
            let pixels = tile(sampler, &wide).unwrap().unwrap();
            assert!(
                pixels
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .all(|pixel| (639.0..=681.0).contains(&decode(pixel)))
            );
        });
    }

    #[test]
    fn gaps_take_the_nearest_height_of_the_row_then_the_nearest_row() {
        let n = f64::NAN;
        let mut heights = [n, n, n, 1.0, n, 4.0, 7.0, 8.0, 9.0];
        assert!(fill_gaps(&mut heights, 3));
        assert_eq!(heights, [1.0, 1.0, 4.0, 1.0, 1.0, 4.0, 7.0, 8.0, 9.0]);
        assert!(!fill_gaps(&mut [n, n], 2));
        assert_eq!(decode(&encode(&[-3.5])), -3.5);
    }

    #[test]
    fn the_description_names_the_file_and_the_useful_zoom() {
        with_plane("info", |sampler| {
            let info = describe("demo", sampler, 53.2);
            assert_eq!(info["name"], "plane.asc");
            assert_eq!(info["vertical_datum"], "NAP");
            assert_eq!(info["crs"], "EPSG:4326");
            // Cells of 1.1 km (north to south) are matched at zoom 7.
            assert_eq!(info["maxzoom"], max_zoom(sampler.cell_size_m(53.2), 53.2));
        });
        assert_eq!(max_zoom(0.5, 53.0), MAX_ZOOM);
        assert_eq!(max_zoom(30.0, 0.0), 13);
        assert_eq!(max_zoom(1e6, 0.0), 0);
    }
}
