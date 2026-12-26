//! `SIGINT` for every command, as section 5.2 of the output contract requires.
//!
//! Before a command dispatches its first effect, `SIGINT` ends it at once: the handler writes the
//! `interrupted` envelope and exits 130, and nothing happened. From [`dispatch`] on, and while a
//! [`Cooperation`] lives, `SIGINT` is only recorded. The command then resolves what it dispatched
//! for at most [`GRACE`], through [`limit`], and its result, rendered after [`finish`], reports
//! the confirmed outcome with exit 130, or 7 when it could not be confirmed. Writing that result
//! may take [`OUTPUT_GRACE`] more, so a command that settles at the last instant still reports.
//!
//! The same thread ends a command whose deadline passed when nobody reads its stderr. See
//! [`bound_stderr`].
//!
//! A command that never called [`install`], such as a unit test, is never interrupted.
use crate::contract::{self, Class, Code, Empty, Envelope, Failure, Mode};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

/// How long a command keeps resolving what it dispatched after `SIGINT`.
pub const GRACE: Duration = Duration::from_secs(5);

/// How long the final result may take to write from [`finish`] on, when that is later than
/// [`GRACE`] after `SIGINT`. A reader that stops draining then cannot hold the process longer.
/// It is also how long a command whose deadline passed keeps writing to stderr.
pub const OUTPUT_GRACE: Duration = Duration::from_secs(1);

/// What decides how `SIGINT` ends the command.
struct Phase {
    command: String,
    mode: Mode,
    /// An effect was dispatched, so the command must resolve it before it exits.
    dispatched: bool,
    /// Live [`Cooperation`]s: code that withdraws what it opened when interrupted.
    cooperating: u32,
    /// The final result's exit status, and when its output started.
    finishing: Option<(u8, Instant)>,
    /// When a command whose deadline passed started its last stderr output.
    timed_out: Option<Instant>,
}

static PHASE: Mutex<Option<Phase>> = Mutex::new(None);
/// Counted by the signal itself, so dispatch and output cancellation need no handler-thread wake.
static INTERRUPTS: AtomicUsize = AtomicUsize::new(0);
/// The [`monotonic`] time of the first `SIGINT` plus one, or 0 before it. The signal itself
/// records it, so the settlement instant is known as soon as [`interrupted`] reports it.
static FIRST_INTERRUPT: AtomicU64 = AtomicU64::new(0);

/// Nanoseconds on the clock `Instant` reads. `clock_gettime` is async-signal-safe.
fn monotonic() -> u64 {
    #[cfg(target_os = "macos")]
    const CLOCK: libc::clockid_t = libc::CLOCK_UPTIME_RAW;
    #[cfg(not(target_os = "macos"))]
    const CLOCK: libc::clockid_t = libc::CLOCK_MONOTONIC;
    let mut now = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: writes only the live timespec above.
    unsafe { libc::clock_gettime(CLOCK, &mut now) };
    (now.tv_sec as u64)
        .saturating_mul(1_000_000_000)
        .saturating_add(now.tv_nsec as u64)
}

/// When the first `SIGINT` arrived.
fn first_interrupt() -> Option<Instant> {
    let recorded = FIRST_INTERRUPT.load(Ordering::SeqCst).checked_sub(1)?;
    let ago = Duration::from_nanos(monotonic().saturating_sub(recorded));
    let now = Instant::now();
    Some(now.checked_sub(ago).unwrap_or(now))
}

/// Whether output that started at `finished` must now be cancelled: after a second `SIGINT`,
/// or once both [`GRACE`] after the first and [`OUTPUT_GRACE`] after `finished` passed.
fn output_expired(finished: Instant) -> bool {
    INTERRUPTS.load(Ordering::SeqCst) > 1
        || first_interrupt()
            .is_some_and(|at| Instant::now() >= (at + GRACE).max(finished + OUTPUT_GRACE))
}

fn phase() -> std::sync::MutexGuard<'static, Option<Phase>> {
    PHASE.lock().unwrap_or_else(|e| e.into_inner())
}

/// Takes over `SIGINT` for the command at `command`, before any effect.
pub fn install(command: &str, mode: Mode) -> Result<(), Failure> {
    let storage = || Failure::new(Code::StorageUnavailable);
    // SAFETY: the signal callback only reads the clock with async-signal-safe
    // `clock_gettime` and updates static atomics. Dispatch and `settle_by` observe SIGINT even
    // before the interrupt thread wakes to process it.
    unsafe {
        signal_hook::low_level::register(signal_hook::consts::SIGINT, || {
            let _ = FIRST_INTERRUPT.compare_exchange(
                0,
                monotonic().saturating_add(1),
                Ordering::SeqCst,
                Ordering::SeqCst,
            );
            INTERRUPTS.fetch_add(1, Ordering::SeqCst);
        })
    }
    .map_err(|_| storage())?;
    let mut signals = signal_hook::iterator::Signals::new([signal_hook::consts::SIGINT])
        .map_err(|_| storage())?;
    *phase() = Some(Phase {
        command: command.to_owned(),
        mode,
        dispatched: false,
        cooperating: 0,
        finishing: None,
        timed_out: None,
    });
    std::thread::Builder::new()
        .name("spaceterm-interrupt".into())
        .spawn(move || {
            loop {
                for _ in signals.pending() {
                    interrupted_now();
                }
                let guard = phase();
                if let Some(phase) = guard.as_ref() {
                    if let Some((exit, finished)) = phase.finishing
                        && output_expired(finished)
                    {
                        exit_output(exit);
                    }
                    if phase
                        .timed_out
                        .is_some_and(|started| started.elapsed() >= OUTPUT_GRACE)
                    {
                        // Interruption outranks the deadline.
                        exit_process(if interrupted() {
                            Class::Interrupted.exit()
                        } else {
                            Class::Deadline.exit()
                        });
                    }
                }
                drop(guard);
                std::thread::sleep(TICK);
            }
        })
        .map_err(|_| storage())?;
    Ok(())
}

