//! The progress line of a long analysis, on stderr.
//!
//! The engine reports the stage of an analysis and its count to the
//! `netweevil_core::progress` of the thread. This module puts one there for
//! the commands that run analyses and draws what it reports: one line that
//! is redrawn in place on a terminal, or plain lines every few seconds when
//! stderr is a file or a pipe and the user asked for progress.

use std::io::{IsTerminal, Write};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use netweevil_core::progress::{Progress, ProgressSnapshot};

/// The value of the global option `--progress`.
///
/// The variants have no doc comments on purpose: a described value would
/// turn the `--help` of every command into the long layout.
#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub(crate) enum ProgressMode {
    // A progress line when stderr is a terminal.
    Auto,
    // Progress also when stderr is not a terminal, as plain lines.
    On,
    // No progress.
    Off,
}

/// The top-level commands that run analyses of the engine.
const COMMANDS: [&str; 3] = ["analyze", "plan", "experiment"];

/// Shortest time between two redraws of the line on a terminal.
const REDRAW: Duration = Duration::from_millis(100);
/// The line is redrawn this often also when no unit completes, so that the
/// elapsed time moves.
const TICK: Duration = Duration::from_secs(1);
/// Shortest time between two plain lines.
const PLAIN_INTERVAL: Duration = Duration::from_secs(5);
/// A command that ends sooner than this draws nothing on a terminal.
const QUIET: Duration = Duration::from_millis(500);

/// Whether the terminal line holds text. The lock also orders the writes of
/// the line and of [`clear_line`].
static LINE_ON_SCREEN: Mutex<bool> = Mutex::new(false);

/// Takes the progress line off the terminal. The command output calls this
/// before it prints a line, so the two never share a line.
pub(crate) fn clear_line() {
    let mut on_screen = LINE_ON_SCREEN.lock().unwrap_or_else(|e| e.into_inner());
    if *on_screen {
        let mut stderr = std::io::stderr().lock();
        let _ = write!(stderr, "\r\x1b[2K");
        let _ = stderr.flush();
        *on_screen = false;
    }
}

#[derive(Default)]
struct Drawn {
    stage: String,
    /// When the stage on the line opened.
    stage_started: Duration,
    /// When the last plain line was written.
    last_plain: Option<Duration>,
}

pub(crate) struct ProgressBar {
    progress: Arc<Progress>,
    drawn: Arc<Mutex<Drawn>>,
    terminal: bool,
}

impl ProgressBar {
    /// The bar of a command, or `None` when the command shows no progress.
    pub(crate) fn for_command(mode: ProgressMode, command: Option<&str>) -> Option<Self> {
        let terminal = std::io::stderr().is_terminal();
        let wanted = match mode {
            ProgressMode::Off => false,
            ProgressMode::On => true,
            ProgressMode::Auto => terminal,
        };
        if !wanted || !command.is_some_and(|command| COMMANDS.contains(&command)) {
            return None;
        }
        let drawn = Arc::new(Mutex::new(Drawn::default()));
        let state = Arc::clone(&drawn);
        let progress = Progress::with_observer(
            REDRAW,
            Box::new(move |snapshot| draw(&state, snapshot, terminal)),
        );
        Some(Self {
            progress,
            drawn,
            terminal,
        })
    }

    /// Runs the command with the bar as the progress of this thread, and
    /// takes the line off the terminal afterwards.
    pub(crate) fn run<R>(&self, command: impl FnOnce() -> R) -> R {
        let (stop, stopped) = mpsc::channel::<()>();
        let ticker = self.terminal.then(|| {
            let progress = Arc::clone(&self.progress);
            let drawn = Arc::clone(&self.drawn);
            std::thread::spawn(move || {
                let mut wait = QUIET;
                while let Err(RecvTimeoutError::Timeout) = stopped.recv_timeout(wait) {
                    draw(&drawn, &progress.snapshot(), true);
                    wait = TICK;
                }
            })
        });
        let result = netweevil_core::progress::scope(&self.progress, command);
        drop(stop);
        if let Some(ticker) = ticker {
            let _ = ticker.join();
        }
        clear_line();
        result
    }
}

