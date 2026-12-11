//! Returns freed memory to the operating system between build stages.

/// Hands memory freed so far back to the operating system.
///
/// The stages of an import allocate arrays of different sizes on different
/// threads. The C library keeps most of what they free for reuse by the same
/// thread, so without this the resident memory of a stage includes what the
/// stages before it released. Does nothing where the C library has no such
/// call.
pub(crate) fn release_freed() {
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    // SAFETY: `malloc_trim` has no preconditions; it takes the allocator's
    // own locks and only touches free memory.
    unsafe {
        libc::malloc_trim(0);
    }
}
