//! The process heap.

/// Hands the heap's free pages back to the system where the allocator keeps
/// them.
///
/// glibc's `malloc` on Linux holds on to what every thread's arena freed
/// below its top, so a launch's transient work (the driver's shader
/// compiles, font scans, the first layout of a large document) would keep
/// counting toward the process's resident memory for its whole life. The
/// heap keeps its free chunks; only their whole pages go. A few milliseconds
/// for a large heap, taking each arena's lock in turn: call it off the main
/// thread, after a burst of work. Elsewhere a no-op: those allocators return
/// free memory on their own.
#[cfg_attr(
	not(all(target_os = "linux", target_env = "gnu")),
	expect(clippy::missing_const_for_fn, reason = "glibc's body calls malloc_trim")
)]
pub fn release_free_heap() {
	#[cfg(all(target_os = "linux", target_env = "gnu"))]
	// SAFETY: `malloc_trim` takes no pointers and is safe on any thread at
	// any time; it only advises the kernel about free pages.
	unsafe {
		libc::malloc_trim(0);
	}
}