fn draw(drawn: &Mutex<Drawn>, snapshot: &ProgressSnapshot, terminal: bool) {
    let mut drawn = drawn.lock().unwrap_or_else(|e| e.into_inner());
    let opened = drawn.stage != snapshot.stage;
    if opened {
        drawn.stage.clone_from(&snapshot.stage);
        drawn.stage_started = snapshot.elapsed;
    }
    let line = describe(
        snapshot,
        snapshot.elapsed.saturating_sub(drawn.stage_started),
    );
    if terminal {
        if snapshot.elapsed < QUIET {
            return;
        }
        let mut on_screen = LINE_ON_SCREEN.lock().unwrap_or_else(|e| e.into_inner());
        let mut stderr = std::io::stderr().lock();
        let _ = write!(stderr, "\r\x1b[2K{line}");
        let _ = stderr.flush();
        *on_screen = true;
    } else {
        let due = drawn
            .last_plain
            .is_none_or(|last| snapshot.elapsed.saturating_sub(last) >= PLAIN_INTERVAL);
        if opened || due {
            let _ = writeln!(std::io::stderr().lock(), "{line}");
            drawn.last_plain = Some(snapshot.elapsed);
        }
    }
}

/// `m:ss`, or `h:mm:ss` from one hour.
fn clock(duration: Duration) -> String {
    let seconds = duration.as_secs();
    let (hours, minutes, seconds) = (seconds / 3600, seconds / 60 % 60, seconds % 60);
    if hours > 0 {
        format!("{hours}:{minutes:02}:{seconds:02}")
    } else {
        format!("{minutes}:{seconds:02}")
    }
}

/// The line for a state. `in_stage` is the time since the stage opened; the
/// time left comes from the pace of the stage so far.
fn describe(snapshot: &ProgressSnapshot, in_stage: Duration) -> String {
    let elapsed = clock(snapshot.elapsed);
    let stage = if snapshot.stage.is_empty() {
        "working"
    } else {
        snapshot.stage.as_str()
    };
    if snapshot.total == 0 {
        return match snapshot.done {
            0 => format!("{stage}, {elapsed} elapsed"),
            done => format!("{stage}: {done}, {elapsed} elapsed"),
        };
    }
    let done = snapshot.done.min(snapshot.total);
    let percent = done as f64 * 100.0 / snapshot.total as f64;
    let mut line = format!(
        "{stage}: {done} of {} ({percent:.1}%), {elapsed} elapsed",
        snapshot.total
    );
    if done > 0 && done < snapshot.total && in_stage >= Duration::from_secs(2) {
        let left = in_stage.as_secs_f64() / done as f64 * (snapshot.total - done) as f64;
        line.push_str(&format!(
            ", about {} left",
            clock(Duration::from_secs_f64(left))
        ));
    }
    line
}

#[cfg(test)]
mod tests {
    use super::*;

    fn snapshot(stage: &str, done: u64, total: u64, elapsed_s: u64) -> ProgressSnapshot {
        ProgressSnapshot {
            stage: stage.into(),
            done,
            total,
            elapsed: Duration::from_secs(elapsed_s),
            cancelled: false,
        }
    }

    #[test]
    fn the_line_names_the_stage_the_count_and_the_time_left() {
        let line = describe(
            &snapshot("matrix rows", 1250, 5000, 30),
            Duration::from_secs(20),
        );
        assert_eq!(
            line,
            "matrix rows: 1250 of 5000 (25.0%), 0:30 elapsed, about 1:00 left"
        );
        // No estimate at the start of a stage, at its end, or without a total.
        let early = describe(
            &snapshot("matrix rows", 1, 5000, 11),
            Duration::from_secs(1),
        );
        assert_eq!(early, "matrix rows: 1 of 5000 (0.0%), 0:11 elapsed");
        let done = describe(
            &snapshot("matrix rows", 5000, 5000, 3700),
            Duration::from_secs(60),
        );
        assert_eq!(done, "matrix rows: 5000 of 5000 (100.0%), 1:01:40 elapsed");
        let counting = describe(&snapshot("od pairs", 42, 0, 5), Duration::from_secs(5));
        assert_eq!(counting, "od pairs: 42, 0:05 elapsed");
        let quiet = describe(&snapshot("", 0, 0, 5), Duration::from_secs(5));
        assert_eq!(quiet, "working, 0:05 elapsed");
    }

    #[test]
    fn only_commands_that_run_analyses_get_a_bar() {
        assert!(ProgressBar::for_command(ProgressMode::On, Some("analyze")).is_some());
        assert!(ProgressBar::for_command(ProgressMode::On, Some("api")).is_none());
        assert!(ProgressBar::for_command(ProgressMode::On, None).is_none());
        assert!(ProgressBar::for_command(ProgressMode::Off, Some("analyze")).is_none());
        let bar = ProgressBar::for_command(ProgressMode::On, Some("plan")).unwrap();
        let counted = bar.run(|| {
            let stage = netweevil_core::progress::stage("test units", 3);
            stage.advance(3);
            bar.progress.snapshot().done
        });
        assert_eq!(counted, 3);
        assert_eq!(bar.drawn.lock().unwrap().stage, "test units");
    }
}