fn interrupted_now() {
    let mut guard = phase();
    let Some(phase) = guard.as_mut() else {
        return;
    };
    if let Some((exit, finished)) = phase.finishing {
        if output_expired(finished) {
            exit_output(exit);
        }
        return;
    }
    if phase.dispatched || phase.cooperating > 0 {
        return;
    }
    // Nothing was dispatched, so nothing needs resolving. The lock stays held, so no effect
    // starts and no other result is written before the process exits. The main thread may hold
    // the stdout lock, so the envelope is written to the descriptors directly.
    let envelope = Envelope::error(
        phase.command.as_str(),
        None,
        Failure::new(Code::Interrupted),
        Empty {},
    );
    let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
    let mut exit = contract::render(
        &envelope,
        "",
        "",
        phase.mode,
        false,
        &mut stdout,
        &mut stderr,
    );
    if let Err(error) = write_all(libc::STDOUT_FILENO, &stdout) {
        if error.kind() == std::io::ErrorKind::BrokenPipe {
            exit = contract::EXIT_BROKEN_PIPE;
        }
    } else {
        let _ = write_all(libc::STDERR_FILENO, &stderr);
    }
    exit_process(exit);
}

/// Writes what `fd` accepts within about one [`TICK`] and leaves out the rest, so a reader that
/// stopped draining holds nothing up.
pub(crate) fn write_all(fd: libc::c_int, mut bytes: &[u8]) -> std::io::Result<()> {
    write_ready(fd, &mut bytes)
}

/// Writes all of `bytes`, waiting for a slow reader until `deadline` or `SIGINT`. Either one ends
/// it with [`std::io::ErrorKind::TimedOut`].
pub(crate) fn write_until(
    fd: libc::c_int,
    mut bytes: &[u8],
    deadline: Instant,
) -> std::io::Result<()> {
    use std::io::ErrorKind;
    while !bytes.is_empty() {
        let left = deadline.saturating_duration_since(Instant::now());
        if interrupted() || left.is_zero() {
            return Err(ErrorKind::TimedOut.into());
        }
        match write_ready(fd, &mut bytes) {
            Err(error) if error.kind() == ErrorKind::WouldBlock => {
                std::thread::sleep(TICK.min(left));
            }
            Err(error) if error.kind() != ErrorKind::Interrupted => return Err(error),
            _ => {}
        }
    }
    Ok(())
}

/// Writes what `fd` accepts within about one [`TICK`], and leaves the rest in `bytes`.
fn write_ready(fd: libc::c_int, bytes: &mut &[u8]) -> std::io::Result<()> {
    // This writer cannot wait for a reader. Restore the inherited flags afterward:
    // the parent can still share this open file description after the CLI exits.
    // SAFETY: fcntl acts only on the supplied standard descriptor.
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    if flags < 0 || unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } < 0 {
        return Err(std::io::Error::last_os_error());
    }
    let written = (|| {
        let until = Instant::now() + TICK;
        while !bytes.is_empty() {
            // SAFETY: writes at most `bytes.len()` bytes from a live buffer.
            let count = unsafe { libc::write(fd, bytes.as_ptr().cast(), bytes.len()) };
            if count < 0 {
                let error = std::io::Error::last_os_error();
                if error.kind() == std::io::ErrorKind::Interrupted && Instant::now() < until {
                    continue;
                }
                return Err(error);
            }
            *bytes = &bytes[count as usize..];
            if count == 0 || Instant::now() >= until {
                break;
            }
        }
        Ok(())
    })();
    // SAFETY: fd remains live and flags came from this descriptor before the bounded write.
    unsafe { libc::fcntl(fd, libc::F_SETFL, flags) };
    written
}

fn exit_output(exit: u8) -> ! {
    exit_process(if exit == 7 { 7 } else { 130 });
}

fn exit_process(exit: u8) -> ! {
    // SAFETY: output cancellation must not run exit cleanup that could wait for stdout's lock.
    unsafe { libc::_exit(i32::from(exit)) }
}

/// Marks the command's first effect, before it is sent. Fails with `interrupted` if `SIGINT`
/// already arrived, so the effect is never sent.
pub fn dispatch() -> Result<(), Failure> {
    let mut guard = phase();
    if let Some(phase) = guard.as_mut() {
        if interrupted() {
            return Err(Failure::new(Code::Interrupted));
        }
        phase.dispatched = true;
    }
    Ok(())
}

