//! The relay loop, its sockets and replay of the session log.

use std::fs::{self, File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::os::unix::fs::{FileTypeExt, OpenOptionsExt, PermissionsExt};
use std::os::unix::io::AsRawFd;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};

use super::INTERNAL_ARG;
use super::args::RelayArgs;

/// Maximum number of historical bytes replayed to a newly attached client.
const MAX_REPLAY_BYTES: u64 = 4 * 1024 * 1024;
/// Maximum serial log file size on disk before rotating in place to retain the
/// newest [`MAX_REPLAY_BYTES`] tail, preventing guest serial disk exhaustion.
const MAX_LOG_BYTES: u64 = 128 * 1024 * 1024;
/// Upper bound for unread terminal input held in the relay.
const MAX_PENDING_INPUT: usize = 64 * 1024;
/// Upper bound for queued outbound bytes to a slow attached client.
const MAX_CLIENT_OUTBOUND: usize = 4 * 1024 * 1024;
const READ_CHUNK: usize = 64 * 1024;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);

/// Spawn the detached relay and return its pid.
///
/// The relay's stderr is redirected to `stderr_log` instead of `/dev/null`:
/// message texts are never shown directly to the user after the detach, but a
/// failed start needs to explain *why* the relay died.
pub fn spawn(args: &RelayArgs, stderr_log: &Path) -> Result<u32> {
    let stderr = OpenOptions::new()
        .create(true)
        .truncate(true)
        .write(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(stderr_log)
        .with_context(|| format!("failed to open relay log {}", stderr_log.display()))?;
    let exe =
        hegn_shared::process::current_exe().context("failed to locate the hegn executable")?;
    let mut child = std::process::Command::new(exe)
        .arg(INTERNAL_ARG)
        .arg("--backend")
        .arg(&args.backend)
        .arg("--frontend")
        .arg(&args.frontend)
        .arg("--log")
        .arg(&args.log)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::from(stderr))
        .spawn()
        .context("failed to spawn the console relay")?;
    let pid = child.id();
    // The relay outlives this function; a tiny reaper thread prevents a
    // zombie while the TUI process is still running.
    let _ = std::thread::Builder::new()
        .name("hegn-relay-reaper".into())
        .spawn(move || {
            let _ = child.wait();
        });
    Ok(pid)
}

