//! Progress of a long analysis, and the request to stop it.
//!
//! The caller of an analysis makes a [`Progress`], runs the analysis inside
//! [`scope`], and reads [`Progress::snapshot`] from another thread or gets
//! updates through an observer. Analysis code takes no parameter for it: the
//! thread that starts a loop over origins, rows or tiles calls [`stage`], and
//! any thread then calls [`Stage::advance`]. Without a `Progress` in scope
//! the calls do nothing, so library users and tests pay one branch.
//!
//! The scope belongs to a thread. Code that moves to another thread before it
//! opens a stage (a thread pool `install`, a spawned thread) takes
//! [`current`] first and enters [`scope`] again on the other thread. A
//! [`Stage`] itself can be shared with any thread.
//!
//! Stages do not nest: while one is open, a stage opened inside it counts
//! nothing. The outermost loop owns the count, so an analysis that runs
//! another analysis for each of its items reports its own items.

use std::cell::RefCell;
use std::fmt;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

thread_local! {
    static CURRENT: RefCell<Option<Arc<Progress>>> = const { RefCell::new(None) };
}

/// What [`Progress::with_observer`] calls with the state after a change.
pub type ProgressObserver = Box<dyn Fn(&ProgressSnapshot) + Send + Sync>;

struct Observer {
    call: ProgressObserver,
    interval_us: u64,
    /// Microseconds after the start of the last call.
    last_us: AtomicU64,
}

/// The shared state of one running analysis.
pub struct Progress {
    started: Instant,
    stage: Mutex<String>,
    done: AtomicU64,
    total: AtomicU64,
    open_stages: AtomicUsize,
    cancelled: AtomicBool,
    observer: Option<Observer>,
}

/// The state of a [`Progress`] at one moment.
#[derive(Debug, Clone, PartialEq)]
pub struct ProgressSnapshot {
    /// Name of the stage that counts, such as "Service areas". Empty before
    /// the first stage.
    pub stage: String,
    /// Units of the stage that are complete.
    pub done: u64,
    /// Units of the stage; 0 when the stage cannot tell.
    pub total: u64,
    /// Time since the `Progress` was made.
    pub elapsed: Duration,
    /// Whether the analysis was asked to stop.
    pub cancelled: bool,
}

impl ProgressSnapshot {
    /// The complete share of the stage from 0 to 1; `None` without a total.
    pub fn fraction(&self) -> Option<f64> {
        (self.total > 0).then(|| (self.done.min(self.total) as f64) / (self.total as f64))
    }
}

/// The error of an analysis that stopped because it was asked to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Cancelled;

impl fmt::Display for Cancelled {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("the analysis was cancelled")
    }
}

impl std::error::Error for Cancelled {}

impl Progress {
    /// A progress that is read with [`Progress::snapshot`].
    pub fn new() -> Arc<Self> {
        Arc::new(Self::build(None))
    }

    /// A progress that also calls `observer` when a stage opens and, while
    /// units complete, at most once in each `interval`. The call is made on
    /// the thread that completed the unit: keep it short.
    pub fn with_observer(interval: Duration, observer: ProgressObserver) -> Arc<Self> {
        Arc::new(Self::build(Some(Observer {
            call: observer,
            interval_us: u64::try_from(interval.as_micros()).unwrap_or(u64::MAX),
            last_us: AtomicU64::new(0),
        })))
    }

    fn build(observer: Option<Observer>) -> Self {
        Self {
            started: Instant::now(),
            stage: Mutex::new(String::new()),
            done: AtomicU64::new(0),
            total: AtomicU64::new(0),
            open_stages: AtomicUsize::new(0),
            cancelled: AtomicBool::new(false),
            observer,
        }
    }

