//! Parallel builds behind a lock or a lazy cell.

/// Runs `build` for a caller that holds a lock or initializes a lazy cell
/// other threads can wait on, when `build` uses rayon.
///
/// On the shared pool such a build can block for good: a worker that waits
/// for a part of the build takes another job, for example the next origin
/// of a batch, which then waits for the same cell. All workers can also be
/// waiting for the cell when its build needs one. So the build gets a pool
/// of its own, and the caller waits without taking other jobs. Starting the
/// threads takes well under a millisecond per pool; use it for builds that
/// happen once per engine, not for each request.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn build_detached<R: Send>(build: impl FnOnce() -> R + Send) -> R {
    let pool = match rayon::ThreadPoolBuilder::new()
        .num_threads(rayon::current_num_threads())
        .thread_name(|index| format!("engine-build-{index}"))
        .build()
    {
        Ok(pool) => pool,
        Err(error) => {
            tracing::warn!(%error, "no threads for an engine build; using the shared pool");
            return build();
        }
    };
    if rayon::current_thread_index().is_none() {
        return pool.install(build);
    }
    // A rayon worker that waits for another pool keeps taking jobs of its
    // own; a plain thread does not.
    std::thread::scope(|scope| {
        scope
            .spawn(|| pool.install(build))
            .join()
            .unwrap_or_else(|panic| std::panic::resume_unwind(panic))
    })
}

/// There are no threads to wait for on this target.
#[cfg(target_arch = "wasm32")]
pub(crate) fn build_detached<R>(build: impl FnOnce() -> R) -> R {
    build()
}

#[cfg(test)]
mod tests {
    use std::sync::{OnceLock, mpsc};
    use std::time::Duration;

    use super::build_detached;

    /// The first worker builds the cell. The second takes the two jobs that
    /// read it, waits in one and leaves the other in its queue. The third
    /// takes half of the build, so the first waits for that half, and would
    /// take the queued job if it waited as a worker.
    #[test]
    fn jobs_can_share_a_cell_with_a_parallel_build() {
        let (done, finished) = mpsc::channel();
        std::thread::spawn(move || {
            let pause = |ms| std::thread::sleep(Duration::from_millis(ms));
            let pool = rayon::ThreadPoolBuilder::new()
                .num_threads(3)
                .build()
                .unwrap();
            for _ in 0..40 {
                let cell = OnceLock::new();
                let read = || {
                    *cell.get_or_init(|| {
                        build_detached(|| rayon::join(|| pause(3), || pause(5)));
                        7
                    })
                };
                let read_twice = || rayon::join(read, read);
                let (jobs, ()) =
                    pool.install(|| rayon::join(|| rayon::join(read, read_twice), || pause(1)));
                assert_eq!(jobs, (7, (7, 7)));
            }
            done.send(()).unwrap();
        });
        finished
            .recv_timeout(Duration::from_secs(60))
            .expect("the jobs and the build wait for each other");
    }
}
