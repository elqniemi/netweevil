//! `netweevil edits`: changes of the street network with their history. The
//! work happens behind the endpoints of the API, loaded into this process.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail, ensure};
use clap::{Args, Subcommand};
use netweevil_api::embed::Service;
use netweevil_persist::{WorkspacePaths, write_json};
use serde_json::{Value, json};

use crate::planner::{
    DatasetArgs, call, call_json, documents, open, print_json, read_file, wait_for_job,
};

/// The log and who changes it.
#[derive(Args, Debug)]
pub(crate) struct AppendArgs {
    /// Id of the edit log. A new id starts a log.
    id: String,
    #[command(flatten)]
    dataset: DatasetArgs,
    /// Fail when another version than this one is the newest; 0 for a new
    /// log.
    #[arg(long)]
    expected_version: Option<u32>,
    /// Name of the person who makes the change.
    #[arg(long)]
    author: Option<String>,
    /// Reason for the change.
    #[arg(long)]
    comment: Option<String>,
    /// Check the change and print what it does, but store nothing.
    #[arg(long)]
    dry_run: bool,
}

#[derive(Subcommand, Debug)]
pub(crate) enum EditsCommand {
    /// Add operations to a log, which starts with the first ones.
    Change {
        #[command(flatten)]
        append: AppendArgs,
        /// Operations (JSON/YAML): a list, or a document with `operations`.
        #[arg(long)]
        operations: PathBuf,
    },
    /// Take back the last change.
    Undo {
        #[command(flatten)]
        append: AppendArgs,
    },
    /// Put back the change that the last undo took away.
    Redo {
        #[command(flatten)]
        append: AppendArgs,
    },
    /// Return to an earlier state of a log.
    Goto {
        #[command(flatten)]
        append: AppendArgs,
        /// Version of the log or the name of a state.
        #[arg(long)]
        state: String,
    },
    /// Give a state of a log a name.
    Name {
        #[command(flatten)]
        append: AppendArgs,
        /// The name: letters, digits, `-`, `_` and `.`, not a number.
        #[arg(long)]
        name: String,
        /// Version of the log or the name of a state. Omit it for the
        /// current state.
        #[arg(long)]
        state: Option<String>,
    },
    /// List the changes of a log, the newest first.
    History {
        /// Id of the edit log.
        id: String,
    },
    /// Print the operations that hold in a state of a log.
    Show {
        /// Id of the edit log.
        id: String,
        /// Version of the log or the name of a state. Omit it for the
        /// current state.
        #[arg(long)]
        state: Option<String>,
    },
    /// Compare two states of a log: edges, nodes and turns that were added,
    /// removed or changed.
    Compare {
        /// Id of the edit log.
        id: String,
        #[command(flatten)]
        dataset: DatasetArgs,
        /// Version, name, or `base` for the dataset without edits.
        #[arg(long, default_value = "base")]
        from: String,
        /// Version or name. Omit it for the current state.
        #[arg(long)]
        to: Option<String>,
        /// Report: `.json`, or `.geojson` for a map. Omit it to print the
        /// counts.
        #[arg(long)]
        out: Option<PathBuf>,
    },
    /// Write a state of a log as an OSM change file or as GeoJSON.
    Export {
        /// Id of the edit log.
        id: String,
        #[command(flatten)]
        dataset: DatasetArgs,
        /// Version or name. Omit it for the current state.
        #[arg(long)]
        state: Option<String>,
        /// `.osc` for an OSM change file, `.geojson` or `.json` for
        /// GeoJSON.
        #[arg(long)]
        out: PathBuf,
    },
    /// Read an OSM change file or GeoJSON into a log.
    Import {
        #[command(flatten)]
        append: AppendArgs,
        /// `.osc` change file, or `.geojson` or `.json` with features.
        #[arg(long)]
        file: PathBuf,
    },
    /// Put the edits of a log into the dataset itself.
    ///
    /// The dataset is updated with an OSM change file. Its state before is
    /// kept: `dataset states` lists the states and `dataset restore` brings
    /// one back.
    Apply {
        /// Id of the edit log.
        id: String,
        #[command(flatten)]
        dataset: DatasetArgs,
        /// Name of the person who applies the edits.
        #[arg(long)]
        author: Option<String>,
        /// Leave out the edits that OSM data cannot hold, such as costs.
        #[arg(long)]
        partial: bool,
    },
}