    /// Asks the analysis to stop. It ends with [`Cancelled`] at its next
    /// check, which is between two units of work.
    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::Relaxed);
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Relaxed)
    }

    pub fn snapshot(&self) -> ProgressSnapshot {
        ProgressSnapshot {
            stage: self
                .stage
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .clone(),
            done: self.done.load(Ordering::Relaxed),
            total: self.total.load(Ordering::Relaxed),
            elapsed: self.started.elapsed(),
            cancelled: self.is_cancelled(),
        }
    }

    /// Opens a stage of `total` units (0 when the count is not known) on
    /// this progress. Inside another open stage the result counts nothing.
    pub fn stage(self: &Arc<Self>, name: &str, total: u64) -> Stage {
        let counts = self.open_stages.fetch_add(1, Ordering::AcqRel) == 0;
        if counts {
            *self.stage.lock().unwrap_or_else(|error| error.into_inner()) = name.to_string();
            self.done.store(0, Ordering::Relaxed);
            self.total.store(total, Ordering::Relaxed);
            self.notify(true);
        }
        Stage {
            progress: Some(Arc::clone(self)),
            counts,
        }
    }

    fn notify(&self, always: bool) {
        let Some(observer) = &self.observer else {
            return;
        };
        let now = u64::try_from(self.started.elapsed().as_micros()).unwrap_or(u64::MAX);
        if always {
            observer.last_us.store(now, Ordering::Relaxed);
        } else {
            let last = observer.last_us.load(Ordering::Relaxed);
            if now.saturating_sub(last) < observer.interval_us
                || observer
                    .last_us
                    .compare_exchange(last, now, Ordering::Relaxed, Ordering::Relaxed)
                    .is_err()
            {
                return;
            }
        }
        (observer.call)(&self.snapshot());
    }
}

impl fmt::Debug for Progress {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Progress")
            .field("snapshot", &self.snapshot())
            .finish_non_exhaustive()
    }
}

/// One counted loop of an analysis. Share it by reference with the threads
/// of the loop; the stage closes when it is dropped.
#[derive(Debug)]
pub struct Stage {
    progress: Option<Arc<Progress>>,
    counts: bool,
}

impl Stage {
    /// A stage that counts nothing and is never cancelled.
    pub fn none() -> Self {
        Self {
            progress: None,
            counts: false,
        }
    }

    /// Marks `units` more units complete.
    pub fn advance(&self, units: u64) {
        if let Some(progress) = &self.progress
            && self.counts
        {
            progress.done.fetch_add(units, Ordering::Relaxed);
            progress.notify(false);
        }
    }

    /// Changes the number of units, for a loop that learns it late.
    pub fn set_total(&self, total: u64) {
        if let Some(progress) = &self.progress
            && self.counts
        {
            progress.total.store(total, Ordering::Relaxed);
        }
    }

    /// Whether the analysis was asked to stop. A stage inside another stage
    /// answers too.
    pub fn is_cancelled(&self) -> bool {
        self.progress
            .as_ref()
            .is_some_and(|progress| progress.is_cancelled())
    }

    /// [`Cancelled`] when the analysis was asked to stop. Call it between
    /// two units of work and return the error.
    pub fn check(&self) -> Result<(), Cancelled> {
        if self.is_cancelled() {
            Err(Cancelled)
        } else {
            Ok(())
        }
    }
}

impl Drop for Stage {
    fn drop(&mut self) {
        if let Some(progress) = &self.progress {
            progress.open_stages.fetch_sub(1, Ordering::AcqRel);
        }
    }
}

/// Runs `work` with `progress` as the progress of this thread, and puts the
/// one before back afterwards, also when `work` panics.
pub fn scope<R>(progress: &Arc<Progress>, work: impl FnOnce() -> R) -> R {
    struct Restore(Option<Arc<Progress>>);
    impl Drop for Restore {
        fn drop(&mut self) {
            let before = self.0.take();
            CURRENT.with(|current| *current.borrow_mut() = before);
        }
    }
    let before = CURRENT.with(|current| current.borrow_mut().replace(Arc::clone(progress)));
    let _restore = Restore(before);
    work()
}

/// The progress of this thread, to enter [`scope`] with on another thread.
pub fn current() -> Option<Arc<Progress>> {
    CURRENT.with(|current| current.borrow().clone())
}

/// Opens a stage on the progress of this thread; see [`Progress::stage`].
/// Without one the stage counts nothing.
pub fn stage(name: &str, total: u64) -> Stage {
    match current() {
        Some(progress) => progress.stage(name, total),
        None => Stage::none(),
    }
}

