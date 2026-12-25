//! Private file and directory helpers.
//!
//! The helpers here implement hegn's on-disk invariants in one place: regular
//! metadata files are `0600`, private directories are `0700`, and neither
//! follows a planted symlink.

use std::fs::{self, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::Path;

/// `true` only for a real file, never a symlink or directory.
pub fn is_regular_file(path: &Path) -> bool {
    fs::symlink_metadata(path)
        .map(|meta| meta.file_type().is_file())
        .unwrap_or(false)
}

/// Write `contents` to `path` as a private (`0600`) regular file.
///
/// The file is opened with `O_NOFOLLOW`, so a symlink at `path` is refused
/// instead of redirecting the write. Permissions are tightened to `0600` on
/// the open descriptor *before* writing so an existing looser file never
/// exposes private contents during the write.
pub fn write_private(path: &Path, contents: impl AsRef<[u8]>) -> io::Result<()> {
    let mut file = OpenOptions::new()
        .create(true)
        .truncate(true)
        .write(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(path)?;
    file.set_permissions(fs::Permissions::from_mode(0o600))?;
    file.write_all(contents.as_ref())?;
    file.sync_all()?;
    Ok(())
}

/// Write `contents` to `path` atomically as a private (`0600`) regular file.
///
/// The contents go to a unique temporary file in the same directory, are
/// synced, and only then renamed over `path`. A crash therefore leaves either
/// the old file or the complete new one, never a torn marker. The parent
/// directory is fsynced so the rename itself survives a power loss.
///
/// `rename` replaces a symlink at `path` instead of following it, so a planted
/// link cannot redirect the write to its target. The temporary file is created
/// with `O_NOFOLLOW|O_CLOEXEC` and `create_new(true)`.
pub fn write_private_atomic(path: &Path, contents: impl AsRef<[u8]>) -> io::Result<()> {
    let contents = contents.as_ref();
    let parent = path.parent().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("{} has no parent directory", path.display()),
        )
    })?;
    let file_name = path.file_name().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("{} has no file name", path.display()),
        )
    })?;
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or_default();
    let mut temporary_name = std::ffi::OsString::from(".");
    temporary_name.push(file_name);
    temporary_name.push(format!(".tmp-{}-{stamp}", std::process::id()));
    let temporary = parent.join(temporary_name);

    let result = (|| -> io::Result<()> {
        let mut file = OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
            .open(&temporary)?;
        file.write_all(contents)?;
        file.sync_all()?;
        fs::rename(&temporary, path)
    })();
    if let Err(error) = result {
        let _ = fs::remove_file(&temporary);
        return Err(error);
    }

    let directory = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(parent)?;
    directory.sync_all()?;
    Ok(())
}

/// Read up to `max_bytes` from a regular file at `path` without following
/// symlinks or blocking on FIFOs/device nodes.
pub fn read_regular_bounded(path: &Path, max_bytes: u64) -> io::Result<Vec<u8>> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
        .open(path)?;
    let metadata = file.metadata()?;
    if !metadata.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("{} is not a regular file", path.display()),
        ));
    }
    if metadata.len() > max_bytes {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!(
                "{} exceeds maximum size ({max_bytes} bytes)",
                path.display()
            ),
        ));
    }
    let mut out = Vec::with_capacity((metadata.len() as usize).min(64 * 1024));
    let limit = max_bytes.saturating_add(1);
    file.take(limit).read_to_end(&mut out)?;
    if out.len() as u64 > max_bytes {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!(
                "{} exceeds maximum size ({max_bytes} bytes)",
                path.display()
            ),
        ));
    }
    Ok(out)
}

/// Read a UTF-8 regular file up to `max_bytes` without following symlinks.
pub fn read_to_string_bounded(path: &Path, max_bytes: u64) -> io::Result<String> {
    let bytes = read_regular_bounded(path, max_bytes)?;
    String::from_utf8(bytes).map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))
}

