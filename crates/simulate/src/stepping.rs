//! A run that is advanced in slices.
//!
//! The engines are one loop over simulated time, written as a future that
//! gives the caller a turn between two steps. [`SimulationRun::advance`]
//! polls it: the run goes on until the slice is used up, the run pauses or
//! it ends. [`SimulationRunner::run`](crate::SimulationRunner::run) is the
//! same thing with a slice that has no end, so there is one simulation
//! loop whoever drives it. A host with one thread (the browser module)
//! uses slices to answer requests, a pause among them, while a run is
//! under way.

use std::future::Future;
use std::pin::Pin;
use std::task::{Context, Poll, Waker};

use anyhow::Result;

use crate::control::{SimRunState, SimulationHandle};
use crate::output::SimulationResult;
use crate::wall::Stopwatch;

/// How far one call of [`SimulationRun::advance`] goes. The run stops at
/// the first limit it reaches, and always completes at least one step. A
/// slice without limits runs until the run pauses or ends.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Slice {
    /// Simulated seconds.
    pub sim_s: Option<f64>,
    /// Milliseconds of wall time.
    pub wall_ms: Option<u64>,
}

/// Where a run stands after a slice.
pub enum Advance {
    /// The slice is used up; the run goes on with the next one.
    Running,
    /// The run is paused. Another slice does nothing until a command
    /// resumes, steps or cancels the run.
    Paused,
    Finished(Box<Result<SimulationResult>>),
}

/// A started simulation that its caller advances. Commands sent through
/// the handle take effect in the next slice. Dropping the run frees its
/// state.
pub struct SimulationRun {
    handle: SimulationHandle,
    future: Pin<Box<dyn Future<Output = Result<SimulationResult>> + Send>>,
}

impl SimulationRun {
    pub(crate) fn new(
        handle: SimulationHandle,
        future: impl Future<Output = Result<SimulationResult>> + Send + 'static,
    ) -> Self {
        Self {
            handle,
            future: Box::pin(future),
        }
    }

    pub fn handle(&self) -> SimulationHandle {
        self.handle.clone()
    }

    /// Runs one slice. Must not be called again after it returned
    /// [`Advance::Finished`].
    pub fn advance(&mut self, slice: Slice) -> Advance {
        self.handle
            .shared
            .pace
            .lock()
            .expect("pace lock poisoned")
            .begin(slice);
        // Nothing wakes the run: it waits only for its next slice.
        let mut context = Context::from_waker(Waker::noop());
        match self.future.as_mut().poll(&mut context) {
            Poll::Ready(result) => Advance::Finished(Box::new(result)),
            Poll::Pending if self.handle.status().state == SimRunState::Paused => Advance::Paused,
            Poll::Pending => Advance::Running,
        }
    }
}

/// The limits of the slice under way and of a step command.
#[derive(Default)]
pub(crate) struct Pace {
    slice: Slice,
    clock: Option<Stopwatch>,
    /// Simulated time at which the slice began, known at its first step.
    from_s: Option<f64>,
    /// Simulated time at which a step command pauses the run again.
    pub(crate) step_until_s: Option<f64>,
}

impl Pace {
    fn begin(&mut self, slice: Slice) {
        self.slice = slice;
        self.clock = slice.wall_ms.map(|_| Stopwatch::start());
        self.from_s = None;
    }

    /// Whether the slice ends before the step at `t`.
    pub(crate) fn slice_is_over(&mut self, t: f64) -> bool {
        let Some(from_s) = self.from_s else {
            self.from_s = Some(t);
            return false;
        };
        // An assignment starts each iteration at time zero again.
        t != from_s
            && (self
                .slice
                .sim_s
                .is_some_and(|sim_s| t - from_s >= sim_s - 1e-9)
                || self.wall_is_over())
    }

    fn wall_is_over(&self) -> bool {
        match (self.slice.wall_ms, &self.clock) {
            (Some(wall_ms), Some(clock)) => clock.elapsed_ms() >= wall_ms,
            _ => false,
        }
    }

    /// Whether the run should hand back between two pieces of work that
    /// belong to one step, such as routing a batch of departures.
    pub(crate) fn wants_turn(&self) -> bool {
        self.wall_is_over()
    }

    /// Whether the caller wants turns by wall time at all.
    pub(crate) fn is_sliced(&self) -> bool {
        self.slice.wall_ms.is_some()
    }
}

/// Gives the caller of [`SimulationRun::advance`] its turn.
pub(crate) struct Turn {
    given: bool,
}

pub(crate) fn turn() -> Turn {
    Turn { given: false }
}

impl Future for Turn {
    type Output = ();

    fn poll(mut self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<()> {
        if self.given {
            return Poll::Ready(());
        }
        self.given = true;
        Poll::Pending
    }
}

/// Size of the batches in which departures are routed. A caller that wants
/// turns gets one after each batch; otherwise everything is one batch. The
/// size follows the time the batches take, so a demand that repeats few
/// trips, whose routes a batch shares, soon has large ones. The routes do
/// not depend on the batches.
pub(crate) struct Batches {
    sliced: bool,
    size: usize,
    clock: Stopwatch,
}

/// Time one batch aims for.
const BATCH_MS: u64 = 25;

impl Batches {
    pub(crate) fn new(sliced: bool) -> Self {
        Self {
            sliced,
            size: 8,
            clock: Stopwatch::start(),
        }
    }

    /// The end of the batch that begins at `start`.
    pub(crate) fn end(&mut self, start: usize, count: usize) -> usize {
        self.clock = Stopwatch::start();
        if self.sliced {
            count.min(start + self.size)
        } else {
            count
        }
    }

    /// Called after each batch.
    pub(crate) fn done(&mut self) {
        let took_ms = self.clock.elapsed_ms();
        if took_ms < BATCH_MS / 2 {
            self.size *= 2;
        } else if took_ms > BATCH_MS * 2 {
            self.size = (self.size / 2).max(1);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_slice_makes_at_least_one_step_and_ends_at_its_limit() {
        let mut pace = Pace::default();
        pace.begin(Slice {
            sim_s: Some(2.0),
            wall_ms: None,
        });
        assert!(!pace.slice_is_over(10.0));
        assert!(!pace.slice_is_over(11.0));
        assert!(pace.slice_is_over(12.0));

        pace.begin(Slice {
            sim_s: None,
            wall_ms: Some(0),
        });
        assert!(!pace.slice_is_over(12.0), "one step whatever the limit");
        assert!(pace.slice_is_over(13.0));

        pace.begin(Slice::default());
        assert!(!pace.slice_is_over(13.0));
        assert!(!pace.slice_is_over(1e9), "no limit");
    }

    #[test]
    fn batches_cover_everything_and_grow_when_they_are_quick() {
        let mut whole = Batches::new(false);
        assert_eq!(whole.end(0, 5000), 5000);

        let mut batches = Batches::new(true);
        let (mut start, mut rounds) = (0, 0);
        while start < 5000 {
            let end = batches.end(start, 5000);
            assert!(end > start);
            batches.done();
            start = end;
            rounds += 1;
        }
        assert_eq!(start, 5000);
        assert!(rounds < 40, "{rounds} batches");
    }
}
