//! Exclusive host lock serializing update operations for one VM.
//!
//! The lock lives in `run/update.lock` and is deliberately separate from the
//! VM lifecycle lock: an update keeps it held across a stop/start rollback so
//! idle and autosave workers can skip snapshotting while an update is active.

use std::fs::{File, OpenOptions};
use std::io;
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::io::AsRawFd;

use anyhow::{Context, Result, bail};

use super::paths::VmPaths;

/// Held exclusive flock guard; dropping the value releases the lock.
#[derive(Debug)]
pub(crate) struct UpdateLockGuard {
    _file: File,
}

/// Take the update lock or fail when another update operation holds it.
pub(crate) fn acquire(paths: &VmPaths) -> Result<UpdateLockGuard> {
    match try_acquire(paths)? {
        Some(guard) => Ok(guard),
        None => bail!("an update is already in progress"),
    }
}

/// Try to take the update lock without waiting.
pub(crate) fn try_acquire(paths: &VmPaths) -> Result<Option<UpdateLockGuard>> {
    paths.ensure()?;
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(&paths.update_lock)
        .with_context(|| format!("failed to open {}", paths.update_lock.display()))?;
    // SAFETY: `file` is a valid, open file descriptor.
    let locked = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
    if locked == 0 {
        return Ok(Some(UpdateLockGuard { _file: file }));
    }
    let error = io::Error::last_os_error();
    if error.kind() == io::ErrorKind::WouldBlock || error.raw_os_error() == Some(libc::EWOULDBLOCK)
    {
        return Ok(None);
    }
    Err(error).with_context(|| format!("failed to lock {}", paths.update_lock.display()))
}

/// Take a shared update-lock without waiting.
///
/// Returns `None` while an exclusive update operation holds the lock. Multiple
/// shared guards (snapshots, autosave, idle suspend) may coexist; holding one
/// blocks new exclusive updates for its lifetime.
pub(crate) fn acquire_shared(paths: &VmPaths) -> Result<Option<UpdateLockGuard>> {
    paths.ensure()?;
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(&paths.update_lock)
        .with_context(|| format!("failed to open {}", paths.update_lock.display()))?;
    // SAFETY: `file` is a valid, open file descriptor.
    let locked = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_SH | libc::LOCK_NB) };
    if locked == 0 {
        return Ok(Some(UpdateLockGuard { _file: file }));
    }
    let error = io::Error::last_os_error();
    if error.kind() == io::ErrorKind::WouldBlock || error.raw_os_error() == Some(libc::EWOULDBLOCK)
    {
        return Ok(None);
    }
    Err(error).with_context(|| format!("failed to lock {}", paths.update_lock.display()))
}

/// Whether an update operation currently holds `run/update.lock`.
///
/// A missing or unopenable lock file is reported as not in progress so idle
/// workers are not blocked forever by a stale path.
pub(crate) fn in_progress(paths: &VmPaths) -> bool {
    let Ok(file) = OpenOptions::new()
        .read(true)
        .write(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(&paths.update_lock)
    else {
        return false;
    };
    // A shared non-blocking probe conflicts only with an exclusive update,
    // never with another probe or a shared snapshot guard.
    // SAFETY: `file` is a valid, open file descriptor.
    let locked = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_SH | libc::LOCK_NB) };
    if locked == 0 {
        // Releasing the probe lock immediately keeps `in_progress` read-only
        // in effect: it never marks an update as running.
        drop(file);
        return false;
    }
    let error = io::Error::last_os_error();
    error.kind() == io::ErrorKind::WouldBlock || error.raw_os_error() == Some(libc::EWOULDBLOCK)
}

#[cfg(test)]
mod tests {
    use super::*;
    use hegn_config::Config;
    use hegn_config::vm::VmConfig;

    fn vm_paths(dir: &std::path::Path) -> VmPaths {
        let config = Config {
            vms_dir: dir.join("vms"),
            ..Config::default()
        };
        let vm = VmConfig {
            name: "demo".into(),
            ..VmConfig::default()
        };
        VmPaths::from_vm(&config, &vm)
    }

    #[test]
    fn update_lock_is_exclusive_and_released_on_drop() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let paths = vm_paths(dir.path());
        assert!(!in_progress(&paths));

        let guard = acquire(&paths).unwrap();
        assert!(in_progress(&paths));
        assert!(try_acquire(&paths).unwrap().is_none());
        let err = acquire(&paths).unwrap_err().to_string();
        assert!(err.contains("already in progress"), "{err}");
        assert_eq!(
            std::fs::metadata(&paths.update_lock)
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );

        drop(guard);
        assert!(!in_progress(&paths));
        let guard = try_acquire(&paths).unwrap().expect("lock released");
        assert!(in_progress(&paths));
        drop(guard);
        assert!(!in_progress(&paths));
    }

    #[test]
    fn shared_locks_coexist_and_block_updates() {
        let dir = tempfile::tempdir().unwrap();
        let paths = vm_paths(dir.path());
        let first = acquire_shared(&paths).unwrap().expect("shared lock");
        let second = acquire_shared(&paths).unwrap().expect("second shared lock");
        assert!(!in_progress(&paths));
        assert!(try_acquire(&paths).unwrap().is_none());
        let err = acquire(&paths).unwrap_err().to_string();
        assert!(err.contains("already in progress"), "{err}");
        drop(first);
        assert!(try_acquire(&paths).unwrap().is_none());
        drop(second);
        let exclusive = try_acquire(&paths).unwrap().expect("update lock");
        assert!(in_progress(&paths));
        assert!(acquire_shared(&paths).unwrap().is_none());
        drop(exclusive);
        let shared = acquire_shared(&paths).unwrap().expect("shared lock");
        assert!(!in_progress(&paths));
        drop(shared);
    }

    #[test]
    fn in_progress_is_false_without_a_lock_file() {
        let dir = tempfile::tempdir().unwrap();
        let paths = vm_paths(dir.path());
        assert!(!paths.update_lock.exists());
        assert!(!in_progress(&paths));
    }
}