/// Write `contents` to `path`, replacing a file the current user may not
/// reopen.
///
/// A root-run hegn (or a tightened mode) can leave a `0600`/`0400` file that
/// its owner can no longer truncate. The directory owner may still unlink and
/// recreate it, so on `EACCES`/`EPERM` this removes a regular file and retries
/// once. Symlinks and non-regular files are never removed: the original error
/// is returned so callers keep their `O_NOFOLLOW` guarantee.
pub fn write_private_replacing(path: &Path, contents: impl AsRef<[u8]>) -> io::Result<()> {
    let contents = contents.as_ref();
    match write_private(path, contents) {
        Ok(()) => Ok(()),
        Err(error) if is_permission_denied(&error) => match fs::symlink_metadata(path) {
            Ok(metadata) if metadata.is_file() && !metadata.file_type().is_symlink() => {
                fs::remove_file(path)?;
                write_private(path, contents)
            }
            Ok(_) => Err(error),
            Err(inspect) if inspect.kind() == io::ErrorKind::NotFound => {
                write_private(path, contents)
            }
            Err(inspect) => Err(inspect),
        },
        Err(error) => Err(error),
    }
}

/// Whether `error` means the current user lacks permission.
pub fn is_permission_denied(error: &io::Error) -> bool {
    matches!(error.raw_os_error(), Some(libc::EACCES) | Some(libc::EPERM))
        || error.kind() == io::ErrorKind::PermissionDenied
}

/// Create `path` recursively with mode `0700`, refusing a symlinked directory.
///
/// Existing directories are tightened to `0700` as well, because all callers
/// store sockets, logs or metadata below them.
pub fn create_private_dir(path: &Path) -> io::Result<()> {
    create_private_dir_with(path, true)
}

/// Create `path` recursively, but never change the mode of a directory that
/// already exists.
///
/// Use this for caller-supplied parent directories (for example the destination
/// of an image download): hegn may create a missing parent with `0700`, but it
/// must not tighten a directory owned or shared by another service.
pub fn create_private_dir_if_missing(path: &Path) -> io::Result<()> {
    create_private_dir_with(path, false)
}

