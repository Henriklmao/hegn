//! Process inspection helpers.
//!
//! PID files and session records outlive crashes and reboots. Callers therefore
//! only signal a process after its identity has been verified against the
//! expected executable.

#[cfg(unix)]
use std::ffi::OsStr;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

/// Linux appends this marker to `/proc/self/exe` when the running binary was
/// unlinked or atomically replaced on disk.
const DELETED_SUFFIX: &[u8] = b" (deleted)";

/// Resolve the running executable to a path that can still be spawned.
///
/// `std::env::current_exe()` reads `/proc/self/exe`. After hegn was rebuilt or
/// updated while a long-lived process (for example the TUI) kept running, the
/// kernel reports `<original path> (deleted)`, which no longer exists. Spawning
/// the console relay or a detached worker from that path then fails with
/// `ENOENT` even though the VM lifecycle is otherwise healthy.
///
/// Prefer the newly installed binary at the original path when it exists, so
/// an upgraded TUI automatically starts helpers from the current installation.
/// If no replacement exists, fall back to `/proc/self/exe`, which executes the
/// still-open inode.
pub fn current_exe() -> io::Result<PathBuf> {
    let exe = std::env::current_exe()?;
    #[cfg(target_os = "linux")]
    let proc_self = Some(Path::new("/proc/self/exe"));
    #[cfg(not(target_os = "linux"))]
    let proc_self = None;
    Ok(resolve_spawnable(exe, |path| path.is_file(), proc_self))
}

fn resolve_spawnable(
    exe: PathBuf,
    is_file: impl Fn(&Path) -> bool,
    proc_self: Option<&Path>,
) -> PathBuf {
    if is_file(&exe) {
        return exe;
    }
    if let Some(path) = without_deleted_suffix(&exe)
        && is_file(&path)
    {
        return path;
    }
    if let Some(fallback) = proc_self
        && is_file(fallback)
    {
        return fallback.to_path_buf();
    }
    exe
}

fn without_deleted_suffix(path: &Path) -> Option<PathBuf> {
    #[cfg(unix)]
    let bytes = {
        use std::os::unix::ffi::OsStrExt;
        path.as_os_str().as_bytes()
    };
    #[cfg(not(unix))]
    let bytes = path.as_os_str().to_string_lossy();
    #[cfg(not(unix))]
    let bytes = bytes.as_bytes();
    let stripped = bytes.strip_suffix(DELETED_SUFFIX)?;
    if stripped.is_empty() {
        return None;
    }
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        Some(PathBuf::from(OsStr::from_bytes(stripped)))
    }
    #[cfg(not(unix))]
    Some(PathBuf::from(
        String::from_utf8_lossy(stripped).into_owned(),
    ))
}

/// Whether a positive PID is alive.
///
/// `kill(0, ...)` and `kill(-pgrp, ...)` target hegn's own process group or an
/// arbitrary group, so only real positive PIDs are considered.
pub fn process_alive(pid: u32) -> bool {
    if pid == 0 || pid > i32::MAX as u32 {
        return false;
    }
    // Safety: kill(2) with signal 0 only probes for existence. `EPERM` means
    // the process exists but belongs to another user (e.g. root), so it is
    // still alive.
    if unsafe { libc::kill(pid as libc::pid_t, 0) } == 0 {
        return true;
    }
    std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
}

