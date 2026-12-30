//! Process and socket helpers.
//!
//! PID files and `session.json` outlive crashes and reboots, so termination is
//! only ever attempted after the process identity has been verified. Socket
//! cleanup similarly refuses to remove anything that is not a socket.

use std::fs;
use std::os::unix::fs::FileTypeExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};

use hegn_session::relay;
use hegn_shared::process::executable_matches;
pub use hegn_shared::process::process_alive;

/// Whether `pid` is alive *and* still runs the expected executable.
///
/// PID files and `session.json` outlive crashes and reboots. Without this check
/// a recycled PID could make hegn report a stale VM as running, or worse, send
/// SIGKILL to an unrelated process. Absolute paths are compared against
/// `/proc/<pid>/exe`; argv[0] is only a fallback.
pub fn process_matches(pid: u32, binary: &Path) -> bool {
    executable_matches(pid, binary)
}

pub(super) fn terminate(pid: u32, binary: &Path) {
    if !process_matches(pid, binary) {
        return;
    }
    signal_and_wait(pid, || process_matches(pid, binary));
}

pub(super) fn terminate_relay(pid: u32, binary: &Path) {
    if !relay::process_matches_relay(pid, binary) {
        return;
    }
    signal_and_wait(pid, || relay::process_matches_relay(pid, binary));
}

pub(super) fn terminate_autosave(pid: u32, binary: &Path) {
    if !super::autosave::process_matches(pid, binary) {
        return;
    }
    signal_and_wait(pid, || super::autosave::process_matches(pid, binary));
}

/// Terminate the idle-suspend worker, unless this *is* that worker.
///
/// The worker suspends the VM by calling into `stop_locked`, which reaches this
/// function with the worker's own pid. Signaling it would kill the process that
/// is halfway through writing the suspend marker.
pub(super) fn terminate_idle(pid: u32, binary: &Path) {
    if is_self(pid) || !super::idle::process_matches(pid, binary) {
        return;
    }
    signal_and_wait(pid, || super::idle::process_matches(pid, binary));
}

/// Terminate the automatic update worker, unless this *is* that worker.
///
/// A rollback stops and restarts the VM from inside the update worker, so
/// signaling the recorded pid would kill the process performing the rollback.
pub(super) fn terminate_updatewatch(pid: u32, binary: &Path) {
    if is_self(pid) || !super::update_worker::process_matches(pid, binary) {
        return;
    }
    signal_and_wait(pid, || super::update_worker::process_matches(pid, binary));
}

/// True when `pid` is the calling process.
pub(super) fn is_self(pid: u32) -> bool {
    pid == std::process::id()
}

fn signal_and_wait(pid: u32, still_running: impl Fn() -> bool) {
    // Safety: the pid was verified to belong to the expected executable.
    unsafe {
        libc::kill(pid as libc::pid_t, libc::SIGTERM);
    }
    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline {
        if !still_running() {
            return;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    if !still_running() {
        return;
    }
    // Safety: same verified process as above; escalate after the grace period.
    unsafe {
        libc::kill(pid as libc::pid_t, libc::SIGKILL);
    }
}

pub(super) fn read_pid(path: &Path) -> Option<u32> {
    hegn_shared::fs::read_to_string_bounded(path, 64)
        .ok()?
        .trim()
        .parse()
        .ok()
}

/// Reap a detached child process in the background so long-lived callers
/// (such as the TUI) do not accumulate zombie `<defunct>` children whose PIDs
/// still answer `kill(pid, 0) == 0`.
pub(super) fn reap_child(mut child: std::process::Child) {
    let _ = std::thread::Builder::new()
        .name(format!("hegn-reap-{}", child.id()))
        .spawn(move || {
            let _ = child.wait();
        });
}

/// Resolve the configured `virtiofsd` binary to an absolute path when possible
/// so `executable_matches` can verify `/proc/<pid>/exe` rather than falling
/// back to spoofable `argv[0]`.
pub(super) fn resolved_virtiofsd_bin(config: &hegn_config::Config) -> PathBuf {
    config
        .resolved_virtiofsd()
        .unwrap_or_else(|| config.virtiofsd_bin.clone())
}

pub(super) fn hegn_binary() -> Result<PathBuf> {
    hegn_shared::process::current_exe().context("failed to locate the hegn executable")
}

pub(super) fn is_socket(path: &Path) -> bool {
    fs::symlink_metadata(path)
        .map(|meta| meta.file_type().is_socket())
        .unwrap_or(false)
}

/// Remove a socket or stale socket file, but never a regular file or symlink.
pub(super) fn remove_socket(path: &Path) -> Result<()> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_socket() => fs::remove_file(path)
            .with_context(|| format!("failed to remove stale socket {}", path.display())),
        Ok(_) => bail!(
            "refusing to replace {}: it exists and is not a socket",
            path.display()
        ),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(err).with_context(|| format!("failed to inspect {}", path.display())),
    }
}

