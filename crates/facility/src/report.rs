//! Builds the reported solution from a chosen set: allocation, facility
//! loads, coverage curve, mode split and segment statistics.

use std::time::Instant;

use rayon::prelude::*;

use crate::fuse::{NO_CLASS, Prepared};
use crate::model::{MAX_MODES, SiteRole, SolveOptions};
use crate::result::*;
use crate::solve::{Picked, gap};
use crate::sparse::NONE;

const PERCENTILES: [f64; 5] = [50.0, 75.0, 90.0, 95.0, 99.0];

/// One allocation entry with its travel detail.
struct Entry {
    row: u32,
    facility: u32,
    weight: f64,
    impedance: f32,
    mode: u8,
    time: f32,
    dist: f32,
    split: [f64; MAX_MODES],
    times: [f32; MAX_MODES],
    covered: bool,
}

pub(crate) fn build(
    prep: &Prepared,
    weights: &[f64],
    row_weight: &[f64],
    picked: Picked,
    options: &SolveOptions,
    started: Instant,
) -> Solution {
    let modes = prep.mode_count();
    let mut open = vec![false; prep.candidates.len()];
    for &site in &picked.set {
        open[site as usize] = true;
    }
    let coverage = picked.coverage.as_deref();
    // (row, facility, weight)
    let assigned: Vec<(u32, u32, f64)> = match &picked.flows {
        Some(flows) => flows.iter().copied().filter(|flow| flow.2 > 0.0).collect(),
        None => (0..prep.rows.len())
            .into_par_iter()
            .map(|row| {
                // Nearest open facility; one that covers the row wins over
                // a nearer one that does not.
                let mut best = (false, f32::INFINITY, NONE);
                for (site, impedance) in prep.impedance.iter(row) {
                    if !open[site as usize] {
                        continue;
                    }
                    let covers = coverage.is_some_and(|coverage| coverage.get(row, site).is_some());
                    if (covers, -impedance) > (best.0, -best.1) || best.2 == NONE {
                        best = (covers, impedance, site);
                    }
                }
                if best.2 == NONE
                    && let Some(coverage) = coverage
                {
                    // Covered by a mode outside the fused impedance.
                    if let Some(&site) = coverage
                        .row(row)
                        .0
                        .iter()
                        .find(|&&site| open[site as usize])
                    {
                        best.2 = site;
                    }
                }
                (row as u32, best.2, row_weight[row])
            })
            .collect(),
    };
    let entries: Vec<Entry> = assigned
        .par_iter()
        .map(|&(row, facility, weight)| {
            let mut entry = Entry {
                row,
                facility,
                weight,
                impedance: f32::NAN,
                mode: NO_CLASS,
                time: f32::NAN,
                dist: f32::NAN,
                split: [0.0; MAX_MODES],
                times: [f32::NAN; MAX_MODES],
                covered: false,
            };
            if facility == NONE {
                return entry;
            }
            let info = prep.rows[row as usize];
            let costs = prep.pair(info.demand as usize, facility);
            entry.impedance = prep
                .impedance
                .get(row as usize, facility)
                .unwrap_or(f32::NAN);
            entry.split = prep.mode_split(info.class, &costs[..modes]);
            let mut likely = 0.0;
            for mode in 0..modes {
                entry.times[mode] = costs[mode].time;
                if entry.split[mode] > likely {
                    likely = entry.split[mode];
                    entry.mode = mode as u8;
                }
            }
            if entry.mode != NO_CLASS {
                entry.time = costs[entry.mode as usize].time;
                entry.dist = costs[entry.mode as usize].dist;
            }
            entry.covered =
                coverage.is_some_and(|coverage| coverage.get(row as usize, facility).is_some());
            entry
        })
        .collect();

    let total_weight: f64 = weights.iter().sum();
    let reachable: f64 = (0..prep.rows.len())
        .filter(|&row| {
            let in_reach = |sites: &[u32]| {
                sites
                    .iter()
                    .any(|&site| prep.candidates[site as usize].role != SiteRole::Competitor)
            };
            in_reach(prep.impedance.row(row).0)
                || coverage.is_some_and(|coverage| in_reach(coverage.row(row).0))
        })
        .map(|row| row_weight[row])
        .sum();

    let mut slot = vec![NONE; prep.candidates.len()];
    for (index, &site) in picked.set.iter().enumerate() {
        slot[site as usize] = index as u32;
    }
    struct Load {
        weight: f64,
        count: usize,
        impedance: f64,
        measured: f64,
        max: f64,
        modes: Vec<f64>,
    }
    let mut loads: Vec<Load> = picked
        .set
        .iter()
        .map(|_| Load {
            weight: 0.0,
            count: 0,
            impedance: 0.0,
            measured: 0.0,
            max: 0.0,
            modes: vec![0.0; modes],
        })
        .collect();
    struct Segment {
        weight: f64,
        served: f64,
        covered: f64,
        impedance: f64,
        measured: f64,
        max: f64,
    }
    let mut segments: Vec<Segment> = prep
        .segments
        .iter()
        .map(|_| Segment {
            weight: 0.0,
            served: 0.0,
            covered: 0.0,
            impedance: 0.0,
            measured: 0.0,
            max: 0.0,
        })
        .collect();
    for (demand, &weight) in weights.iter().enumerate() {
        segments[prep.segment_of[demand] as usize].weight += weight;
    }
    let mut served = 0.0;
    let mut covered = 0.0;
    let mut captured = 0.0;
    let mut mode_weight = vec![0.0; modes];
    let mut mode_time = vec![0.0; modes];
    // (impedance, weight) of served entries with a fused impedance.
    let mut measured: Vec<(f64, f64)> = Vec::new();
    for entry in &entries {
        if let Some(shares) = &picked.captured {
            captured += entry.weight * shares[entry.row as usize];
        }
        if entry.facility == NONE {
            continue;
        }
        let segment =
            &mut segments[prep.segment_of[prep.rows[entry.row as usize].demand as usize] as usize];
        let load = &mut loads[slot[entry.facility as usize] as usize];
        served += entry.weight;
        segment.served += entry.weight;
        load.weight += entry.weight;
        load.count += 1;
        if entry.covered {
            covered += entry.weight;
            segment.covered += entry.weight;
        }
        for mode in 0..modes {
            let part = entry.weight * entry.split[mode];
            if part > 0.0 {
                mode_weight[mode] += part;
                mode_time[mode] += part * entry.times[mode] as f64;
                load.modes[mode] += part;
            }
        }
        if !entry.impedance.is_nan() {
            let impedance = entry.impedance as f64;
            measured.push((impedance, entry.weight));
            load.impedance += impedance * entry.weight;
            load.measured += entry.weight;
            load.max = load.max.max(impedance);
            segment.impedance += impedance * entry.weight;
            segment.measured += entry.weight;
            segment.max = segment.max.max(impedance);
        }
    }
    measured.sort_unstable_by(|a, b| a.0.total_cmp(&b.0));
    let measured_weight: f64 = measured.iter().map(|entry| entry.1).sum();
    let impedance_sum: f64 = measured.iter().map(|entry| entry.0 * entry.1).sum();
    let mean = |sum: f64, weight: f64| (weight > 0.0).then(|| sum / weight);

    let mut percentiles = Vec::new();
    let mut gini = None;
    if measured_weight > 0.0 {
        let mut running = 0.0;
        let mut next = 0;
        let mut lorenz = 0.0;
        let mut mass = 0.0;
        for &(impedance, weight) in &measured {
            running += weight;
            while next < PERCENTILES.len()
                && running >= PERCENTILES[next] / 100.0 * measured_weight * (1.0 - 1e-12)
            {
                percentiles.push(Percentile {
                    percentile: PERCENTILES[next],
                    impedance,
                });
                next += 1;
            }
            let before = mass;
            mass += impedance * weight;
            lorenz += weight * (before + mass);
        }
        if impedance_sum > 0.0 {
            gini = Some((1.0 - lorenz / (measured_weight * impedance_sum)).max(0.0));
        }
    }
    let largest = measured.last().map(|entry| entry.0);
    let breaks: Vec<f64> = if !options.coverage_breaks.is_empty() {
        options.coverage_breaks.clone()
    } else {
        match largest {
            Some(largest) if largest > 0.0 => {
                (1..=10).map(|step| largest * step as f64 / 10.0).collect()
            }
            _ => Vec::new(),
        }
    };
    let mut sorted_breaks = breaks;
    sorted_breaks.sort_unstable_by(f64::total_cmp);
    let mut coverage_curve = Vec::with_capacity(sorted_breaks.len());
    let (mut at, mut running) = (0, 0.0);
    for impedance in sorted_breaks {
        while at < measured.len() && measured[at].0 <= impedance * (1.0 + 1e-9) {
            running += measured[at].1;
            at += 1;
        }
        coverage_curve.push(CoveragePoint {
            impedance,
            share: if total_weight > 0.0 {
                running / total_weight
            } else {
                0.0
            },
        });
    }

    let facilities = picked
        .set
        .iter()
        .zip(&loads)
        .enumerate()
        .map(|(index, (&site, load))| {
            let candidate = &prep.candidates[site as usize];
            let weight = picked
                .captured_by_site
                .as_ref()
                .map_or(load.weight, |captured| captured[index]);
            FacilityResult {
                candidate: site,
                id: candidate.id.clone(),
                required: candidate.role == SiteRole::Required,
                weight,
                demand_count: load.count,
                capacity: candidate.capacity,
                utilization: candidate
                    .capacity
                    .filter(|capacity| *capacity > 0.0)
                    .map(|capacity| weight / capacity),
                mean_impedance: mean(load.impedance, load.measured),
                max_impedance: (load.measured > 0.0).then_some(load.max),
                mode_weight: load.modes.clone(),
            }
        })
        .collect();

    let summary = Summary {
        total_weight,
        served_weight: served,
        unserved_weight: (total_weight - served).max(0.0),
        unreachable_weight: (total_weight - reachable).max(0.0),
        covered_weight: coverage.map(|_| covered),
        captured_weight: picked.captured.as_ref().map(|_| captured),
        mean_impedance: mean(impedance_sum, measured_weight),
        max_impedance: largest,
        percentiles,
        coverage_curve,
        mode_split: (0..modes)
            .map(|mode| ModeShare {
                mode: prep.mode_names[mode].clone(),
                weight: mode_weight[mode],
                share: if served > 0.0 {
                    mode_weight[mode] / served
                } else {
                    0.0
                },
                mean_time_s: mean(mode_time[mode], mode_weight[mode]),
            })
            .collect(),
        segments: prep
            .segments
            .iter()
            .zip(&segments)
            .filter(|(name, segment)| name.is_some() || segment.weight > 0.0)
            .map(|(name, segment)| SegmentStats {
                segment: name.clone(),
                weight: segment.weight,
                served_weight: segment.served,
                covered_weight: coverage.map(|_| segment.covered),
                mean_impedance: mean(segment.impedance, segment.measured),
                max_impedance: (segment.measured > 0.0).then_some(segment.max),
            })
            .collect(),
        gini,
        required_coverage_violations: picked.violations.clone(),
    };

    let finite = |value: f32| (!value.is_nan()).then_some(value as f64);
    let allocation = if options.include_allocation {
        entries
            .iter()
            .map(|entry| Allocation {
                demand: prep.rows[entry.row as usize].demand,
                facility: (entry.facility != NONE).then_some(entry.facility),
                mode: (entry.mode != NO_CLASS).then_some(entry.mode),
                weight: entry.weight,
                impedance: finite(entry.impedance),
                time_s: finite(entry.time),
                distance_m: finite(entry.dist),
                covered: coverage.map(|_| entry.covered),
                captured: picked
                    .captured
                    .as_ref()
                    .map(|shares| shares[entry.row as usize]),
            })
            .collect()
    } else {
        Vec::new()
    };
    let gap = picked.bound.map(|bound| gap(picked.value, bound));
    let mut search = picked.stats;
    search.solve_ms = started.elapsed().as_secs_f64() * 1000.0;
    Solution {
        status: picked.status,
        objective: ObjectiveValue {
            name: picked.name.to_owned(),
            sense: picked.sense,
            value: picked.value,
            bound: picked.bound,
            gap,
        },
        chosen: picked.set,
        facilities,
        summary,
        allocation,
        curve: picked.curve,
        search,
    }
}
