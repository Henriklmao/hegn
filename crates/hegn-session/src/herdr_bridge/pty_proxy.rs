//! Transparent host PTY wrapper for the interactive SSH client.
//!
//! The wrapped `ssh` child runs on a fresh pseudo terminal owned by a raw-mode
//! host terminal. The parent forwards bytes in both directions through a single
//! `poll()` loop (no stray stdin reader thread outlives `ssh`), strips Herdr
//! sideband sequences from the child's output through [`OscFilter`] and feeds
//! the parsed messages into [`HerdrReporter`]. The child's exact exit status
//! is returned to the caller.

use std::fs::File;
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::process::CommandExt;
use std::process::{Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicI32, Ordering};

use super::protocol::{AgentState, BridgeMessage, KnownHerdrAgent, OscFilter};
use super::reporter::HerdrReporter;

const READ_CHUNK: usize = 8192;
const MAX_INPUT_BUFFER: usize = 64 * 1024;

/// Run `command` attached to a fresh PTY and proxy the host terminal.
///
/// `stdin_fd` and `stdout_fd` are borrowed descriptors, normally
/// `STDIN_FILENO` and `STDOUT_FILENO`. Tests may pass files or pipes; raw mode,
/// window-size propagation and `SIGWINCH` handling activate only for actual
/// terminals.
///
/// When `initial_agent` names a known Herdr agent it is reported as `idle`
/// before proxying starts. Parsed [`BridgeMessage`]s are forwarded to
/// `reporter`. Spawn failures are returned as [`io::Error`] so the SSH client
/// can classify missing binaries as `SshError::MissingClient`.
pub fn run_pty_proxy(
    command: Command,
    initial_agent: Option<&str>,
    reporter: Option<HerdrReporter>,
    stdin_fd: RawFd,
    stdout_fd: RawFd,
) -> io::Result<ExitStatus> {
    let result = run_proxy_inner(
        command,
        initial_agent,
        reporter.as_ref(),
        stdin_fd,
        stdout_fd,
    );
    // Release agents only after the inner guard restored the host terminal.
    drop(reporter);
    result
}