/// Whether `pid` is alive *and* still runs the expected executable.
///
/// An absolute `binary` is compared against `/proc/<pid>/exe`, which survives
/// argv[0] spoofing and catches a recycled PID running a different program with
/// the same file name. When the kernel does not expose `/proc/<pid>/exe` (for
/// example due to permissions), or the expected path no longer exists, the
/// function falls back to comparing the argv[0] basename.
pub fn executable_matches(pid: u32, binary: &Path) -> bool {
    if !process_alive(pid) {
        return false;
    }
    let Some(expected_name) = binary.file_name() else {
        return false;
    };

    if binary.is_absolute()
        && let Ok(exe) = fs::read_link(format!("/proc/{pid}/exe"))
        && let (Ok(actual), Ok(expected)) = (exe.canonicalize(), binary.canonicalize())
    {
        return actual == expected;
    }

    let Ok(cmdline) = fs::read(format!("/proc/{pid}/cmdline")) else {
        return false;
    };
    let argv0 = cmdline.split(|byte| *byte == 0).next().unwrap_or(&[]);
    let argv0 = String::from_utf8_lossy(argv0);
    Path::new(argv0.as_ref())
        .file_name()
        .is_some_and(|actual| actual == expected_name)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::process::Command;

    #[test]
    fn process_alive_detects_self_and_rejects_invalid_pids() {
        assert!(process_alive(std::process::id()));
        assert!(!process_alive(0));
        assert!(!process_alive(4_000_000_000));
        assert!(!process_alive(u32::MAX));
        assert!(!process_alive(i32::MAX as u32 + 1));
    }

    #[test]
    fn current_exe_resolves_to_a_spawnable_file() {
        let exe = current_exe().unwrap();
        assert!(exe.is_file(), "{} must be executable", exe.display());
        assert_eq!(
            exe.canonicalize().unwrap(),
            std::env::current_exe().unwrap().canonicalize().unwrap()
        );
    }

    #[test]
    fn deleted_exe_uses_the_replacement_at_the_original_path() {
        let deleted = PathBuf::from("/opt/hegn/hegn (deleted)");
        let replacement = PathBuf::from("/opt/hegn/hegn");
        let resolved = resolve_spawnable(deleted, |path| path == replacement, None);
        assert_eq!(resolved, replacement);
    }

    #[test]
    fn deleted_exe_without_replacement_falls_back_to_proc_self_exe() {
        let deleted = PathBuf::from("/opt/hegn/hegn (deleted)");
        let proc_self = Path::new("/proc/self/exe");
        let resolved =
            resolve_spawnable(deleted.clone(), |path| path == proc_self, Some(proc_self));
        assert_eq!(resolved, proc_self);
        assert_eq!(
            resolve_spawnable(deleted.clone(), |_| false, Some(proc_self)),
            deleted,
            "keep the original path for the error when no fallback exists"
        );
    }

    #[test]
    fn only_the_kernel_deleted_marker_is_stripped() {
        assert_eq!(
            without_deleted_suffix(Path::new("/opt/hegn/hegn (deleted)")),
            Some(PathBuf::from("/opt/hegn/hegn"))
        );
        assert_eq!(
            without_deleted_suffix(Path::new("/opt/hegn/hegn (deleted) extra")),
            None
        );
        assert_eq!(without_deleted_suffix(Path::new("/opt/hegn/hegn")), None);
        assert_eq!(without_deleted_suffix(Path::new(" (deleted)")), None);
    }

    #[test]
    fn executable_matches_accepts_the_test_binary() {
        let exe = std::env::current_exe().unwrap();
        assert!(executable_matches(std::process::id(), &exe));
        assert!(!executable_matches(
            std::process::id(),
            Path::new("/definitely/not/this-binary")
        ));
        assert!(!executable_matches(0, &exe));
    }

    #[test]
    fn executable_matches_rejects_paths_without_a_file_name() {
        let exe = std::env::current_exe().unwrap();
        assert!(!executable_matches(std::process::id(), Path::new("/")));
        assert!(!executable_matches(std::process::id(), Path::new("")));
        assert!(executable_matches(std::process::id(), &exe));
    }

    #[test]
    fn executable_matches_rejects_a_recycled_pid_with_the_same_basename() {
        // Use the test binary's file name for a different executable. Basename
        // comparison alone would accept it; /proc/<pid>/exe must not.
        let expected = std::env::current_exe().unwrap();
        let name = expected.file_name().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let impostor: PathBuf = dir.path().join(name);
        let source = Path::new("/bin/sleep");
        if !source.is_file() {
            return;
        }
        fs::copy(source, &impostor).unwrap();
        let mut child = {
            let mut attempt = 0;
            loop {
                match Command::new(&impostor).arg("5").spawn() {
                    Ok(child) => break child,
                    Err(err) if err.raw_os_error() == Some(libc::ETXTBSY) && attempt < 10 => {
                        attempt += 1;
                        std::thread::sleep(std::time::Duration::from_millis(5 * attempt));
                    }
                    Err(err) => panic!("failed to spawn impostor: {err}"),
                }
            }
        };
        assert!(!executable_matches(child.id(), &expected));
        let _ = child.kill();
        let _ = child.wait();
    }
}
