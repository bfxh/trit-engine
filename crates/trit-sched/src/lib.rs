//! **L0 · platform** — thread priority and affinity. The only crate allowed to call the OS (`unsafe` FFI lives here and nowhere else).
//!
//! Thread priority and CPU affinity for the frame loop.
//!
//! The pacer measures how late a loop wakes up; how late it *can* wake is a
//! property of the scheduler, not of the pacer. Two levers exist without a
//! real-time kernel:
//!
//! - **priority** — be picked before ordinary threads when the deadline lands;
//! - **affinity** — keep the loop on one core instead of letting it migrate,
//!   which is what makes a warm cache survive between frames.
//!
//! Both are process policy, so nothing is applied unless the caller asks, and both
//! can be refused: raising priority needs `CAP_SYS_NICE` (or a realtime rlimit) on
//! Linux and is usually EPERM inside a container. Every entry point returns
//! `io::Result`; a failure is the caller's to report, never a panic inside a wait.
//!
//! This is the **only** crate in the workspace with `unsafe`, because these two
//! calls have no safe wrapper in std. It is 60 lines against `kernel32` and
//! `libc`, it declares exactly the functions it calls, and it takes no
//! dependencies. Every other crate keeps `#![forbid(unsafe_code)]`.

#![deny(unsafe_code)]
#![deny(missing_docs)]

use std::io;

/// How much more often this thread should be picked than an ordinary one.
///
/// Deliberately not a realtime class: a spinning `SCHED_FIFO` thread can lock a
/// core out from under the compositor, and the frame loop does not need
/// preemption-free execution — it needs to win the wake-up race.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ThreadPriority {
    /// One notch above normal.
    AboveNormal,
    /// Two notches above normal: the highest that needs no privileges on Windows.
    /// On Linux this is `nice -10`, which does need them.
    High,
}

impl ThreadPriority {
    /// A short name for reports.
    pub fn name(&self) -> &'static str {
        match self {
            Self::AboveNormal => "above",
            Self::High => "high",
        }
    }
}

/// How many cores the OS currently reports.
///
/// `available_parallelism` honours affinity masks, so after pinning the count may
/// still read full; use it to decide whether `core + 1` exists, not to learn where
/// the thread is running.
pub fn core_count() -> usize {
    std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(1)
}

/// The calling thread's current priority, in the platform's own encoding.
///
/// Windows: the `GetThreadPriority` value relative to the process class — `0` is
/// normal, `-1` below normal, `1` above. Read it once at startup: a process
/// launched without a foreground window does not necessarily inherit normal.
/// Linux: the nice value (lower is better).
pub fn current_thread_priority() -> io::Result<i32> {
    imp::current_priority()
}

/// Raise the priority of the calling thread.
///
/// Returns the OS error when refused — inside a container that is the expected
/// outcome, not a bug.
pub fn set_current_thread_priority(priority: ThreadPriority) -> io::Result<()> {
    imp::set_priority(priority)
}

/// Pin the calling thread to one core (0-based).
///
/// The loop and the render thread on different cores is what this exists for:
/// both are latency-sensitive and they touch almost no shared data mid-frame.
pub fn pin_current_thread(core: usize) -> io::Result<()> {
    imp::pin(core)
}

#[cfg(windows)]
// The one place in the workspace where FFI is allowed; see the crate docs.
#[allow(unsafe_code)]
mod imp {
    use super::ThreadPriority;
    use std::io;

    const THREAD_PRIORITY_ABOVE_NORMAL: i32 = 1;
    const THREAD_PRIORITY_HIGHEST: i32 = 2;

    const THREAD_PRIORITY_ERROR_RETURN: i32 = 0x7fff_ffff;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetCurrentThread() -> isize;
        fn GetThreadPriority(handle: isize) -> i32;
        fn SetThreadPriority(handle: isize, priority: i32) -> i32;
        fn SetThreadAffinityMask(handle: isize, mask: usize) -> usize;
    }

    pub fn current_priority() -> io::Result<i32> {
        // SAFETY: pseudo-handle for the calling thread; no memory crosses.
        let value = unsafe { GetThreadPriority(GetCurrentThread()) };
        if value == THREAD_PRIORITY_ERROR_RETURN {
            Err(io::Error::last_os_error())
        } else {
            Ok(value)
        }
    }

    pub fn set_priority(priority: ThreadPriority) -> io::Result<()> {
        let value = match priority {
            ThreadPriority::AboveNormal => THREAD_PRIORITY_ABOVE_NORMAL,
            ThreadPriority::High => THREAD_PRIORITY_HIGHEST,
        };
        // SAFETY: GetCurrentThread returns a pseudo-handle that is always valid for
        // the calling thread, and `value` is one of the documented THREAD_PRIORITY_*
        // constants. No memory is passed across the boundary.
        let ok = unsafe { SetThreadPriority(GetCurrentThread(), value) };
        if ok == 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(())
        }
    }

    pub fn pin(core: usize) -> io::Result<()> {
        if core >= usize::BITS as usize {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "core index does not fit the affinity mask",
            ));
        }
        // SAFETY: pseudo-handle plus a mask with exactly one bit set; the call is
        // documented to fail (returning 0) rather than trap for an offline core.
        let previous = unsafe { SetThreadAffinityMask(GetCurrentThread(), 1usize << core) };
        if previous == 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(())
        }
    }
}

