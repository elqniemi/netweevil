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

/// Makes the C library return freed memory early for the rest of the
/// process.
///
/// By default every thread keeps up to 64 MB of freed memory for reuse, and
/// the size from which blocks are returned at once grows with use. A build
/// frees large arrays on every thread, so both are fixed here. This is a
/// process-wide setting: call it from a process that only builds a dataset,
/// not from one that also answers queries.
pub fn return_freed_memory_early() {
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    // SAFETY: `mallopt` takes plain integers and the allocator's own locks.
    unsafe {
        libc::mallopt(libc::M_MMAP_THRESHOLD, 1 << 20);
        libc::mallopt(libc::M_TRIM_THRESHOLD, 4 << 20);
    }
}
