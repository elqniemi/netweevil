//! `simulate run` with `--scenario`, `--plan` or `--seeds`: the runs go
//! through the plan jobs of the API, loaded into this process.

use std::fs;

use anyhow::{Context, Result, ensure};
use clap::ValueEnum;
use netweevil_persist::WorkspacePaths;
use netweevil_simulate::SimulationScenario;
use serde_json::{Value, json};

use super::exchange::ExportFormat;
use super::{SimulateRunArgs, print_out_dir};
use crate::planner::{open, read_document, run_job};

pub(super) fn run(
    paths: &WorkspacePaths,
    args: &SimulateRunArgs,
    document: &SimulationScenario,
) -> Result<()> {
    ensure!(
        args.counts.is_none() && !args.temporal_geojson,
        "--counts and --temporal-geojson do not go with --scenario, --plan or --seeds"
    );
    let id = netweevil_scenario::convert::document_id(&document.scenario.id);
    let plan = match (&args.planner.plan, &args.planner.scenario) {
        (Some(plan), _) => read_document(plan)?,
        (None, scenario) => {
            let scenarios = scenario.iter().map(|path| read_document(path));
            json!({
                "id": id,
                "label": document.scenario.label,
                "scenarios": scenarios.collect::<Result<Vec<_>>>()?,
            })
        }
    };
    let mut exports = Vec::new();
    if args.keep_results {
        exports.extend(["result", "busy-segments", "congestion"].map(String::from));
    }
    for format in &args.export.exports {
        match format {
            ExportFormat::SumoNetwork => {
                exports.extend(["sumo-nodes", "sumo-edges"].map(String::from));
            }
            format => {
                let name = format.to_possible_value().context("an export has a name")?;
                exports.push(name.get_name().to_string());
            }
        }
    }
    exports.sort();
    exports.dedup();
    let mut request = json!({
        "simulation": document,
        "exports": exports,
        "export_options": {
            "crs": args.export.crs,
            "interval_s": args.export.export_interval_s,
            "timezone": args.export.timezone,
        },
    });
    if let Some(seeds) = &args.seeds {
        request["seeds"] = parse_seeds(seeds)?;
    }
    let body = json!({
        "plan": plan,
        "analysis": "simulation/run",
        "request": request,
        "plan_options": { "responses": !args.summary_only },
    });
    let service = open(paths, &args.data.dataset, &args.data.profiles, None)?;
    let (run_id, _) = run_job(&service, &body)?;
    let directory = paths.runs_dir.join(&run_id);
    match &args.out_dir {
        None => print_out_dir(&directory),
        Some(out_dir) => {
            fs::create_dir_all(out_dir)
                .with_context(|| format!("creating output directory {}", out_dir.display()))?;
            let mut files = vec![directory.join("analysis.json")];
            for entry in fs::read_dir(directory.join("analysis.runs"))? {
                files.push(entry?.path());
            }
            for file in files {
                let name = file.file_name().context("a file has a name")?;
                fs::copy(&file, out_dir.join(name))
                    .with_context(|| format!("copying {}", file.display()))?;
            }
            print_out_dir(out_dir);
        }
    }
    Ok(())
}

/// `5` is a number of seeds, `1,2,3` a list.
fn parse_seeds(text: &str) -> Result<Value> {
    let number = |part: &str| {
        let part = part.trim();
        part.parse::<u64>()
            .with_context(|| format!("--seeds: '{part}' is not a whole number"))
    };
    Ok(if text.contains(',') {
        let parts = text.split(',').filter(|part| !part.trim().is_empty());
        parts.map(number).collect::<Result<Vec<_>>>()?.into()
    } else {
        number(text)?.into()
    })
}