/// Run the relay loop until the backend disappears or the process is killed.
pub fn run(args: RelayArgs) -> Result<()> {
    let mut backend = connect_backend(&args.backend)?;
    backend
        .set_nonblocking(true)
        .context("failed to configure the serial backend")?;
    // Open the log before publishing the frontend socket: a failed log open
    // must not leave a socket behind that looks attachable.
    let mut log = open_log(&args.log)?;
    let listener = bind_frontend(&args.frontend)?;
    listener
        .set_nonblocking(true)
        .context("failed to configure the relay socket")?;

    // Safety: the frontend socket is owned by this process; remove it on a
    // clean exit. A SIGKILL leaves it behind and the next start cleans it up
    // after verifying that it is a socket.
    let _guard = SocketGuard(args.frontend.clone());
    let mut client: Option<UnixStream> = None;
    let mut pending_input: Vec<u8> = Vec::new();
    let mut client_outbound: Vec<u8> = Vec::new();
    let mut read_buf = vec![0u8; READ_CHUNK];
    let mut log_len = log.metadata().map(|m| m.len()).unwrap_or(0);

    loop {
        let mut pollfds = [libc::pollfd {
            fd: -1,
            events: 0,
            revents: 0,
        }; 3];
        pollfds[0] = libc::pollfd {
            fd: backend.as_raw_fd(),
            events: libc::POLLIN
                | if pending_input.is_empty() {
                    0
                } else {
                    libc::POLLOUT
                },
            revents: 0,
        };
        pollfds[1] = libc::pollfd {
            fd: listener.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        let mut nfds = 2usize;
        if let Some(stream) = &client {
            pollfds[2] = libc::pollfd {
                fd: stream.as_raw_fd(),
                events: libc::POLLIN
                    | if client_outbound.is_empty() {
                        0
                    } else {
                        libc::POLLOUT
                    },
                revents: 0,
            };
            nfds = 3;
        }

        // Safety: `pollfds[..nfds]` contains initialized pollfd structs.
        let ready = unsafe { libc::poll(pollfds.as_mut_ptr(), nfds as _, 200) };
        if ready < 0 {
            let err = std::io::Error::last_os_error();
            if err.kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            return Err(err).context("console relay poll failed");
        }

        // Backend first: guest output is never dropped in favour of input.
        if pollfds[0].revents & (libc::POLLIN | libc::POLLHUP | libc::POLLERR | libc::POLLNVAL) != 0
        {
            match read_backend(
                &mut backend,
                &mut read_buf,
                &mut log,
                &mut log_len,
                client.as_mut(),
                &mut client_outbound,
            ) {
                BackendRead::Data | BackendRead::Empty => {}
                BackendRead::Closed => return Ok(()),
                BackendRead::ClientGone => {
                    client = None;
                    client_outbound.clear();
                }
            }
        }

        // Accept a new client; a newer attach replaces the previous one, which
        // mirrors Cloud Hypervisor's own single-client serial socket.
        let mut accepted_new_client = false;
        if pollfds[1].revents & libc::POLLIN != 0 {
            match listener.accept() {
                Ok((stream, _)) => {
                    if let Some(old) = client.take() {
                        let _ = old.shutdown(std::net::Shutdown::Both);
                    }
                    client_outbound.clear();
                    match attach_client(stream, &mut log, &mut client_outbound) {
                        Ok(stream) => {
                            client = Some(stream);
                            accepted_new_client = true;
                        }
                        Err(err) => {
                            client_outbound.clear();
                            let _ = write_log(
                                &mut log,
                                &mut log_len,
                                format!("relay: attach failed: {err}\n").as_bytes(),
                            );
                        }
                    }
                }
                Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {}
                Err(err) => {
                    let _ = write_log(
                        &mut log,
                        &mut log_len,
                        format!("relay: accept failed: {err}\n").as_bytes(),
                    );
                }
            }
        }

        // Flush queued non-blocking outbound bytes to the attached client.
        if !client_outbound.is_empty()
            && let Some(stream) = client.as_mut()
            && flush_client_outbound(stream, &mut client_outbound).is_err()
        {
            client = None;
            client_outbound.clear();
        }

        // Terminal input. Skip stale `pollfds[2]` if we replaced `client` above,
        // and handle `POLLERR | POLLNVAL` so a broken socket never busy-loops.
        if !accepted_new_client
            && nfds == 3
            && let Some(stream) = &client
        {
            let revents = pollfds[2].revents;
            if revents & (libc::POLLERR | libc::POLLNVAL) != 0 {
                client = None;
                client_outbound.clear();
            } else if revents & (libc::POLLIN | libc::POLLHUP) != 0 {
                let mut buf = [0u8; 4096];
                match stream_read(stream, &mut buf) {
                    Ok(0) => {
                        client = None;
                        client_outbound.clear();
                    }
                    Ok(n) => {
                        let room = MAX_PENDING_INPUT.saturating_sub(pending_input.len());
                        pending_input.extend_from_slice(&buf[..n.min(room)]);
                    }
                    Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {}
                    Err(_) => {
                        client = None;
                        client_outbound.clear();
                    }
                }
            }
        }

        if !pending_input.is_empty() {
            match backend.write(&pending_input) {
                Ok(0) => {}
                Ok(n) => {
                    pending_input.drain(..n);
                }
                Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {}
                Err(err) => return Err(err).context("failed to write to the guest serial port"),
            }
        }
    }
}

enum BackendRead {
    Data,
    Empty,
    Closed,
    ClientGone,
}

fn read_backend(
    backend: &mut UnixStream,
    buf: &mut [u8],
    log: &mut File,
    log_len: &mut u64,
    mut client: Option<&mut UnixStream>,
    client_outbound: &mut Vec<u8>,
) -> BackendRead {
    match backend.read(buf) {
        Ok(0) => BackendRead::Closed,
        Ok(n) => {
            let data = &buf[..n];
            if write_log(log, log_len, data).is_err() {
                // Logging is the reason the relay exists. A broken log is a
                // hard error for the relay; the VM itself keeps running.
                return BackendRead::Closed;
            }
            if let Some(stream) = client.as_mut()
                && queue_client_output(stream, client_outbound, data).is_err()
            {
                return BackendRead::ClientGone;
            }
            BackendRead::Data
        }
        Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => BackendRead::Empty,
        Err(_) => BackendRead::Closed,
    }
}

fn stream_read(stream: &UnixStream, buf: &mut [u8]) -> std::io::Result<usize> {
    (&*stream).read(buf)
}

fn queue_client_output(
    stream: &mut UnixStream,
    outbound: &mut Vec<u8>,
    data: &[u8],
) -> std::io::Result<()> {
    if outbound.is_empty() {
        match stream.write(data) {
            Ok(n) if n == data.len() => return Ok(()),
            Ok(n) => {
                outbound.extend_from_slice(&data[n..]);
                return Ok(());
            }
            Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                outbound.extend_from_slice(data);
                return Ok(());
            }
            Err(err) => return Err(err),
        }
    }
    if outbound.len().saturating_add(data.len()) > MAX_CLIENT_OUTBOUND {
        // Drop a stalled client instead of letting outbound memory grow without
        // bound or stalling the serial backend.
        return Err(std::io::Error::new(
            std::io::ErrorKind::WouldBlock,
            "client outbound buffer full",
        ));
    }
    outbound.extend_from_slice(data);
    flush_client_outbound(stream, outbound)
}