#[cfg(target_os = "linux")]
// The one place in the workspace where FFI is allowed; see the crate docs.
#[allow(unsafe_code)]
mod imp {
    use super::ThreadPriority;
    use std::io;

    /// `PRIO_PROCESS` from `sys/resource.h`.
    const PRIO_PROCESS: i32 = 0;
    /// `cpu_set_t` is 128 bytes on every Linux ABI Rust supports.
    const CPU_SET_BYTES: usize = 128;

    unsafe extern "C" {
        fn getpriority(which: i32, who: u32) -> i32;
        fn setpriority(which: i32, who: u32, prio: i32) -> i32;
        fn sched_setaffinity(pid: i32, cpusetsize: usize, mask: *const u8) -> i32;
        fn __errno_location() -> *mut i32;
    }

    pub fn current_priority() -> io::Result<i32> {
        // getpriority signals failure by returning -1, which is also a valid nice
        // value, so errno has to be cleared first.
        // SAFETY: the errno location is thread-local and always valid, and
        // getpriority takes no pointers.
        let value = unsafe {
            *__errno_location() = 0;
            getpriority(PRIO_PROCESS, 0)
        };
        // SAFETY: same thread-local as above, still valid.
        if value == -1 && unsafe { *__errno_location() } != 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(value)
        }
    }

    pub fn set_priority(priority: ThreadPriority) -> io::Result<()> {
        let nice = match priority {
            ThreadPriority::AboveNormal => -5,
            ThreadPriority::High => -10,
        };
        // SAFETY: setpriority with who=0 acts on the calling thread and takes no
        // pointers. Lowering nice below zero is what needs CAP_SYS_NICE.
        let rc = unsafe { setpriority(PRIO_PROCESS, 0, nice) };
        if rc != 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(())
        }
    }

    pub fn pin(core: usize) -> io::Result<()> {
        if core >= CPU_SET_BYTES * 8 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "core index does not fit cpu_set_t",
            ));
        }
        let mut mask = [0u8; CPU_SET_BYTES];
        mask[core / 8] |= 1 << (core % 8);
        // SAFETY: the buffer is exactly CPU_SET_BYTES long, which is the size we
        // tell the kernel; pid 0 means the calling thread. The kernel copies the
        // mask and does not retain the pointer.
        let rc = unsafe { sched_setaffinity(0, CPU_SET_BYTES, mask.as_ptr()) };
        if rc != 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(())
        }
    }
}

#[cfg(not(any(windows, target_os = "linux")))]
mod imp {
    use super::ThreadPriority;
    use std::io;

    pub fn current_priority() -> io::Result<i32> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "no thread priority for this platform",
        ))
    }

    pub fn set_priority(_priority: ThreadPriority) -> io::Result<()> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "no thread priority for this platform",
        ))
    }

    pub fn pin(_core: usize) -> io::Result<()> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "no thread affinity for this platform",
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pinning_to_core_zero_is_accepted() {
        pin_current_thread(0).expect("core 0");
    }

    #[test]
    fn an_impossible_core_is_rejected_without_touching_the_kernel() {
        let error = pin_current_thread(usize::MAX).expect_err("no such core");
        assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
    }

    #[test]
    fn raising_priority_succeeds_or_says_why_not() {
        // In a container this is usually EPERM: raising nice needs CAP_SYS_NICE.
        // Either outcome is correct; a panic or a silently ignored failure is not.
        match set_current_thread_priority(ThreadPriority::High) {
            Ok(()) => {}
            Err(error) => {
                let kind = error.kind();
                assert!(
                    matches!(
                        kind,
                        io::ErrorKind::PermissionDenied | io::ErrorKind::Unsupported
                    ),
                    "unexpected error raising priority: {error:?}"
                );
            }
        }
    }

    #[test]
    fn the_core_count_is_at_least_one() {
        assert!(core_count() >= 1);
    }
}
