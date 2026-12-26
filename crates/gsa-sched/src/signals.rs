//! Signal receipt and teardown (contract §K.3).
//!
//! The first signal sends ONE `SIGTERM` to each lane's process group, starts
//! a shared grace window, then `SIGKILL`s survivors; a second signal
//! escalates immediately. Receipt is delivered to the supervisor loop as an
//! event: the handler is async-signal-safe (an atomic store plus one `write(2)`
//! to a self-pipe) and a reader thread forwards the byte onto the event
//! channel, so the supervisor never polls.
//!
//! The grace window is the fish engine's `_LANE_STOP_GRACE_S` seam carried
//! over unchanged: an unadvertised, non-roster override (`_GSA_STOP_GRACE_S`)
//! with a 30 s default — `docs/design/gsa-contract.md` §K.3 states the window but
//! names no knob (fixture gap G5), and fixtures must be able to tune it
//! without inventing an engine-side `GSA_*` input.

use std::io;
use std::os::unix::io::FromRawFd;
use std::sync::atomic::{AtomicI32, AtomicU64, AtomicUsize, Ordering};

pub const SIGINT: i32 = 2;
pub const SIGHUP: i32 = 1;
pub const SIGTERM: i32 = 15;
pub const SIGKILL: i32 = 9;

/// The shared teardown grace window in seconds (§K.3).
pub const STOP_GRACE_DEFAULT_S: u64 = 30;

/// `_GSA_STOP_GRACE_S` — unadvertised fixture override, same class as the
/// fish engine's `_LANE_STOP_GRACE_S`. Unparsable values fall back to the
/// default (the fish rule).
pub fn stop_grace_seconds() -> u64 {
    match std::env::var("_GSA_STOP_GRACE_S") {
        Ok(v) if !v.is_empty() => v
            .parse::<u64>()
            .ok()
            .filter(|n| *n > 0)
            .unwrap_or(STOP_GRACE_DEFAULT_S),
        _ => STOP_GRACE_DEFAULT_S,
    }
}

/// Lane-code-class code for a signal number (contract §F.1: 129/130/143).
pub fn signal_lane_code(sig: i32) -> i32 {
    match sig {
        SIGHUP => 129,
        SIGINT => 130,
        SIGTERM => 143,
        _ => 130,
    }
}

unsafe extern "C" {
    /// `signal(2)`; the handler is a raw pointer so `SIG_DFL` (null) and a
    /// real handler share one declaration.
    fn signal(sig: i32, handler: usize) -> usize;
    fn kill(pid: i32, sig: i32) -> i32;
    #[link_name = "write"]
    fn write_byte(fd: i32, buf: *const std::ffi::c_void, count: usize) -> isize;
    fn pipe(fds: *mut i32) -> i32;
    fn close(fd: i32) -> i32;
    fn flock(fd: i32, op: i32) -> i32;
    fn getuid() -> u32;
    fn fork() -> i32;
    fn setpgid(pid: i32, pgid: i32) -> i32;
    fn waitpid(pid: i32, status: *mut i32, options: i32) -> i32;
    fn clock_gettime(clk_id: i32, ts: *mut Timespec) -> i32;
}

/// `struct timespec` for `clock_gettime(2)`.
#[repr(C)]
struct Timespec {
    tv_sec: i64,
    tv_nsec: i64,
}

const CLOCK_MONOTONIC: i32 = 1;

/// Monotonic nanoseconds. Async-signal-safe (a raw `clock_gettime`), so the
/// handler can stamp a receipt and the lane can stamp its makepkg spawn on
/// one common clock: the ordering of the two tells a lane whether its child
/// was in the process group when the teardown TERM was delivered (and so
/// already got the sweep's single TERM) or escaped it by being forked later.
pub fn monotonic_ns() -> u64 {
    let mut ts = Timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    if unsafe { clock_gettime(CLOCK_MONOTONIC, &mut ts) } != 0 {
        return 0;
    }
    (ts.tv_sec as u64)
        .saturating_mul(1_000_000_000)
        .saturating_add(ts.tv_nsec as u64)
}

/// `SIG_DFL` — a terminated child must die on the teardown SIGTERM, so the
/// forked transaction child resets the receipt handlers to the default.
const SIG_DFL: usize = 0;

pub const LOCK_EX: i32 = 2;
pub const LOCK_NB: i32 = 4;

/// `flock(2)` on a raw fd (the run lock, contract §K).
pub fn flock_exclusive_nonblocking(fd: i32) -> bool {
    unsafe { flock(fd, LOCK_EX | LOCK_NB) == 0 }
}

/// `kill(2)` wrapper. A negative pid signals the whole process group.
pub fn send_signal(pid: i32, sig: i32) -> bool {
    unsafe { kill(pid, sig) == 0 }
}

