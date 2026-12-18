//! Repository rules that are checked instead of written down.
//!
//! Each test replaces a prose rule that used to live in AGENTS.md or
//! CONTRIBUTING.md. A failure message says what to change.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
// Only the Unix-only CLI reference test runs a command.
#[cfg(unix)]
use std::process::Command;

fn repository() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .expect("the workspace root exists")
}

/// The file with LF line endings, also from a Windows checkout with CRLF.
fn read(path: &Path) -> String {
    fs::read_to_string(path)
        .unwrap_or_else(|error| panic!("reading {}: {error}", path.display()))
        .replace("\r\n", "\n")
}

/// Directory names under `crates/` that hold a `Cargo.toml`.
fn crate_dirs() -> BTreeSet<String> {
    fs::read_dir(repository().join("crates"))
        .expect("crates/ is readable")
        .filter_map(Result::ok)
        .filter(|entry| entry.path().join("Cargo.toml").is_file())
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect()
}

/// `from --> to` for each workspace crate in a `[dependencies]` table.
/// Development and build dependencies are not edges.
fn manifest_edges() -> BTreeSet<(String, String)> {
    let mut edges = BTreeSet::new();
    for dir in crate_dirs() {
        let manifest = read(&repository().join("crates").join(&dir).join("Cargo.toml"));
        let mut in_dependencies = false;
        for line in manifest.lines() {
            let line = line.trim();
            if line.starts_with('[') {
                in_dependencies = line == "[dependencies]";
                continue;
            }
            if !in_dependencies {
                continue;
            }
            if let Some(name) = line
                .split(['=', ' '])
                .next()
                .and_then(|name| name.strip_prefix("netweevil-"))
            {
                edges.insert((dir.clone(), name.to_string()));
            }
        }
    }
    edges
}

fn architecture_page() -> String {
    read(&repository().join("docs/concepts/architecture.md"))
}

/// `from --> to` lines of the mermaid crate graph in the architecture page.
fn documented_edges() -> BTreeSet<(String, String)> {
    let page = architecture_page();
    let graph = page
        .split("```mermaid\ngraph TD")
        .nth(1)
        .and_then(|rest| rest.split("```").next())
        .expect("docs/concepts/architecture.md has a `graph TD` mermaid block");
    graph
        .lines()
        .filter_map(|line| line.trim().split_once(" --> "))
        .map(|(from, to)| (from.trim().to_string(), to.trim().to_string()))
        .collect()
}

fn describe(edges: &BTreeSet<(String, String)>) -> String {
    edges
        .iter()
        .map(|(from, to)| format!("    {from} --> {to}"))
        .collect::<Vec<_>>()
        .join("\n")
}

/// The crate graph in the architecture page is the reviewed list of allowed
/// dependencies between workspace crates. A new edge in a `Cargo.toml` fails
/// here until the graph shows it, so a new cross-crate dependency is a
/// deliberate, visible change.
#[test]
fn crate_dependencies_match_the_architecture_graph() {
    let actual = manifest_edges();
    let documented = documented_edges();
    let undocumented: BTreeSet<_> = actual.difference(&documented).cloned().collect();
    let stale: BTreeSet<_> = documented.difference(&actual).cloned().collect();
    assert!(
        undocumented.is_empty() && stale.is_empty(),
        "crates/*/Cargo.toml and the crate graph in docs/concepts/architecture.md differ.\n\
         In a Cargo.toml but not in the graph (add the edge to the graph only if the \
         dependency belongs in the architecture):\n{}\n\
         In the graph but in no Cargo.toml (remove the edge from the graph):\n{}",
        describe(&undocumented),
        describe(&stale),
    );
}

#[test]
fn architecture_page_lists_every_crate() {
    let page = architecture_page();
    let missing: Vec<String> = crate_dirs()
        .into_iter()
        .filter(|dir| !page.contains(&format!("| `crates/{dir}` | `netweevil-{dir}` |")))
        .collect();
    assert!(
        missing.is_empty(),
        "docs/concepts/architecture.md has no row in the crate table for: {missing:?}. \
         Add a row that says what the crate owns."
    );
}

/// `docs/cli/reference.md` is generated from `--help`. Regenerate it with
/// `scripts/gen_cli_reference.sh` after a change to a command, flag or help
/// text.
#[cfg(unix)]
#[test]
fn cli_reference_matches_the_binary() {
    let repository = repository();
    let generated =
        std::env::temp_dir().join(format!("netweevil-cli-reference-{}.md", std::process::id()));
    let status = Command::new("bash")
        .arg(repository.join("scripts/gen_cli_reference.sh"))
        .env("NETWEEVIL_BIN", env!("CARGO_BIN_EXE_netweevil"))
        .env("NETWEEVIL_CLI_REFERENCE_OUT", &generated)
        .env("COLUMNS", "100")
        .output()
        .expect("bash runs scripts/gen_cli_reference.sh");
    assert!(
        status.status.success(),
        "scripts/gen_cli_reference.sh failed: {}",
        String::from_utf8_lossy(&status.stderr)
    );
    let fresh = read(&generated);
    let _ = fs::remove_file(&generated);
    let committed = read(&repository.join("docs/cli/reference.md"));
    let first_difference = fresh
        .lines()
        .zip(committed.lines())
        .position(|(fresh, committed)| fresh != committed)
        .map_or_else(
            || "the pages differ in length".to_string(),
            |index| {
                format!(
                    "line {}: binary says {:?}, page says {:?}",
                    index + 1,
                    fresh.lines().nth(index).unwrap_or_default(),
                    committed.lines().nth(index).unwrap_or_default()
                )
            },
        );
    assert!(
        fresh == committed,
        "docs/cli/reference.md is stale ({first_difference}). \
         Run scripts/gen_cli_reference.sh and commit the result."
    );
}