fn create_private_dir_with(path: &Path, tighten_existing: bool) -> io::Result<()> {
    let existing = fs::symlink_metadata(path).ok();
    if let Some(metadata) = &existing {
        if metadata.file_type().is_symlink() {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!("refusing symlinked directory {}", path.display()),
            ));
        }
        if metadata.is_dir() && !tighten_existing {
            return Ok(());
        }
    }
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true).mode(0o700);
    builder.create(path)?;
    if existing.is_none() || tighten_existing {
        let dir = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC)
            .open(path)?;
        dir.set_permissions(fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

/// Sum the apparent size of regular files directly inside `dir`.
///
/// Symlinks and special files are ignored. A missing or unreadable directory
/// yields zero so callers can use this for best-effort accounting.
pub fn dir_size(dir: &Path) -> u64 {
    let Ok(entries) = fs::read_dir(dir) else {
        return 0;
    };
    entries
        .filter_map(Result::ok)
        .filter_map(|entry| fs::symlink_metadata(entry.path()).ok())
        .filter(|meta| meta.file_type().is_file())
        .map(|meta| meta.len())
        .sum()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn write_private_atomic_creates_a_0600_file_and_replaces_content() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("marker.json");

        write_private_atomic(&path, b"old").unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"old");
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );

        write_private_atomic(&path, b"new").unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"new");
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );

        let entries: Vec<_> = fs::read_dir(dir.path())
            .unwrap()
            .flatten()
            .map(|entry| entry.file_name())
            .collect();
        assert_eq!(entries, vec![std::ffi::OsString::from("marker.json")]);
    }

    #[test]
    fn write_private_atomic_replaces_a_symlink_without_writing_through() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("target");
        fs::write(&target, b"keep").unwrap();
        let link = dir.path().join("marker.json");
        std::os::unix::fs::symlink(&target, &link).unwrap();

        write_private_atomic(&link, b"replacement").unwrap();

        assert_eq!(fs::read(&target).unwrap(), b"keep");
        assert_eq!(fs::read(&link).unwrap(), b"replacement");
        assert!(
            !fs::symlink_metadata(&link)
                .unwrap()
                .file_type()
                .is_symlink(),
            "the rename must replace the symlink itself"
        );
    }

    #[test]
    fn write_private_atomic_removes_the_temp_file_when_rename_fails() {
        let dir = tempfile::tempdir().unwrap();
        // Renaming a regular file over a directory fails after the temporary
        // file exists, so this exercises the cleanup path.
        let path = dir.path().join("marker.json");
        fs::create_dir(&path).unwrap();

        assert!(write_private_atomic(&path, b"value").is_err());

        let leftovers: Vec<_> = fs::read_dir(dir.path())
            .unwrap()
            .flatten()
            .map(|entry| entry.file_name())
            .filter(|name| name.to_string_lossy().contains(".tmp-"))
            .collect();
        assert!(
            leftovers.is_empty(),
            "temporary file left behind: {leftovers:?}"
        );
    }

    #[test]
    fn write_private_creates_a_0600_file_and_refuses_symlinks() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("metadata.json");
        write_private(&path, b"{}").unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"{}");
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );

        let target = dir.path().join("target");
        fs::write(&target, b"keep").unwrap();
        let link = dir.path().join("link");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        assert!(write_private(&link, b"replace").is_err());
        assert_eq!(fs::read(&target).unwrap(), b"keep");
    }

    #[test]
    fn write_private_replacing_replaces_a_file_the_user_cannot_reopen() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("metadata.json");
        fs::write(&path, b"old").unwrap();
        // A root-run hegn left it 0400 for the owning user.
        fs::set_permissions(&path, fs::Permissions::from_mode(0o400)).unwrap();

        write_private_replacing(&path, b"new").unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"new");
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }

    #[test]
    fn write_private_replacing_never_removes_a_symlink() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("target");
        fs::write(&target, b"keep").unwrap();
        let link = dir.path().join("link");
        std::os::unix::fs::symlink(&target, &link).unwrap();

        assert!(write_private_replacing(&link, b"replace").is_err());
        assert_eq!(fs::read(&target).unwrap(), b"keep");
        assert!(
            fs::symlink_metadata(&link)
                .unwrap()
                .file_type()
                .is_symlink()
        );
    }

    #[test]
    fn create_private_dir_tightens_and_refuses_symlinks() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state/logs");
        create_private_dir(&path).unwrap();
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o700
        );

        let link = dir.path().join("link");
        std::os::unix::fs::symlink(&path, &link).unwrap();
        assert!(create_private_dir(&link).is_err());
    }

    #[test]
    fn create_private_dir_if_missing_does_not_tighten_an_existing_directory() {
        let dir = tempfile::tempdir().unwrap();
        let existing = dir.path().join("shared");
        fs::create_dir(&existing).unwrap();
        fs::set_permissions(&existing, fs::Permissions::from_mode(0o755)).unwrap();

        create_private_dir_if_missing(&existing).unwrap();
        assert_eq!(
            fs::metadata(&existing).unwrap().permissions().mode() & 0o777,
            0o755
        );

        let created = dir.path().join("created/sub");
        create_private_dir_if_missing(&created).unwrap();
        assert_eq!(
            fs::metadata(&created).unwrap().permissions().mode() & 0o777,
            0o700
        );
    }

    #[test]
    fn dir_size_counts_only_regular_files_directly_inside() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("a"), vec![0u8; 10]).unwrap();
        fs::write(dir.path().join("b"), vec![0u8; 5]).unwrap();
        fs::create_dir(dir.path().join("nested")).unwrap();
        fs::write(dir.path().join("nested/c"), vec![0u8; 100]).unwrap();
        assert_eq!(dir_size(dir.path()), 15);
        assert_eq!(dir_size(&dir.path().join("missing")), 0);
    }
}