/// Signal a lane's process group (contract §K.3: children run in their own
/// process group; teardown addresses the group).
pub fn signal_group(leader_pid: u32, sig: i32) {
    let _ = send_signal(-(leader_pid as i32), sig);
}

/// Where a [`fork_process_group`] call landed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Forked {
    Parent { pid: u32 },
    Child,
}

/// Fork a supervised child that runs in its OWN process group (contract
/// §K.3: the teardown SIGTERM addresses that group). The child resets the
/// signal handlers to `SIG_DFL` first — the parent's self-pipe handlers must
/// not swallow the teardown signal inside the child. Call this before any
/// other thread exists (the child then runs single-threaded).
pub fn fork_process_group() -> Result<Forked, String> {
    let pid = unsafe { fork() };
    if pid < 0 {
        return Err(format!("fork failed: {}", std::io::Error::last_os_error()));
    }
    if pid == 0 {
        unsafe {
            setpgid(0, 0);
        }
        reset_signal_handlers();
        Ok(Forked::Child)
    } else {
        Ok(Forked::Parent { pid: pid as u32 })
    }
}

/// A waited child's end state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChildExit {
    Exited(i32),
    Signaled(i32),
}

/// Blocking `waitpid(2)` on one child — readiness is delivered by the kernel
/// (run it from a waiter thread, as the lane supervisor does).
pub fn wait_child(pid: u32) -> Result<ChildExit, String> {
    let mut status = 0i32;
    let reaped = unsafe { waitpid(pid as i32, &mut status, 0) };
    if reaped < 0 {
        return Err(format!(
            "waitpid({pid}) failed: {}",
            std::io::Error::last_os_error()
        ));
    }
    let low = status & 0x7f;
    if low == 0 {
        Ok(ChildExit::Exited((status >> 8) & 0xff))
    } else if low == 0x7f {
        Err(format!("child {pid} stopped instead of exiting"))
    } else {
        Ok(ChildExit::Signaled(low))
    }
}

/// Reset the three receipt handlers to `SIG_DFL` (forked children only).
pub fn reset_signal_handlers() {
    for sig in [SIGHUP, SIGTERM, SIGINT] {
        unsafe {
            signal(sig, SIG_DFL);
        }
    }
}

/// The build user (write-time ownership, rule 19): state files are created
/// as this uid and a wrong owner is repaired loudly, never silently adopted.
pub fn current_uid() -> u32 {
    unsafe { getuid() }
}

static PIPE_WRITE: AtomicI32 = AtomicI32::new(-1);
static SIGNAL_COUNT: AtomicUsize = AtomicUsize::new(0);
static FIRST_SIGNAL: AtomicI32 = AtomicI32::new(0);
static FIRST_SIGNAL_AT_NS: AtomicU64 = AtomicU64::new(0);

extern "C" fn handle_signal(sig: i32) {
    SIGNAL_COUNT.fetch_add(1, Ordering::SeqCst);
    let _ = FIRST_SIGNAL.compare_exchange(0, sig, Ordering::SeqCst, Ordering::SeqCst);
    let _ =
        FIRST_SIGNAL_AT_NS.compare_exchange(0, monotonic_ns(), Ordering::SeqCst, Ordering::SeqCst);
    let fd = PIPE_WRITE.load(Ordering::SeqCst);
    if fd >= 0 {
        let byte = sig as u8;
        unsafe {
            write_byte(fd, &byte as *const u8 as *const std::ffi::c_void, 1);
        }
    }
}

/// How many signals the process has received (the second escalates, §K.3).
pub fn signal_count() -> usize {
    SIGNAL_COUNT.load(Ordering::SeqCst)
}

/// The first signal number received (its lane code labels the interrupted
/// rows), 0 when none.
pub fn first_signal() -> i32 {
    FIRST_SIGNAL.load(Ordering::SeqCst)
}

/// Guard that tears down the self-pipe write end and resets signal handlers
/// on drop so the forwarding thread sees EOF instead of leaking per run.
pub struct SignalGuard {
    write_fd: i32,
}

impl Drop for SignalGuard {
    fn drop(&mut self) {
        reset_signal_handlers();
        let _ = PIPE_WRITE.compare_exchange(self.write_fd, -1, Ordering::SeqCst, Ordering::SeqCst);
        if self.write_fd >= 0 {
            unsafe {
                close(self.write_fd);
            }
        }
    }
}

/// The read end of the self-pipe plus its teardown guard; moving `read` into
/// the forwarder thread leaves `guard` scoped to the run.
pub struct SignalPipe {
    pub read: std::fs::File,
    pub guard: SignalGuard,
}