fn run_proxy_inner(
    mut command: Command,
    initial_agent: Option<&str>,
    reporter: Option<&HerdrReporter>,
    stdin_fd: RawFd,
    stdout_fd: RawFd,
) -> io::Result<ExitStatus> {
    let stdin_tty = is_tty(stdin_fd);
    let stdout_tty = is_tty(stdout_fd);
    let host_tty = stdin_tty || stdout_tty;

    let _raw_guard = if stdin_tty {
        Some(RawModeGuard::enter(stdin_fd)?)
    } else {
        None
    };

    let initial_size = current_winsize(stdout_fd).or_else(|| current_winsize(stdin_fd));
    let (master, slave) = open_pty(initial_size.as_ref())?;
    set_nonblocking(master.as_raw_fd())?;
    if let Some(size) = &initial_size {
        // `openpty` applies the size to the slave; mirror it on the master so
        // early window-size changes are consistent.
        unsafe {
            libc::ioctl(master.as_raw_fd(), libc::TIOCSWINSZ, size);
        }
    }

    let winch_guard = if host_tty {
        Some(WinchGuard::install()?)
    } else {
        None
    };

    let slave_raw = slave.as_raw_fd();
    command
        .stdin(Stdio::from(File::from(slave.try_clone()?)))
        .stdout(Stdio::from(File::from(slave.try_clone()?)))
        .stderr(Stdio::from(File::from(slave.try_clone()?)));
    // SAFETY: `pre_exec` runs between fork and exec; the closure only calls
    // async-signal-safe libc functions on inherited descriptors.
    unsafe {
        command.pre_exec(move || {
            if libc::setsid() == -1 {
                return Err(io::Error::last_os_error());
            }
            if libc::ioctl(slave_raw, libc::TIOCSCTTY, 0) == -1 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let mut child = command.spawn()?;
    // Close the parent's slave copies (the original and the three Stdio
    // handles retained by `Command`) so the master sees HUP when the child
    // exits.
    drop(command);
    drop(slave);

    let result = proxy_loop(
        &mut child,
        master.as_raw_fd(),
        stdin_fd,
        stdout_fd,
        initial_agent,
        reporter,
        winch_guard.as_ref(),
    );
    match result {
        Ok(status) => Ok(status),
        Err(error) => {
            let _ = child.kill();
            let _ = child.wait();
            Err(error)
        }
    }
}

fn proxy_loop(
    child: &mut std::process::Child,
    master_fd: RawFd,
    stdin_fd: RawFd,
    stdout_fd: RawFd,
    initial_agent: Option<&str>,
    reporter: Option<&HerdrReporter>,
    winch: Option<&WinchGuard>,
) -> io::Result<ExitStatus> {
    if let (Some(label), Some(reporter)) = (initial_agent, reporter)
        && let Some(agent) = KnownHerdrAgent::parse(label)
    {
        reporter.report(agent, AgentState::Idle);
    }

    let mut filter = OscFilter::new();
    let mut filtered = Vec::new();
    let mut to_master: Vec<u8> = Vec::new();
    let mut read_buf = [0u8; READ_CHUNK];
    let mut stdin_open = true;
    let mut master_open = true;
    let mut pollfds: Vec<libc::pollfd> = Vec::with_capacity(3);

    while master_open {
        pollfds.clear();
        let stdin_index = if stdin_open && to_master.len() < MAX_INPUT_BUFFER {
            pollfds.push(libc::pollfd {
                fd: stdin_fd,
                events: libc::POLLIN,
                revents: 0,
            });
            Some(pollfds.len() - 1)
        } else {
            None
        };
        let master_index = pollfds.len();
        let mut master_events = libc::POLLIN;
        if !to_master.is_empty() {
            master_events |= libc::POLLOUT;
        }
        pollfds.push(libc::pollfd {
            fd: master_fd,
            events: master_events,
            revents: 0,
        });
        let winch_index = winch.map(|guard| {
            pollfds.push(libc::pollfd {
                fd: guard.read_fd,
                events: libc::POLLIN,
                revents: 0,
            });
            pollfds.len() - 1
        });

        let ready = unsafe { libc::poll(pollfds.as_mut_ptr(), pollfds.len() as libc::nfds_t, -1) };
        if ready < 0 {
            let error = io::Error::last_os_error();
            if error.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(error);
        }
        if ready == 0 {
            continue;
        }

        let stdin_revents = stdin_index.map_or(0, |index| pollfds[index].revents);
        let master_revents = pollfds[master_index].revents;
        let winch_revents = winch_index.map_or(0, |index| pollfds[index].revents);

        if winch_revents != 0
            && let Some(guard) = winch
        {
            guard.drain();
            if let Some(size) = current_winsize(stdout_fd).or_else(|| current_winsize(stdin_fd)) {
                unsafe {
                    libc::ioctl(master_fd, libc::TIOCSWINSZ, &size);
                }
            }
        }

        if master_revents & (libc::POLLIN | libc::POLLHUP | libc::POLLERR) != 0 {
            let count = unsafe {
                libc::read(
                    master_fd,
                    read_buf.as_mut_ptr().cast::<libc::c_void>(),
                    read_buf.len(),
                )
            };
            if count > 0 {
                let chunk = &read_buf[..count as usize];
                filtered.clear();
                let messages = filter.push(chunk, &mut filtered);
                feed_reporter(reporter, messages);
                write_all_fd(stdout_fd, &filtered)?;
            } else if count == 0 {
                master_open = false;
            } else {
                let error = io::Error::last_os_error();
                match error.raw_os_error() {
                    Some(libc::EAGAIN) => {}
                    Some(libc::EINTR) => continue,
                    // Linux PTYs report EIO once the slave side is closed.
                    Some(libc::EIO) => master_open = false,
                    _ => return Err(error),
                }
            }
        }

        if master_revents & libc::POLLOUT != 0 {
            write_to_master(master_fd, &mut to_master);
        }

        if stdin_revents & (libc::POLLIN | libc::POLLHUP | libc::POLLERR) != 0 && stdin_open {
            let count = unsafe {
                libc::read(
                    stdin_fd,
                    read_buf.as_mut_ptr().cast::<libc::c_void>(),
                    read_buf.len(),
                )
            };
            if count > 0 {
                to_master.extend_from_slice(&read_buf[..count as usize]);
                write_to_master(master_fd, &mut to_master);
            } else if count == 0 {
                stdin_open = false;
            } else {
                let error = io::Error::last_os_error();
                match error.raw_os_error() {
                    Some(libc::EAGAIN) | Some(libc::EINTR) => {}
                    _ => stdin_open = false,
                }
            }
        }
    }

    filtered.clear();
    filter.finish(&mut filtered);
    write_all_fd(stdout_fd, &filtered)?;
    child.wait()
}

fn feed_reporter(reporter: Option<&HerdrReporter>, messages: Vec<BridgeMessage>) {
    let Some(reporter) = reporter else {
        return;
    };
    for message in messages {
        match message {
            BridgeMessage::State { agent, state } => reporter.report(agent, state),
            BridgeMessage::Release { agent } => reporter.release(agent),
        }
    }
}

fn write_to_master(master_fd: RawFd, pending: &mut Vec<u8>) {
    while !pending.is_empty() {
        let count = unsafe {
            libc::write(
                master_fd,
                pending.as_ptr().cast::<libc::c_void>(),
                pending.len(),
            )
        };
        if count > 0 {
            pending.drain(..count as usize);
            continue;
        }
        if count == 0 {
            pending.clear();
            return;
        }
        let error = io::Error::last_os_error();
        match error.raw_os_error() {
            Some(libc::EINTR) => continue,
            Some(libc::EAGAIN) => return,
            // Child side is gone (EIO/EPIPE): drop pending input.
            _ => {
                pending.clear();
                return;
            }
        }
    }
}

fn write_all_fd(fd: RawFd, mut buffer: &[u8]) -> io::Result<()> {
    while !buffer.is_empty() {
        let count =
            unsafe { libc::write(fd, buffer.as_ptr().cast::<libc::c_void>(), buffer.len()) };
        if count > 0 {
            buffer = &buffer[count as usize..];
            continue;
        }
        if count == 0 {
            return Err(io::Error::new(
                io::ErrorKind::WriteZero,
                "write returned zero bytes",
            ));
        }
        let error = io::Error::last_os_error();
        if error.kind() == io::ErrorKind::Interrupted {
            continue;
        }
        return Err(error);
    }
    Ok(())
}

fn is_tty(fd: RawFd) -> bool {
    unsafe { libc::isatty(fd) == 1 }
}

fn current_winsize(fd: RawFd) -> Option<libc::winsize> {
    let mut size: libc::winsize = unsafe { std::mem::zeroed() };
    let result = unsafe { libc::ioctl(fd, libc::TIOCGWINSZ, &mut size) };
    if result == 0 && (size.ws_row != 0 || size.ws_col != 0) {
        Some(size)
    } else {
        None
    }
}

fn open_pty(size: Option<&libc::winsize>) -> io::Result<(OwnedFd, OwnedFd)> {
    let master_fd = unsafe { libc::posix_openpt(libc::O_RDWR | libc::O_NOCTTY | libc::O_CLOEXEC) };
    if master_fd < 0 {
        return Err(io::Error::last_os_error());
    }
    let master = unsafe { OwnedFd::from_raw_fd(master_fd) };
    if unsafe { libc::grantpt(master.as_raw_fd()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    if unsafe { libc::unlockpt(master.as_raw_fd()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    let mut name = [0 as libc::c_char; 128];
    let result = unsafe { libc::ptsname_r(master.as_raw_fd(), name.as_mut_ptr(), name.len()) };
    if result != 0 {
        let code = if result > 0 {
            result
        } else {
            io::Error::last_os_error()
                .raw_os_error()
                .unwrap_or(libc::EINVAL)
        };
        return Err(io::Error::from_raw_os_error(code));
    }
    let slave_fd = unsafe {
        libc::open(
            name.as_ptr(),
            libc::O_RDWR | libc::O_NOCTTY | libc::O_CLOEXEC,
        )
    };
    if slave_fd < 0 {
        return Err(io::Error::last_os_error());
    }
    let slave = unsafe { OwnedFd::from_raw_fd(slave_fd) };
    if let Some(size) = size
        && unsafe { libc::ioctl(slave.as_raw_fd(), libc::TIOCSWINSZ, size) } != 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok((master, slave))
}

fn set_nonblocking(fd: RawFd) -> io::Result<()> {
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    if flags < 0 {
        return Err(io::Error::last_os_error());
    }
    if unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

struct RawModeGuard {
    fd: RawFd,
    original: libc::termios,
}

impl RawModeGuard {
    fn enter(fd: RawFd) -> io::Result<Self> {
        let mut original: libc::termios = unsafe { std::mem::zeroed() };
        if unsafe { libc::tcgetattr(fd, &mut original) } != 0 {
            return Err(io::Error::last_os_error());
        }
        let mut raw = original;
        unsafe { libc::cfmakeraw(&mut raw) };
        if unsafe { libc::tcsetattr(fd, libc::TCSANOW, &raw) } != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Self { fd, original })
    }
}

impl Drop for RawModeGuard {
    fn drop(&mut self) {
        unsafe {
            libc::tcsetattr(self.fd, libc::TCSANOW, &self.original);
        }
    }
}

static WINCH_WRITE_FD: AtomicI32 = AtomicI32::new(-1);

extern "C" fn handle_sigwinch(_: libc::c_int) {
    unsafe {
        let saved_errno = *libc::__errno_location();
        let fd = WINCH_WRITE_FD.load(Ordering::Acquire);
        if fd >= 0 {
            let byte: u8 = 1;
            libc::write(fd, (&byte as *const u8).cast::<libc::c_void>(), 1);
        }
        *libc::__errno_location() = saved_errno;
    }
}

struct WinchGuard {
    read_fd: RawFd,
    write_fd: RawFd,
    previous: libc::sigaction,
}

impl WinchGuard {
    fn install() -> io::Result<Self> {
        let mut pipe = [-1 as libc::c_int; 2];
        if unsafe { libc::pipe2(pipe.as_mut_ptr(), libc::O_CLOEXEC | libc::O_NONBLOCK) } != 0 {
            return Err(io::Error::last_os_error());
        }
        let mut action: libc::sigaction = unsafe { std::mem::zeroed() };
        action.sa_sigaction = handle_sigwinch as *const () as libc::sighandler_t;
        action.sa_flags = libc::SA_RESTART;
        unsafe {
            libc::sigemptyset(&mut action.sa_mask);
        }
        WINCH_WRITE_FD.store(pipe[1], Ordering::SeqCst);
        let mut previous: libc::sigaction = unsafe { std::mem::zeroed() };
        if unsafe { libc::sigaction(libc::SIGWINCH, &action, &mut previous) } != 0 {
            let error = io::Error::last_os_error();
            WINCH_WRITE_FD.store(-1, Ordering::SeqCst);
            unsafe {
                libc::close(pipe[0]);
                libc::close(pipe[1]);
            }
            return Err(error);
        }
        Ok(Self {
            read_fd: pipe[0],
            write_fd: pipe[1],
            previous,
        })
    }

    fn drain(&self) {
        let mut buffer = [0u8; 64];
        loop {
            let count = unsafe {
                libc::read(
                    self.read_fd,
                    buffer.as_mut_ptr().cast::<libc::c_void>(),
                    buffer.len(),
                )
            };
            if count <= 0 {
                break;
            }
        }
    }
}

impl Drop for WinchGuard {
    fn drop(&mut self) {
        // Stop new signal writes before restoring the handler and closing the
        // descriptors so a late signal never targets a reused fd number.
        WINCH_WRITE_FD.store(-1, Ordering::Release);
        unsafe {
            libc::sigaction(libc::SIGWINCH, &self.previous, std::ptr::null_mut());
            libc::close(self.read_fd);
            libc::close(self.write_fd);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    use std::path::{Path, PathBuf};

    fn write_script(dir: &Path, name: &str, body: &str) -> PathBuf {
        let path = dir.join(name);
        std::fs::write(&path, format!("#!/bin/sh\n{body}")).unwrap();
        let mut permissions = std::fs::metadata(&path).unwrap().permissions();
        permissions.set_mode(0o755);
        std::fs::set_permissions(&path, permissions).unwrap();
        path
    }

    fn fake_herdr(dir: &Path, log: &Path) -> PathBuf {
        let escaped = log.display().to_string().replace('\'', "'\\''");
        write_script(
            dir,
            "fake-herdr",
            &format!("printf '%s\\n' \"$*\" >> '{escaped}'\n"),
        )
    }

    fn run_script(
        script: &Path,
        initial_agent: Option<&str>,
        reporter: Option<HerdrReporter>,
    ) -> (ExitStatus, Vec<u8>) {
        let out_path = script.with_extension("out");
        let out = std::fs::File::create(&out_path).unwrap();
        let input = std::fs::File::open("/dev/null").unwrap();
        let command = Command::new(script);
        let status = run_pty_proxy(
            command,
            initial_agent,
            reporter,
            input.as_raw_fd(),
            out.as_raw_fd(),
        )
        .unwrap();
        drop(out);
        (status, std::fs::read(&out_path).unwrap())
    }

    #[test]
    fn proxies_output_strips_osc_and_preserves_exit_status() {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("herdr.log");
        let herdr = fake_herdr(dir.path(), &log);
        let script = write_script(
            dir.path(),
            "fake-ssh",
            "printf 'hello '\n\
             printf '\\033]7337;hegn-herdr;v1;{\"op\":\"st'\n\
             printf 'ate\",\"agent\":\"claude\",\"state\":\"working\"}\\007mid\\033]0;title\\007bye\\n'\n\
             exit 7\n",
        );
        let reporter = HerdrReporter::new(&herdr, "pane-7");
        let (status, output) = run_script(&script, None, Some(reporter));
        assert_eq!(status.code(), Some(7));

        let text = String::from_utf8_lossy(&output).replace("\r\n", "\n");
        assert!(text.contains("hello mid"), "{text:?}");
        assert!(text.contains("bye"), "{text:?}");
        assert!(text.contains("\x1b]0;title\x07"), "{text:?}");
        assert!(!text.contains("hegn-herdr"), "{text:?}");
        assert!(!text.contains("7337"), "{text:?}");

        let source = format!("hegn:{}", std::process::id());
        let log_text = std::fs::read_to_string(&log).unwrap();
        let lines: Vec<&str> = log_text.lines().collect();
        assert_eq!(lines.len(), 2, "{lines:?}");
        assert!(
            lines[0].starts_with(&format!(
                "pane report-agent pane-7 --source {source} --agent claude --state working --seq "
            )),
            "{}",
            lines[0]
        );
        assert!(
            lines[1].starts_with(&format!(
                "pane release-agent pane-7 --source {source} --agent claude --seq "
            )),
            "{}",
            lines[1]
        );
    }

    #[test]
    fn initial_agent_is_reported_idle_and_released() {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("herdr.log");
        let herdr = fake_herdr(dir.path(), &log);
        let script = write_script(dir.path(), "fake-ssh", "exit 0\n");
        let reporter = HerdrReporter::new(&herdr, "pane-9");
        let (status, output) = run_script(&script, Some("opencode"), Some(reporter));
        assert_eq!(status.code(), Some(0));
        assert!(output.is_empty());

        let source = format!("hegn:{}", std::process::id());
        let log_text = std::fs::read_to_string(&log).unwrap();
        let lines: Vec<&str> = log_text.lines().collect();
        assert_eq!(lines.len(), 2, "{lines:?}");
        assert!(
            lines[0].starts_with(&format!(
                "pane report-agent pane-9 --source {source} --agent opencode --state idle --seq "
            )),
            "{}",
            lines[0]
        );
        assert!(
            lines[1].starts_with(&format!(
                "pane release-agent pane-9 --source {source} --agent opencode --seq "
            )),
            "{}",
            lines[1]
        );
    }

    #[test]
    fn unknown_initial_agent_is_not_reported() {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("herdr.log");
        let herdr = fake_herdr(dir.path(), &log);
        let script = write_script(dir.path(), "fake-ssh", "exit 0\n");
        let reporter = HerdrReporter::new(&herdr, "pane-9");
        let (status, _) = run_script(&script, Some("rm -rf /"), Some(reporter));
        assert_eq!(status.code(), Some(0));
        assert!(!log.exists());
    }

    #[test]
    fn forwards_stdin_to_the_child_pty() {
        let dir = tempfile::tempdir().unwrap();
        let script = write_script(
            dir.path(),
            "fake-ssh",
            "IFS= read -r line\nprintf 'got:%s\\n' \"$line\"\nexit 0\n",
        );
        let out_path = dir.path().join("out");
        let out = std::fs::File::create(&out_path).unwrap();
        let input_path = dir.path().join("in");
        std::fs::write(&input_path, b"hello\n").unwrap();
        let input = std::fs::File::open(&input_path).unwrap();
        let command = Command::new(&script);
        let status =
            run_pty_proxy(command, None, None, input.as_raw_fd(), out.as_raw_fd()).unwrap();
        assert_eq!(status.code(), Some(0));
        drop(out);
        let text = String::from_utf8_lossy(&std::fs::read(&out_path).unwrap())
            .replace("\r\n", "\n")
            .replace('\r', "");
        assert!(text.contains("got:hello"), "{text:?}");
    }
}
