//! Wall clock and thread helpers of the queue engine, kept in one place so
//! that the engine itself needs no clock, no sleep and no thread pool. On
//! `wasm32` the clock reads zero, the sleep returns at once and the map is
//! serial.

/// Milliseconds since the stopwatch started.
pub(crate) struct Stopwatch {
    #[cfg(not(target_arch = "wasm32"))]
    start: std::time::Instant,
}

impl Stopwatch {
    pub(crate) fn start() -> Self {
        Self {
            #[cfg(not(target_arch = "wasm32"))]
            start: std::time::Instant::now(),
        }
    }

    pub(crate) fn elapsed_ms(&self) -> u64 {
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.start.elapsed().as_millis() as u64
        }
        #[cfg(target_arch = "wasm32")]
        {
            0
        }
    }
}

pub(crate) fn sleep_ms(ms: u64) {
    #[cfg(not(target_arch = "wasm32"))]
    std::thread::sleep(std::time::Duration::from_millis(ms));
    #[cfg(target_arch = "wasm32")]
    let _ = ms;
}

/// Maps `items` in order. The result does not depend on the number of
/// threads.
pub(crate) fn par_map<T, R, F>(items: &[T], map: F) -> Vec<R>
where
    T: Sync,
    R: Send,
    F: Fn(&T) -> R + Sync + Send,
{
    #[cfg(not(target_arch = "wasm32"))]
    {
        use rayon::prelude::*;
        items.par_iter().map(map).collect()
    }
    #[cfg(target_arch = "wasm32")]
    {
        items.iter().map(map).collect()
    }
}

/// [`par_map`] over mutable items.
pub(crate) fn par_map_mut<T, R, F>(items: &mut [T], map: F) -> Vec<R>
where
    T: Send,
    R: Send,
    F: Fn(&mut T) -> R + Sync + Send,
{
    #[cfg(not(target_arch = "wasm32"))]
    {
        use rayon::prelude::*;
        items.par_iter_mut().map(map).collect()
    }
    #[cfg(target_arch = "wasm32")]
    {
        items.iter_mut().map(map).collect()
    }
}