/// [`Cancelled`] when the progress of this thread was asked to stop.
pub fn check_cancelled() -> Result<(), Cancelled> {
    CURRENT.with(|current| match current.borrow().as_ref() {
        Some(progress) if progress.is_cancelled() => Err(Cancelled),
        _ => Ok(()),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_stage_counts_units_from_any_thread() {
        let progress = Progress::new();
        scope(&progress, || {
            let stage = stage("Origins", 400);
            std::thread::scope(|threads| {
                for _ in 0..4 {
                    threads.spawn(|| {
                        for _ in 0..100 {
                            stage.advance(1);
                        }
                    });
                }
            });
            let snapshot = progress.snapshot();
            assert_eq!(
                (snapshot.stage.as_str(), snapshot.done, snapshot.total),
                ("Origins", 400, 400)
            );
            assert_eq!(snapshot.fraction(), Some(1.0));
        });
    }

    #[test]
    fn the_outermost_stage_owns_the_count() {
        let progress = Progress::new();
        scope(&progress, || {
            let frames = stage("Frames", 3);
            for _ in 0..3 {
                let origins = stage("Origins", 50);
                origins.advance(50);
                drop(origins);
                frames.advance(1);
            }
            let snapshot = progress.snapshot();
            assert_eq!(
                (snapshot.stage.as_str(), snapshot.done, snapshot.total),
                ("Frames", 3, 3)
            );
            drop(frames);
            // The next stage after the outer one closed counts again.
            let rows = stage("Rows", 0);
            rows.advance(7);
            rows.set_total(10);
            let snapshot = progress.snapshot();
            assert_eq!(
                (snapshot.stage.as_str(), snapshot.done, snapshot.total),
                ("Rows", 7, 10)
            );
        });
    }

    #[test]
    fn without_a_scope_nothing_is_counted_or_cancelled() {
        assert!(current().is_none());
        let stage = stage("Origins", 10);
        stage.advance(3);
        assert!(!stage.is_cancelled());
        assert_eq!(stage.check(), Ok(()));
        assert_eq!(check_cancelled(), Ok(()));
        assert_eq!(Progress::new().snapshot().fraction(), None);
    }

    #[test]
    fn a_cancel_reaches_every_stage_and_the_scope() {
        let progress = Progress::new();
        scope(&progress, || {
            let outer = stage("Tiles", 2);
            let inner = stage("Origins", 9);
            assert_eq!(check_cancelled(), Ok(()));
            progress.cancel();
            assert_eq!(outer.check(), Err(Cancelled));
            assert_eq!(inner.check(), Err(Cancelled));
            assert_eq!(check_cancelled(), Err(Cancelled));
            assert!(progress.snapshot().cancelled);
        });
        assert_eq!(Cancelled.to_string(), "the analysis was cancelled");
    }

    #[test]
    fn a_scope_restores_the_progress_before_it() {
        let outer = Progress::new();
        let inner = Progress::new();
        scope(&outer, || {
            scope(&inner, || {
                assert!(Arc::ptr_eq(&current().unwrap(), &inner));
            });
            assert!(Arc::ptr_eq(&current().unwrap(), &outer));
            let caught = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                scope(&inner, || panic!("stop"))
            }));
            assert!(caught.is_err());
            assert!(Arc::ptr_eq(&current().unwrap(), &outer));
        });
        assert!(current().is_none());
    }

    #[test]
    fn another_thread_enters_the_scope_again() {
        let progress = Progress::new();
        scope(&progress, || {
            let carried = current().unwrap();
            std::thread::scope(|threads| {
                threads.spawn(|| {
                    assert!(current().is_none());
                    scope(&carried, || stage("Rows", 5).advance(5));
                });
            });
        });
        assert_eq!(progress.snapshot().done, 5);
    }

    #[test]
    fn the_observer_hears_a_new_stage_at_once_and_units_at_an_interval() {
        let seen = Arc::new(Mutex::new(Vec::<(String, u64)>::new()));
        let sink = Arc::clone(&seen);
        let progress = Progress::with_observer(
            Duration::from_secs(3600),
            Box::new(move |snapshot| {
                sink.lock()
                    .unwrap()
                    .push((snapshot.stage.clone(), snapshot.done));
            }),
        );
        let stage = progress.stage("Origins", 100);
        for _ in 0..100 {
            stage.advance(1);
        }
        drop(stage);
        assert_eq!(*seen.lock().unwrap(), vec![("Origins".to_string(), 0)]);

        let seen = Arc::new(AtomicU64::new(0));
        let sink = Arc::clone(&seen);
        let progress = Progress::with_observer(
            Duration::ZERO,
            Box::new(move |_| {
                sink.fetch_add(1, Ordering::Relaxed);
            }),
        );
        let stage = progress.stage("Origins", 3);
        stage.advance(1);
        stage.advance(2);
        assert_eq!(seen.load(Ordering::Relaxed), 3);
    }
}
