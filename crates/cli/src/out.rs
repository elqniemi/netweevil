//! Output modes of the CLI.
//!
//! In text mode (the default) the commands print sentences for a person.
//! With the global option `--output json` a command prints exactly one JSON
//! document on stdout when it ends, so a script or an AI agent can read the
//! outcome without parsing sentences:
//!
//! ```json
//! {"ok": true, "command": "analyze route", "messages": ["..."],
//!  "files": ["/abs/path/result.json"], "result": {...}}
//! ```
//!
//! On failure the document has `"ok": false`, `error` and `causes`, and the
//! exit code is 1. Usage errors keep the exit code 2 of the argument parser.
//!
//! The commands do not know about the mode: the crate shadows `println!`
//! (see `main.rs`) and sends every line here.

use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

use serde_json::{Value, json};

static JSON_MODE: AtomicBool = AtomicBool::new(false);
static MESSAGES: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// A result file up to this size is included in the JSON document.
const MAX_INLINE_RESULT_BYTES: u64 = 1024 * 1024;

pub(crate) fn set_json_mode(on: bool) {
    JSON_MODE.store(on, Ordering::Relaxed);
}

/// One line of command output. Text mode prints it; JSON mode keeps it for
/// the final document.
pub(crate) fn line(text: String) {
    if JSON_MODE.load(Ordering::Relaxed) {
        MESSAGES
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(text);
    } else {
        crate::progress_bar::clear_line();
        std::println!("{text}");
    }
}

/// The files that the messages name: every command reports a file with a
/// line that ends in `written to <path>`.
fn written_files(messages: &[String]) -> Vec<PathBuf> {
    let mut files = Vec::new();
    for message in messages {
        if let Some((_, path)) = message.rsplit_once(" written to ") {
            let path = PathBuf::from(path.trim());
            if path.is_file() && !files.contains(&path) {
                files.push(path);
            }
        }
    }
    files
}

fn document(command: &str, outcome: &anyhow::Result<()>, messages: Vec<String>) -> Value {
    let files = written_files(&messages);
    let mut document = json!({
        "ok": outcome.is_ok(),
        "command": command,
        "messages": messages,
        "files": files.iter().map(|path| path.display().to_string()).collect::<Vec<_>>(),
    });
    // The first JSON file is the result of the command; the run manifest
    // comes after it.
    if let Some(path) = files
        .iter()
        .find(|path| path.extension().is_some_and(|e| e == "json"))
    {
        let size = std::fs::metadata(path)
            .map(|meta| meta.len())
            .unwrap_or(u64::MAX);
        if size <= MAX_INLINE_RESULT_BYTES {
            if let Some(result) = std::fs::read(path)
                .ok()
                .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
            {
                document["result"] = result;
            }
        } else {
            document["result_omitted"] = json!(format!(
                "the result has {size} bytes; read it from {}",
                path.display()
            ));
        }
    }
    if let Err(error) = outcome {
        document["error"] = json!(error.to_string());
        document["causes"] = json!(
            error
                .chain()
                .skip(1)
                .map(ToString::to_string)
                .collect::<Vec<_>>()
        );
    }
    document
}

/// Ends the command: reports a failure on stderr, prints the JSON document
/// in JSON mode and returns the exit code (0 success, 1 failure).
pub(crate) fn finish(command: &str, outcome: anyhow::Result<()>) -> std::process::ExitCode {
    if let Err(error) = &outcome {
        eprintln!("Error: {error:?}");
    }
    // The stdout of `mcp serve` is the protocol stream; nothing else goes there.
    if JSON_MODE.load(Ordering::Relaxed) && command != "mcp serve" {
        let messages = std::mem::take(&mut *MESSAGES.lock().unwrap_or_else(|e| e.into_inner()));
        std::println!("{}", document(command, &outcome, messages));
    }
    match outcome {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(_) => std::process::ExitCode::FAILURE,
    }
}

#[cfg(test)]
mod tests {
    use super::document;

    #[test]
    fn document_lists_files_inlines_the_result_and_reports_errors() {
        let dir = std::env::temp_dir().join(format!("netweevil-cli-out-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let result = dir.join("result.json");
        let manifest = dir.join("manifest.json");
        std::fs::write(&result, r#"{"distance_m": 12.5}"#).unwrap();
        std::fs::write(&manifest, "{}").unwrap();
        let messages = vec![
            "route 'a': legal".to_string(),
            format!("route result written to {}", result.display()),
            format!("run manifest written to {}", manifest.display()),
            "report written to /no/such/file.md".to_string(),
        ];
        let ok = document("analyze route", &Ok(()), messages.clone());
        assert_eq!(ok["ok"], true);
        assert_eq!(ok["command"], "analyze route");
        assert_eq!(ok["files"].as_array().unwrap().len(), 2);
        assert_eq!(ok["result"]["distance_m"], 12.5);
        assert_eq!(ok["messages"].as_array().unwrap().len(), 4);

        let error = anyhow::anyhow!("no such file").context("reading the request");
        let failed = document("analyze route", &Err(error), Vec::new());
        assert_eq!(failed["ok"], false);
        assert_eq!(failed["error"], "reading the request");
        assert_eq!(failed["causes"][0], "no such file");
        let _ = std::fs::remove_dir_all(dir);
    }
}