fn flush_client_outbound<W: Write>(stream: &mut W, outbound: &mut Vec<u8>) -> std::io::Result<()> {
    let mut written = 0;
    while written < outbound.len() {
        match stream.write(&outbound[written..]) {
            Ok(0) => {
                outbound.drain(..written);
                return Err(std::io::Error::new(
                    std::io::ErrorKind::WriteZero,
                    "client socket closed",
                ));
            }
            Ok(n) => written += n,
            Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => break,
            Err(err) => {
                outbound.drain(..written);
                return Err(err);
            }
        }
    }
    outbound.drain(..written);
    Ok(())
}

fn write_log(log: &mut File, log_len: &mut u64, data: &[u8]) -> std::io::Result<()> {
    if log_len.saturating_add(data.len() as u64) > MAX_LOG_BYTES {
        rotate_log_in_place(log, log_len)?;
    }
    log.seek(SeekFrom::End(0))?;
    log.write_all(data)?;
    log.flush()?;
    *log_len = log_len.saturating_add(data.len() as u64);
    Ok(())
}

/// Retain only the newest [`MAX_REPLAY_BYTES`] tail when the serial log hits
/// [`MAX_LOG_BYTES`], preventing a flooding guest from filling the host disk.
fn rotate_log_in_place(log: &mut File, log_len: &mut u64) -> std::io::Result<()> {
    let len = log.metadata()?.len();
    let keep = len.min(MAX_REPLAY_BYTES);
    let mut tail = Vec::with_capacity(keep as usize);
    if keep > 0 {
        log.seek(SeekFrom::Start(len - keep))?;
        log.take(keep).read_to_end(&mut tail)?;
    }
    log.set_len(0)?;
    log.seek(SeekFrom::Start(0))?;
    log.write_all(&tail)?;
    log.flush()?;
    *log_len = tail.len() as u64;
    Ok(())
}

fn attach_client(
    mut stream: UnixStream,
    log: &mut File,
    outbound: &mut Vec<u8>,
) -> Result<UnixStream> {
    stream.set_nonblocking(true)?;
    replay_log(log, &mut stream, outbound)?;
    Ok(stream)
}

/// Queue the tail of the session log to a fresh client without blocking the
/// relay event loop.
fn replay_log(log: &mut File, stream: &mut UnixStream, outbound: &mut Vec<u8>) -> Result<()> {
    let len = log.metadata()?.len();
    if len == 0 {
        return Ok(());
    }
    let start = len.saturating_sub(MAX_REPLAY_BYTES);
    log.seek(SeekFrom::Start(start))?;
    let mut remaining = len - start;
    let mut buf = [0u8; 64 * 1024];
    while remaining > 0 {
        let want = remaining.min(buf.len() as u64) as usize;
        let read = log.read(&mut buf[..want])?;
        if read == 0 {
            break;
        }
        queue_client_output(stream, outbound, &buf[..read])?;
        remaining -= read as u64;
    }
    Ok(())
}