fn uri(id: &str, action: &str) -> Result<String> {
    netweevil_scenario::store::check_id(id)?;
    Ok(format!("/v1/planner/edits/{id}/{action}"))
}

/// States are versions or names without characters that need escapes.
fn query(pairs: &[(&str, Option<&str>)]) -> Result<String> {
    let mut query = String::new();
    for (name, value) in pairs {
        if let Some(value) = value {
            netweevil_scenario::store::check_id(value)?;
            let mark = if query.is_empty() { '?' } else { '&' };
            query.push_str(&format!("{mark}{name}={value}"));
        }
    }
    Ok(query)
}

fn open_for(paths: &WorkspacePaths, dataset: &DatasetArgs) -> Result<Service> {
    open(paths, &dataset.dataset, &dataset.profile, None)
}

fn append(paths: &WorkspacePaths, args: &AppendArgs, action: &str, mut body: Value) -> Result<()> {
    body["expected_version"] = json!(args.expected_version);
    body["author"] = json!(args.author);
    body["comment"] = json!(args.comment);
    body["dry_run"] = args.dry_run.into();
    let service = open_for(paths, &args.dataset)?;
    let made = call_json(&service, "POST", &uri(&args.id, action)?, Some(&body))?;
    for operation in made["operations"].as_array().into_iter().flatten() {
        let id = operation["id"].as_str().unwrap_or_default();
        let count = |name: &str| operation[name].as_array().map_or(0, Vec::len);
        println!(
            "{} '{id}': {} edges made, {} edges of the dataset taken out",
            operation["op"].as_str().unwrap_or_default(),
            count("edges"),
            count("removed_edges"),
        );
        for warning in operation["warnings"].as_array().into_iter().flatten() {
            println!("  warning: {}", warning.as_str().unwrap_or_default());
        }
    }
    for note in made["not_imported"].as_array().into_iter().flatten() {
        println!("not imported: {}", note.as_str().unwrap_or_default());
    }
    print_counts(&made["difference"]);
    match args.dry_run {
        true => println!(
            "edits '{}': the change is valid; nothing is stored",
            args.id
        ),
        false => println!("edits '{}' version {}", args.id, made["version"]),
    }
    Ok(())
}

fn print_counts(difference: &Value) {
    for what in ["edges", "nodes", "turns"] {
        let counts = &difference[what];
        if counts.is_object() {
            println!(
                "{what}: {} added, {} removed, {} changed",
                counts["added"], counts["removed"], counts["changed"]
            );
        }
    }
}

fn extension(path: &Path) -> &str {
    path.extension()
        .and_then(|extension| extension.to_str())
        .unwrap_or_default()
}

fn format_of(path: &Path) -> Result<&'static str> {
    match extension(path) {
        "osc" | "xml" => Ok("osm_change"),
        "geojson" | "json" => Ok("geojson"),
        _ => bail!("{}: use .osc, .geojson or .json", path.display()),
    }
}

