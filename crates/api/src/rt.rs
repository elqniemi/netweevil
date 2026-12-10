//! Where blocking work runs. Native builds hand it to Tokio's blocking pool.
//! A wasm build has one thread and no pool, so the closure runs in place and
//! the returned future is already complete.

#[cfg(not(target_family = "wasm"))]
pub(crate) use tokio::task::spawn_blocking;

#[cfg(target_family = "wasm")]
pub(crate) use inline::spawn_blocking;

#[cfg(target_family = "wasm")]
mod inline {
    use std::future::Future;
    use std::pin::Pin;
    use std::task::{Context, Poll};

    /// The finished result of a closure that already ran.
    pub(crate) struct Finished<R>(Option<R>);

    impl<R> Unpin for Finished<R> {}

    impl<R> Future for Finished<R> {
        type Output = Result<R, tokio::task::JoinError>;

        fn poll(mut self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<Self::Output> {
            Poll::Ready(Ok(self.0.take().expect("polled after completion")))
        }
    }

    pub(crate) fn spawn_blocking<F, R>(work: F) -> Finished<R>
    where
        F: FnOnce() -> R,
    {
        Finished(Some(work()))
    }
}

/// `Path::canonicalize`, which WASI does not provide. The wasm build's file
/// system has no symlinks, so resolving `.` and `..` in an existing path is
/// the same answer.
pub(crate) fn canonicalize(path: &std::path::Path) -> std::io::Result<std::path::PathBuf> {
    #[cfg(not(target_family = "wasm"))]
    {
        path.canonicalize()
    }
    #[cfg(target_family = "wasm")]
    {
        use std::path::Component;
        path.metadata()?;
        let mut resolved = std::path::PathBuf::new();
        for component in path.components() {
            match component {
                Component::CurDir => {}
                Component::ParentDir => {
                    resolved.pop();
                }
                other => resolved.push(other),
            }
        }
        Ok(resolved)
    }
}