/// While this lives, `SIGINT` is only recorded, because the holder withdraws what it opened
/// when [`interrupted`] reports it.
pub struct Cooperation(());

impl Drop for Cooperation {
    fn drop(&mut self) {
        if let Some(phase) = phase().as_mut() {
            phase.cooperating -= 1;
        }
    }
}

/// Starts a [`Cooperation`]. Fails with `interrupted` if `SIGINT` already arrived.
pub fn cooperate() -> Result<Cooperation, Failure> {
    let mut guard = phase();
    if let Some(phase) = guard.as_mut() {
        if interrupted() {
            return Err(Failure::new(Code::Interrupted));
        }
        phase.cooperating += 1;
    }
    Ok(Cooperation(()))
}

/// Whether `SIGINT` arrived.
pub fn interrupted() -> bool {
    INTERRUPTS.load(Ordering::SeqCst) > 0
}

/// When an interrupted command must stop resolving: [`GRACE`] after `SIGINT`.
pub fn settle_by() -> Option<Instant> {
    first_interrupt().map(|at| at + GRACE)
}

/// `deadline`, or earlier once the command was interrupted.
pub fn limit(deadline: Instant) -> Instant {
    settle_by().map_or(deadline, |until| until.min(deadline))
}

/// How long to wait at most before checking for `SIGINT` again.
pub const TICK: Duration = Duration::from_millis(100);

/// Marks the final result as being written, and reports whether `SIGINT` arrived, which
/// [`crate::contract::render`] then reports. Every command calls it once, as it renders. Its
/// output has at least [`OUTPUT_GRACE`] from now.
pub fn finish(exit: u8) -> bool {
    let mut guard = phase();
    if let Some(phase) = guard.as_mut() {
        phase.finishing = Some((exit, Instant::now()));
    }
    interrupted()
}

/// Bounds the stderr output of a command whose deadline passed, while it lives. For any other
/// command it is inert and takes no lock, because [`interrupted_now`] renders while it holds one.
pub struct BoundedStderr {
    armed: bool,
}

impl Drop for BoundedStderr {
    fn drop(&mut self) {
        if self.armed
            && let Some(phase) = phase().as_mut()
        {
            phase.timed_out = None;
        }
    }
}

/// Marks the result's stdout as delivered, with only stderr left to write. A command that exits
/// `exit` because its deadline passed has [`OUTPUT_GRACE`] for it, so a reader that ignores stderr
/// cannot hold the command past its `--timeout`. Every other command waits for its reader.
pub fn bound_stderr(exit: u8) -> BoundedStderr {
    let armed = exit == Class::Deadline.exit();
    if armed && let Some(phase) = phase().as_mut() {
        phase.timed_out = Some(Instant::now());
    }
    BoundedStderr { armed }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::fd::AsRawFd as _;

    /// The setup's live steps go to stderr, which can be a pipe nobody reads.
    #[test]
    fn a_blocked_reader_does_not_hold_a_bounded_write() {
        let (_reader, writer) = std::io::pipe().unwrap();
        let (sender, written) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let result = write_all(writer.as_raw_fd(), &vec![b'x'; 1024 * 1024]);
            let _ = sender.send(result.is_err());
        });
        assert_eq!(written.recv_timeout(Duration::from_secs(5)), Ok(true));
    }

    /// Fills a pipe, then writes `text` to it for at most `limit`.
    fn write_to_a_full_pipe(
        text: &str,
        limit: Duration,
    ) -> (
        std::io::PipeReader,
        usize,
        std::thread::JoinHandle<std::io::Result<()>>,
    ) {
        let (reader, writer) = std::io::pipe().unwrap();
        let filler = vec![b'.'; 1024 * 1024];
        let mut left = filler.as_slice();
        while write_ready(writer.as_raw_fd(), &mut left).is_ok() {}
        let filled = filler.len() - left.len();
        let text = text.to_owned();
        let written = std::thread::spawn(move || {
            write_until(writer.as_raw_fd(), text.as_bytes(), Instant::now() + limit)
        });
        (reader, filled, written)
    }

    #[test]
    fn a_reader_that_resumes_before_the_deadline_gets_the_whole_text() {
        use std::io::Read as _;
        let (mut reader, filled, written) =
            write_to_a_full_pipe("Comparison Code: 123456\n", Duration::from_secs(30));
        std::thread::sleep(TICK * 3);
        assert!(!written.is_finished(), "the text waits for its reader");
        let mut shown = Vec::new();
        reader.read_to_end(&mut shown).unwrap();
        written.join().unwrap().unwrap();
        assert_eq!(&shown[filled..], b"Comparison Code: 123456\n");
    }

    #[test]
    fn a_reader_that_never_resumes_ends_the_wait_at_the_deadline() {
        let (_reader, _, written) = write_to_a_full_pipe("Comparison Code", TICK * 3);
        let error = written.join().unwrap().unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::TimedOut);
    }
}