fn connect_backend(path: &Path) -> Result<UnixStream> {
    let deadline = Instant::now() + CONNECT_TIMEOUT;
    loop {
        match UnixStream::connect(path) {
            Ok(stream) => return Ok(stream),
            Err(err) if Instant::now() < deadline => {
                let retryable = matches!(
                    err.kind(),
                    std::io::ErrorKind::NotFound
                        | std::io::ErrorKind::ConnectionRefused
                        | std::io::ErrorKind::WouldBlock
                );
                if !retryable {
                    return Err(err).with_context(|| {
                        format!("failed to connect to serial socket {}", path.display())
                    });
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            Err(err) => {
                return Err(err).with_context(|| {
                    format!("timed out waiting for serial socket {}", path.display())
                });
            }
        }
    }
}

/// RAII guard that temporarily narrows the process umask.
///
/// The previous mask is restored on drop, so an early return or panic while
/// binding can not leave the process with a permissive umask.
struct UmaskGuard(libc::mode_t);

impl UmaskGuard {
    fn new(mask: libc::mode_t) -> Self {
        Self(unsafe { libc::umask(mask) })
    }
}

impl Drop for UmaskGuard {
    fn drop(&mut self) {
        unsafe {
            libc::umask(self.0);
        }
    }
}

fn bind_frontend(path: &Path) -> Result<UnixListener> {
    remove_stale_socket(path)?;
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        hegn_shared::fs::create_private_dir(parent)
            .with_context(|| format!("failed to create {}", parent.display()))?;
    }
    // Create the socket without group/other access from the very first instant.
    // The guard restores the previous mask on drop (including early returns and
    // panics); the chmod below stays as belt-and-braces.
    let _umask = UmaskGuard::new(0o077);
    let listener = UnixListener::bind(path)
        .with_context(|| format!("failed to bind relay socket {}", path.display()))?;
    fs::set_permissions(path, fs::Permissions::from_mode(0o600))
        .with_context(|| format!("failed to secure {}", path.display()))?;
    Ok(listener)
}

fn open_log(path: &Path) -> Result<File> {
    // Open with `read + write` (seeking to end on writes) instead of O_APPEND
    // so `rotate_log_in_place` can truncate and rewrite the tail cleanly.
    OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(path)
        .with_context(|| format!("failed to open serial log {}", path.display()))
}

/// Remove a stale relay socket, but never a regular file or symlink.
fn remove_stale_socket(path: &Path) -> Result<()> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_socket() => fs::remove_file(path)
            .with_context(|| format!("failed to remove stale socket {}", path.display())),
        Ok(_) => bail!(
            "refusing to replace {}: it exists and is not a socket",
            path.display()
        ),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(err).with_context(|| format!("failed to inspect {}", path.display())),
    }
}

struct SocketGuard(PathBuf);