pub(super) fn ensure_socket(path: &Path) -> Result<()> {
    if is_socket(path) {
        return Ok(());
    }
    match fs::symlink_metadata(path) {
        Ok(_) => bail!(
            "refusing to use {}: it exists and is not a socket",
            path.display()
        ),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => bail!(
            "no Cloud Hypervisor API socket at {} — start a VM first",
            path.display()
        ),
        Err(err) => Err(err).with_context(|| format!("failed to inspect {}", path.display())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn process_alive_detects_self() {
        assert!(process_alive(std::process::id()));
        assert!(!process_alive(4_000_000_000));
    }

    #[test]
    fn is_self_matches_only_the_current_process() {
        assert!(is_self(std::process::id()));
        assert!(!is_self(std::process::id().saturating_add(1)));
        assert!(!is_self(0));
    }

    #[test]
    fn process_alive_rejects_pid_zero_and_out_of_range() {
        // `kill(0, 0)` probes hegn's own process group and would otherwise
        // report true (and allow terminate(0) to signal our own group).
        assert!(!process_alive(0));
        assert!(!process_alive(u32::MAX));
        assert!(!process_alive(i32::MAX as u32 + 1));
    }

    #[test]
    fn process_matches_verifies_the_executable() {
        let exe = std::env::current_exe().unwrap();
        assert!(process_matches(std::process::id(), &exe));
        assert!(!process_matches(
            std::process::id(),
            Path::new("/definitely/not/this-binary")
        ));
        assert!(!process_matches(0, &exe));
    }

    #[test]
    fn socket_cleanup_refuses_regular_files() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("cloud-hypervisor.sock");
        std::fs::write(&path, b"not a socket").unwrap();
        let err = remove_socket(&path).unwrap_err().to_string();
        assert!(err.contains("not a socket"), "{err}");
        assert_eq!(std::fs::read(&path).unwrap(), b"not a socket");
    }

    #[test]
    fn read_pid_handles_missing_garbage_and_whitespace() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(read_pid(&dir.path().join("missing.pid")), None);

        let garbage = dir.path().join("garbage.pid");
        std::fs::write(&garbage, b"not-a-pid\n").unwrap();
        assert_eq!(read_pid(&garbage), None);

        let signed = dir.path().join("signed.pid");
        std::fs::write(&signed, b"-1\n").unwrap();
        assert_eq!(read_pid(&signed), None);

        let valid = dir.path().join("valid.pid");
        std::fs::write(&valid, b"  4321\n").unwrap();
        assert_eq!(read_pid(&valid), Some(4321));
    }

    #[test]
    fn remove_socket_removes_a_real_socket() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("console.sock");
        let listener = std::os::unix::net::UnixListener::bind(&path).unwrap();
        assert!(is_socket(&path));
        remove_socket(&path).unwrap();
        assert!(!path.exists());
        drop(listener);
    }

    #[test]
    fn remove_socket_refuses_symlinks_and_leaves_the_target() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("target");
        std::fs::write(&target, b"do not delete").unwrap();
        let link = dir.path().join("api.sock");
        std::os::unix::fs::symlink(&target, &link).unwrap();

        let err = remove_socket(&link).unwrap_err().to_string();
        assert!(err.contains("not a socket"), "{err}");
        assert!(link.is_symlink());
        assert_eq!(std::fs::read(&target).unwrap(), b"do not delete");
    }

    #[test]
    fn is_socket_distinguishes_sockets_from_regular_files() {
        let dir = tempfile::tempdir().unwrap();
        let regular = dir.path().join("regular");
        std::fs::write(&regular, b"x").unwrap();
        assert!(!is_socket(&regular));
        assert!(!is_socket(&dir.path().join("missing")));

        let socket = dir.path().join("sock");
        let _listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
        assert!(is_socket(&socket));
    }

    #[test]
    fn process_matches_rejects_paths_without_a_binary_name() {
        let exe = std::env::current_exe().unwrap();
        assert!(!process_matches(std::process::id(), Path::new("/")));
        assert!(!process_matches(std::process::id(), Path::new("")));
        assert!(process_matches(std::process::id(), &exe));
    }

    #[test]
    fn ensure_socket_reports_a_missing_api_socket() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("cloud-hypervisor.sock");
        let err = ensure_socket(&path).unwrap_err().to_string();
        assert!(err.contains("no Cloud Hypervisor API socket"), "{err}");
        assert!(err.contains(&path.display().to_string()), "{err}");
    }

    #[test]
    fn ensure_socket_rejects_regular_files_and_symlinks() {
        let dir = tempfile::tempdir().unwrap();
        let regular = dir.path().join("cloud-hypervisor.sock");
        std::fs::write(&regular, b"not a socket").unwrap();
        let err = ensure_socket(&regular).unwrap_err().to_string();
        assert!(err.contains("not a socket"), "{err}");
        assert_eq!(std::fs::read(&regular).unwrap(), b"not a socket");

        let target = dir.path().join("target");
        std::fs::write(&target, b"keep me").unwrap();
        let link = dir.path().join("linked.sock");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        let err = ensure_socket(&link).unwrap_err().to_string();
        assert!(err.contains("not a socket"), "{err}");
        assert_eq!(std::fs::read(&target).unwrap(), b"keep me");

        let socket = dir.path().join("real.sock");
        let _listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
        assert!(ensure_socket(&socket).is_ok());
    }
}
