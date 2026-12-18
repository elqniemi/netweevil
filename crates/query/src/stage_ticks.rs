//! Batched counting for the progress stages of loops over cheap units.

use netweevil_core::progress::Stage;

/// Units a worker completes before it reports them to the stage.
const TICK_BATCH: u64 = 64;

/// The units of a stage that one worker completed and has not reported
/// yet. A loop over cheap units, such as matrix cells, would otherwise
/// write the shared counter from every thread for each unit. The rest is
/// reported when the value is dropped.
pub(crate) struct StageTicks<'a> {
    stage: &'a Stage,
    pending: u64,
}

impl<'a> StageTicks<'a> {
    pub(crate) fn new(stage: &'a Stage) -> Self {
        Self { stage, pending: 0 }
    }

    /// Marks one more unit complete.
    pub(crate) fn tick(&mut self) {
        self.pending += 1;
        if self.pending >= TICK_BATCH {
            self.flush();
        }
    }

    fn flush(&mut self) {
        if self.pending > 0 {
            self.stage.advance(self.pending);
            self.pending = 0;
        }
    }
}

impl Drop for StageTicks<'_> {
    fn drop(&mut self) {
        self.flush();
    }
}

/// Marks one unit of a stage complete when it is dropped, for a loop body
/// with several ways out.
pub(crate) struct UnitDone<'a>(pub(crate) &'a Stage);

impl Drop for UnitDone<'_> {
    fn drop(&mut self) {
        self.0.advance(1);
    }
}