/// The handler address for `signal(2)`: fn item → fn pointer → address (a
/// direct item-to-integer cast is not a stable operation).
fn handler_addr() -> usize {
    let handler: extern "C" fn(i32) = handle_signal;
    handler as usize
}

/// Simple receipt tracking for lane children (contract §K.3: "SIGHUP/SIGTERM/
/// SIGINT receipt by a child is reported through the lane codes 129/143/130"):
/// an async-signal-safe flag the child checks when its makepkg child exits.
pub fn install_receipt_handlers() {
    for sig in [SIGHUP, SIGTERM, SIGINT] {
        unsafe {
            signal(sig, handler_addr());
        }
    }
}

/// The signal a lane child last received, 0 when none.
pub fn received_signal() -> i32 {
    FIRST_SIGNAL.load(Ordering::SeqCst)
}

/// Monotonic ns timestamp of the first receipt, 0 when none. Compare against
/// [`monotonic_ns`] taken at spawn: a receipt stamped BEFORE the spawn means
/// the child was not in the process group when the teardown TERM was
/// delivered and must be signalled by hand; a later stamp means the child
/// already got the group's single TERM (§K.3) and must not be re-signalled.
pub fn received_signal_at_ns() -> u64 {
    FIRST_SIGNAL_AT_NS.load(Ordering::SeqCst)
}

/// Test-only serialization for everything that installs or signals through
/// the process-global handlers: `install_handlers` owns ONE self-pipe per
/// process, so two handler-owning tests must never interleave.
#[cfg(test)]
pub static TEST_SIGNAL_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Install handlers for SIGHUP/SIGTERM/SIGINT and return the self-pipe read
/// end alongside its teardown guard. Resets the process-global receipt counters
/// for the fresh run.
pub fn install_handlers() -> io::Result<SignalPipe> {
    let mut fds = [-1i32; 2];
    if unsafe { pipe(fds.as_mut_ptr()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    SIGNAL_COUNT.store(0, Ordering::SeqCst);
    FIRST_SIGNAL.store(0, Ordering::SeqCst);
    FIRST_SIGNAL_AT_NS.store(0, Ordering::SeqCst);
    let prev = PIPE_WRITE.swap(fds[1], Ordering::SeqCst);
    if prev >= 0 {
        unsafe {
            close(prev);
        }
    }
    for sig in [SIGHUP, SIGTERM, SIGINT] {
        unsafe {
            signal(sig, handler_addr());
        }
    }
    // fds[0] is the read end; owned as a File for the reader thread.
    let read = unsafe { std::fs::File::from_raw_fd(fds[0]) };
    Ok(SignalPipe {
        read,
        guard: SignalGuard { write_fd: fds[1] },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lane_codes_follow_the_vocabulary() {
        assert_eq!(signal_lane_code(SIGHUP), 129);
        assert_eq!(signal_lane_code(SIGINT), 130);
        assert_eq!(signal_lane_code(SIGTERM), 143);
    }

    include!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../tests/isolated-env.rs"
    ));

    #[test]
    fn grace_default_is_thirty_seconds() {
        assert_eq!(STOP_GRACE_DEFAULT_S, 30);
        for (value, seconds) in [(None, 30), (Some("2"), 2), (Some("nonsense"), 30)] {
            if run_with_env(|cmd| match value {
                Some(value) => {
                    cmd.env("_GSA_STOP_GRACE_S", value);
                }
                None => {
                    cmd.env_remove("_GSA_STOP_GRACE_S");
                }
            }) {
                continue;
            }
            if std::env::var("_GSA_STOP_GRACE_S").ok().as_deref() == value {
                assert_eq!(stop_grace_seconds(), seconds);
            }
        }
    }

    #[test]
    fn self_pipe_delivers_signal_receipt() {
        let _guard = TEST_SIGNAL_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let pipe = install_handlers().expect("handlers install");
        let _signal_guard = pipe.guard;
        std::thread::spawn(move || {
            let _ = send_signal(std::process::id() as i32, SIGTERM);
        });
        use std::io::Read;
        let mut read = pipe.read;
        let mut buf = [0u8; 1];
        read.read_exact(&mut buf).expect("signal byte arrives");
        assert_eq!(buf[0] as i32, SIGTERM);
        assert_eq!(first_signal(), SIGTERM);
        assert!(signal_count() >= 1);

        // Dropping the SignalGuard closes the write end (EOF for reader) and
        // a fresh install starts with zeroed counters.
        drop(_signal_guard);
        let mut eof = [0u8; 1];
        assert_eq!(read.read(&mut eof).expect("eof read"), 0);
        let pipe2 = install_handlers().expect("reinstall");
        assert_eq!(first_signal(), 0);
        assert_eq!(signal_count(), 0);
        drop(pipe2);
    }
}