impl Drop for SocketGuard {
    fn drop(&mut self) {
        let _ = remove_stale_socket(&self.0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::net::UnixListener as StdListener;
    use std::sync::{Mutex, MutexGuard};

    /// `bind_frontend` temporarily narrows the process-global umask, so tests
    /// that bind a socket or inspect the ambient mask must not interleave.
    fn umask_test_lock() -> MutexGuard<'static, ()> {
        static LOCK: Mutex<()> = Mutex::new(());
        LOCK.lock().unwrap_or_else(|poison| poison.into_inner())
    }

    /// Restores the ambient process umask even if the test panics.
    struct AmbientUmask(libc::mode_t);

    impl AmbientUmask {
        fn set(mask: libc::mode_t) -> Self {
            Self(unsafe { libc::umask(mask) })
        }
    }

    impl Drop for AmbientUmask {
        fn drop(&mut self) {
            unsafe {
                libc::umask(self.0);
            }
        }
    }

    #[test]
    fn frontend_refuses_to_replace_a_regular_file() {
        let _lock = umask_test_lock();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("console.sock");
        fs::write(&path, b"not a socket").unwrap();
        let err = bind_frontend(&path).unwrap_err().to_string();
        assert!(err.contains("not a socket"), "{err}");
        assert_eq!(fs::read(&path).unwrap(), b"not a socket");
    }

    #[test]
    fn frontend_replaces_a_stale_socket_and_is_private() {
        let _lock = umask_test_lock();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("console.sock");
        let _old = StdListener::bind(&path).unwrap();
        drop(_old);
        let _listener = bind_frontend(&path).unwrap();
        let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }

    #[test]
    fn socket_is_private_even_with_a_permissive_umask() {
        let _lock = umask_test_lock();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("console.sock");

        // A permissive ambient umask must not leak a wider socket mode in the
        // window before the explicit chmod runs.
        let _ambient = AmbientUmask::set(0o000);
        let listener = bind_frontend(&path);
        let restored = unsafe { libc::umask(0o000) };
        assert_eq!(restored, 0o000, "bind must restore the previous umask");

        let _listener = listener.unwrap();
        let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }

    #[test]
    fn log_is_opened_without_following_symlinks() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("target");
        fs::write(&target, b"secret").unwrap();
        let link = dir.path().join("session.log");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        assert!(open_log(&link).is_err());

        let path = dir.path().join("real.log");
        let mut log = open_log(&path).unwrap();
        let mut log_len = 0;
        write_log(&mut log, &mut log_len, b"boot\n").unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"boot\n");
        let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }

    #[test]
    fn replays_the_log_tail_to_a_new_client() {
        let dir = tempfile::tempdir().unwrap();
        let log_path = dir.path().join("session.log");
        fs::write(&log_path, b"boot complete\n").unwrap();
        let mut log = open_log(&log_path).unwrap();
        let (mut reader, mut writer) = UnixStream::pair().unwrap();
        let mut outbound = Vec::new();
        replay_log(&mut log, &mut writer, &mut outbound).unwrap();
        if !outbound.is_empty() {
            flush_client_outbound(&mut writer, &mut outbound).unwrap();
        }
        drop(writer);
        let mut out = Vec::new();
        reader.read_to_end(&mut out).unwrap();
        assert_eq!(out, b"boot complete\n");
    }

    #[test]
    fn flush_client_outbound_drains_partial_writes() {
        struct Chunked {
            written: Vec<u8>,
            chunk: usize,
        }

        impl Write for Chunked {
            fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
                let n = buf.len().min(self.chunk);
                self.written.extend_from_slice(&buf[..n]);
                Ok(n)
            }

            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }

        let mut writer = Chunked {
            written: Vec::new(),
            chunk: 3,
        };
        let mut outbound = b"abcdefghij".to_vec();
        flush_client_outbound(&mut writer, &mut outbound).unwrap();
        assert!(outbound.is_empty(), "a drained buffer keeps no bytes");
        assert_eq!(writer.written, b"abcdefghij");
    }

    #[test]
    fn flush_client_outbound_keeps_the_unwritten_tail() {
        struct Blocked {
            written: Vec<u8>,
            limit: usize,
        }

        impl Write for Blocked {
            fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
                if self.written.len() == self.limit {
                    return Err(std::io::Error::from(std::io::ErrorKind::WouldBlock));
                }
                let n = buf.len().min(self.limit - self.written.len());
                self.written.extend_from_slice(&buf[..n]);
                Ok(n)
            }

            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }

        let mut writer = Blocked {
            written: Vec::new(),
            limit: 4,
        };
        let mut outbound = b"abcdefghij".to_vec();
        flush_client_outbound(&mut writer, &mut outbound).unwrap();
        assert_eq!(writer.written, b"abcd");
        assert_eq!(
            outbound, b"efghij",
            "only the bytes written so far are drained"
        );
    }

    #[test]
    fn flush_client_outbound_keeps_the_tail_after_write_zero() {
        struct Closed {
            written: Vec<u8>,
            limit: usize,
        }

        impl Write for Closed {
            fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
                if self.written.len() == self.limit {
                    return Ok(0);
                }
                let n = buf.len().min(self.limit - self.written.len());
                self.written.extend_from_slice(&buf[..n]);
                Ok(n)
            }

            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }

        let mut writer = Closed {
            written: Vec::new(),
            limit: 4,
        };
        let mut outbound = b"abcdefghij".to_vec();
        let err = flush_client_outbound(&mut writer, &mut outbound).unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::WriteZero);
        assert_eq!(writer.written, b"abcd");
        assert_eq!(outbound, b"efghij");
    }
}