pub(crate) fn edits_command(paths: &WorkspacePaths, command: EditsCommand) -> Result<()> {
    match command {
        EditsCommand::Change {
            append: args,
            operations,
        } => {
            let document = read_file(&operations)?;
            let list = match &document {
                Value::Array(_) => document.clone(),
                document => document["operations"].clone(),
            };
            ensure!(
                list.is_array(),
                "{} holds no list of operations",
                operations.display()
            );
            append(paths, &args, "changes", json!({ "operations": list }))
        }
        EditsCommand::Undo { append: args } => append(paths, &args, "undo", json!({})),
        EditsCommand::Redo { append: args } => append(paths, &args, "redo", json!({})),
        EditsCommand::Goto {
            append: args,
            state,
        } => append(paths, &args, "goto", json!({ "state": state })),
        EditsCommand::Name {
            append: args,
            name,
            state,
        } => {
            let body = json!({"name": name, "state": state});
            append(paths, &args, "names", body)
        }
        EditsCommand::History { id } => {
            let uri = uri(&id, "history")?;
            let history = call_json(&documents(paths)?, "GET", &uri, None)?;
            for entry in history["entries"].as_array().into_iter().flatten() {
                print_entry(entry);
            }
            Ok(())
        }
        EditsCommand::Show { id, state } => {
            let query = query(&[("state", state.as_deref())])?;
            let uri = format!("{}{query}", uri(&id, "state")?);
            print_json(&call_json(&documents(paths)?, "GET", &uri, None)?)
        }
        EditsCommand::Compare {
            id,
            dataset,
            from,
            to,
            out,
        } => {
            let geojson = out
                .as_deref()
                .is_some_and(|out| extension(out) == "geojson");
            let format = geojson.then_some("geojson");
            let query = query(&[
                ("from", Some(&from)),
                ("to", to.as_deref()),
                ("format", format),
            ])?;
            let uri = format!("{}{query}", uri(&id, "compare")?);
            let found = call_json(&open_for(paths, &dataset)?, "GET", &uri, None)?;
            print_counts(&found);
            if let Some(out) = out {
                write_json(&out, &found)?;
                println!("comparison written to {}", out.display());
            }
            Ok(())
        }
        EditsCommand::Export {
            id,
            dataset,
            state,
            out,
        } => {
            let format = format_of(&out)?;
            let query = query(&[("format", Some(format)), ("state", state.as_deref())])?;
            let uri = format!("{}{query}", uri(&id, "file")?);
            let bytes = call(&open_for(paths, &dataset)?, "GET", &uri, None)?;
            for line in String::from_utf8_lossy(&bytes).lines() {
                if let Some(note) = line.trim().strip_prefix("<!-- ") {
                    println!("{}", note.trim_end_matches(" -->"));
                }
            }
            std::fs::write(&out, bytes).with_context(|| format!("writing {}", out.display()))?;
            println!("edits written to {}", out.display());
            Ok(())
        }
        EditsCommand::Import { append: args, file } => {
            let text = std::fs::read_to_string(&file)
                .with_context(|| format!("reading {}", file.display()))?;
            let body = json!({"format": format_of(&file)?, "text": text});
            append(paths, &args, "file", body)
        }
        EditsCommand::Apply {
            id,
            dataset,
            author,
            partial,
        } => {
            let service = open_for(paths, &dataset)?;
            let body = json!({"author": author, "partial": partial});
            let started = call_json(&service, "POST", &uri(&id, "apply")?, Some(&body))?;
            let result = wait_for_job(&service, &started)?;
            for note in result["not_exported"].as_array().into_iter().flatten() {
                println!("left out: {}", note.as_str().unwrap_or_default());
            }
            println!(
                "dataset '{}' has the edits: {} nodes, {} ways and {} relations changed; its state \
                 before is {}",
                result["dataset_id"].as_str().unwrap_or_default(),
                result["nodes"],
                result["ways"],
                result["relations"],
                result["state_before"],
            );
            Ok(())
        }
    }
}

fn print_entry(entry: &Value) {
    let text = |name: &str| entry[name].as_str().unwrap_or_default();
    let operations = entry["operations"].as_object().into_iter().flatten();
    let mut facts = operations
        .map(|(op, count)| format!("{count} {op}"))
        .collect::<Vec<_>>();
    if let Some(version) = entry["entry"].as_u64() {
        facts.push(format!("version {version}"));
    }
    for name in entry["names"].as_array().into_iter().flatten() {
        facts.push(format!("named '{}'", name.as_str().unwrap_or_default()));
    }
    for name in ["author", "comment"] {
        if !text(name).is_empty() {
            facts.push(text(name).to_string());
        }
    }
    println!(
        "{}{} {} {}: {}",
        if entry["holds"] == true { "*" } else { " " },
        entry["version"],
        text("created_at"),
        text("action"),
        facts.join(", ")
    );
}
