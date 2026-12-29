//! Reflink backups of a VM root filesystem taken before guest updates.
//!
//! Backups live in `<vm>/backups/rootfs-<timestamp>-<id>.<ext>` as private
//! (`0600`) regular files in a private (`0700`) directory. Creation and restore
//! require a filesystem that supports `FICLONE`; there is deliberately no
//! silent full-copy fallback.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Read};
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::io::AsRawFd;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use chrono::{DateTime, NaiveDateTime, Utc};
use serde::{Deserialize, Serialize};

use hegn_config::Config;
use hegn_config::vm::VmConfig;
use hegn_shared::fs::create_private_dir;

/// Directory name of the per-VM update backups.
pub const BACKUP_DIR: &str = "backups";

const FICLONE: libc::Ioctl = 0x4004_9409 as libc::Ioctl;

/// Metadata for one pre-update rootfs backup.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BackupInfo {
    pub path: PathBuf,
    pub created_at: DateTime<Utc>,
    pub size_bytes: u64,
}

/// Directory holding backups for one VM.
pub fn dir(config: &Config, vm: &VmConfig) -> PathBuf {
    vm.dir(&config.vms_dir).join(BACKUP_DIR)
}

/// List existing backups, newest first.
///
/// Only regular files named `rootfs-<timestamp>-<id>.qcow2|raw` are returned;
/// symlinks and other entries are ignored.
///
/// # Errors
///
/// Returns an error when the backup directory itself is a symlink or not a
/// directory, or cannot be read.
pub fn list(config: &Config, vm: &VmConfig) -> Result<Vec<BackupInfo>> {
    let dir = dir(config, vm);
    match fs::symlink_metadata(&dir) {
        Ok(metadata) if metadata.file_type().is_symlink() => {
            bail!("refusing symlinked backup directory {}", dir.display());
        }
        Ok(metadata) if !metadata.is_dir() => {
            bail!("backup path {} is not a directory", dir.display());
        }
        Ok(_) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => {
            return Err(error).with_context(|| format!("failed to inspect {}", dir.display()));
        }
    }

    let mut backups = Vec::new();
    for entry in fs::read_dir(&dir)
        .with_context(|| format!("failed to read backup directory {}", dir.display()))?
    {
        let entry =
            entry.with_context(|| format!("failed to read backup directory {}", dir.display()))?;
        let path = entry.path();
        let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
            continue;
        };
        if !is_backup_name(name) {
            continue;
        }
        let metadata = match fs::symlink_metadata(&path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => {
                return Err(error).with_context(|| format!("failed to inspect {}", path.display()));
            }
        };
        if !metadata.is_file() {
            continue;
        }
        let created_at = parse_timestamp(name).unwrap_or_else(|| {
            metadata
                .modified()
                .map(DateTime::<Utc>::from)
                .unwrap_or_else(|_| DateTime::<Utc>::UNIX_EPOCH)
        });
        backups.push(BackupInfo {
            path,
            created_at,
            size_bytes: metadata.len(),
        });
    }
    backups.sort_by(|left, right| {
        right
            .created_at
            .cmp(&left.created_at)
            .then_with(|| right.path.cmp(&left.path))
    });
    Ok(backups)
}

fn is_backup_name(name: &str) -> bool {
    name.starts_with("rootfs-")
        && matches!(
            Path::new(name).extension().and_then(|ext| ext.to_str()),
            Some("qcow2" | "raw")
        )
}

fn parse_timestamp(name: &str) -> Option<DateTime<Utc>> {
    let stem = name.rsplit_once('.')?.0;
    let rest = stem.strip_prefix("rootfs-")?;
    let stamp = rest.split('-').next()?;
    NaiveDateTime::parse_from_str(stamp, "%Y%m%dT%H%M%SZ")
        .ok()
        .map(|naive| DateTime::<Utc>::from_naive_utc_and_offset(naive, Utc))
}

fn rootfs_extension(config: &Config, rootfs: &Path) -> String {
    match rootfs.extension().and_then(|ext| ext.to_str()) {
        Some(ext @ ("qcow2" | "raw")) => ext.to_string(),
        _ => config.rootfs_format.as_str().to_string(),
    }
}

/// Create a reflink backup of `rootfs` and return its metadata.
///
/// # Errors
///
/// Returns an error when `rootfs` is not a regular non-symlink file, when the
/// filesystem does not support `FICLONE` reflinks (with a hint to set
/// `[updates] backup = "none"`), or when the backup cannot be synced.
pub fn create(config: &Config, vm: &VmConfig, rootfs: &Path) -> Result<BackupInfo> {
    let source_metadata = fs::symlink_metadata(rootfs)
        .with_context(|| format!("failed to inspect rootfs {}", rootfs.display()))?;
    if !source_metadata.is_file() {
        bail!("rootfs {} is not a regular file", rootfs.display());
    }
    let source = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(rootfs)
        .with_context(|| format!("failed to open rootfs {}", rootfs.display()))?;
    let opened_metadata = source
        .metadata()
        .with_context(|| format!("failed to inspect rootfs {}", rootfs.display()))?;
    if !opened_metadata.is_file() {
        bail!("rootfs {} is not a regular file", rootfs.display());
    }

    let vm_dir = vm.dir(&config.vms_dir);
    create_private_dir(&vm_dir)
        .with_context(|| format!("failed to secure VM directory {}", vm_dir.display()))?;
    let backup_dir = dir(config, vm);
    create_private_dir(&backup_dir)
        .with_context(|| format!("failed to create backup directory {}", backup_dir.display()))?;

    let created_at = Utc::now();
    let timestamp = created_at.format("%Y%m%dT%H%M%SZ").to_string();
    let extension = rootfs_extension(config, rootfs);

    let mut last_collision = None;
    for _ in 0..8 {
        let id = hegn_agent::update::new_request_id();
        let name = format!("rootfs-{timestamp}-{}.{extension}", &id[..8]);
        let target_path = backup_dir.join(name);
        let target = match OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
            .open(&target_path)
        {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                last_collision = Some(error);
                continue;
            }
            Err(error) => {
                return Err(error)
                    .with_context(|| format!("failed to create backup {}", target_path.display()));
            }
        };

        if let Err(error) = clone_reflink(&source, &target) {
            drop(target);
            let _ = fs::remove_file(&target_path);
            bail!(
                "pre-update backup failed: reflink is not available for {}: {error}; \
                 set [updates] backup = \"none\" to apply updates without a backup",
                target_path.display()
            );
        }
        let size_bytes = match target.metadata() {
            Ok(metadata) => metadata.len(),
            Err(error) => {
                drop(target);
                let _ = fs::remove_file(&target_path);
                return Err(error).with_context(|| {
                    format!("failed to inspect backup {}", target_path.display())
                });
            }
        };
        if let Err(error) = target.sync_all() {
            drop(target);
            let _ = fs::remove_file(&target_path);
            return Err(error)
                .with_context(|| format!("failed to sync backup {}", target_path.display()));
        }
        drop(target);
        sync_dir(&backup_dir).ok();
        return Ok(BackupInfo {
            path: target_path,
            created_at,
            size_bytes,
        });
    }
    let detail = last_collision
        .map(|error| error.to_string())
        .unwrap_or_else(|| "too many name collisions".to_string());
    bail!(
        "failed to create a unique backup in {}: {detail}",
        backup_dir.display()
    )
}

/// Keep at most `keep` newest backups and delete the rest.
///
/// `keep == 0` keeps everything (configuration validation already forbids 0).
///
/// # Errors
///
/// Returns an error when the backup directory cannot be listed or an old
/// backup cannot be removed.
pub fn prune(config: &Config, vm: &VmConfig, keep: u32) -> Result<()> {
    if keep == 0 {
        return Ok(());
    }
    let keep = usize::try_from(keep).unwrap_or(usize::MAX);
    for backup in list(config, vm)?.into_iter().skip(keep) {
        fs::remove_file(&backup.path)
            .with_context(|| format!("failed to remove old backup {}", backup.path.display()))?;
    }
    Ok(())
}

/// Atomically replace `rootfs` with a reflink clone of `backup`.
///
/// The backup must be a regular non-symlink file directly inside this VM's
/// backup directory. The clone is staged as `.rootfs.restore-<pid>` next to the
/// rootfs and renamed into place only after it has been synced.
///
/// # Errors
///
/// Returns an error when the backup is not inside the VM backup directory, is
/// not a regular file, the rootfs parent is missing, reflinks are unavailable,
/// or the atomic rename fails.
pub fn restore(config: &Config, vm: &VmConfig, backup: &Path, rootfs: &Path) -> Result<()> {
    let vm_dir = vm.dir(&config.vms_dir);
    require_real_dir(&vm_dir, "VM directory")?;
    let backup_dir = dir(config, vm);
    require_real_dir(&backup_dir, "backup directory")?;

    let backup_metadata = fs::symlink_metadata(backup)
        .with_context(|| format!("failed to inspect backup {}", backup.display()))?;
    if backup_metadata.file_type().is_symlink() || !backup_metadata.is_file() {
        bail!("backup {} is not a regular file", backup.display());
    }
    let backup_canonical = backup
        .canonicalize()
        .with_context(|| format!("failed to resolve backup {}", backup.display()))?;
    let dir_canonical = backup_dir
        .canonicalize()
        .with_context(|| format!("backup directory {} is missing", backup_dir.display()))?;
    if backup_canonical.parent() != Some(dir_canonical.as_path()) {
        bail!(
            "refusing backup {} outside the VM backup directory {}",
            backup.display(),
            backup_dir.display()
        );
    }

    let parent = rootfs.parent().ok_or_else(|| {
        anyhow::anyhow!("rootfs path {} has no parent directory", rootfs.display())
    })?;
    let parent_metadata = fs::symlink_metadata(parent)
        .with_context(|| format!("rootfs directory {} does not exist", parent.display()))?;
    if !parent_metadata.is_dir() || parent_metadata.file_type().is_symlink() {
        bail!(
            "rootfs directory {} is not a real directory",
            parent.display()
        );
    }

    let source = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(&backup_canonical)
        .with_context(|| format!("failed to open backup {}", backup.display()))?;
    if !source
        .metadata()
        .with_context(|| format!("failed to inspect backup {}", backup.display()))?
        .is_file()
    {
        bail!("backup {} is not a regular file", backup.display());
    }

    let mut last_collision = None;
    for _ in 0..8 {
        let suffix = random_hex8().context("failed to generate a random restore suffix")?;
        let temporary = parent.join(format!(".rootfs.restore-{suffix}"));
        let target = match OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
            .open(&temporary)
        {
            Ok(target) => target,
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                last_collision = Some(error);
                continue;
            }
            Err(error) => {
                return Err(error).with_context(|| {
                    format!(
                        "failed to create restore staging file {}",
                        temporary.display()
                    )
                });
            }
        };
        if let Err(error) = clone_reflink(&source, &target) {
            drop(target);
            let _ = fs::remove_file(&temporary);
            bail!(
                "failed to restore backup {}: reflink clone failed: {error}",
                backup.display()
            );
        }
        if let Err(error) = target.sync_all() {
            drop(target);
            let _ = fs::remove_file(&temporary);
            return Err(error).with_context(|| {
                format!(
                    "failed to sync restore staging file {}",
                    temporary.display()
                )
            });
        }
        drop(target);
        if let Err(error) = fs::rename(&temporary, rootfs) {
            let _ = fs::remove_file(&temporary);
            return Err(error).with_context(|| {
                format!(
                    "failed to replace rootfs {} with backup {}",
                    rootfs.display(),
                    backup.display()
                )
            });
        }
        sync_dir(parent).ok();
        return Ok(());
    }
    let detail = last_collision
        .map(|error| error.to_string())
        .unwrap_or_else(|| "too many name collisions".to_string());
    bail!(
        "failed to create a unique restore staging file in {}: {detail}",
        parent.display()
    )
}

fn require_real_dir(path: &Path, label: &str) -> Result<()> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_symlink() => {
            bail!("refusing symlinked {label} {}", path.display());
        }
        Ok(metadata) if !metadata.is_dir() => {
            bail!("{label} {} is not a directory", path.display());
        }
        Ok(_) => Ok(()),
        Err(error) => {
            Err(error).with_context(|| format!("failed to inspect {label} {}", path.display()))
        }
    }
}

fn random_hex8() -> io::Result<String> {
    let mut bytes = [0u8; 4];
    let mut file = File::open("/dev/urandom")?;
    file.read_exact(&mut bytes)?;
    Ok(hex::encode(bytes))
}

/// Remove every file in the VM backup directory and the directory itself.
///
/// # Errors
///
/// Returns an error when the backup path is a symlink or non-directory, or
/// when an entry cannot be removed.
pub fn remove_all(config: &Config, vm: &VmConfig) -> Result<()> {
    let backup_dir = dir(config, vm);
    match fs::symlink_metadata(&backup_dir) {
        Ok(metadata) if metadata.file_type().is_symlink() => {
            bail!(
                "refusing symlinked backup directory {}",
                backup_dir.display()
            );
        }
        Ok(metadata) if !metadata.is_dir() => {
            bail!("backup path {} is not a directory", backup_dir.display());
        }
        Ok(_) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => {
            return Err(error)
                .with_context(|| format!("failed to inspect {}", backup_dir.display()));
        }
    }
    for entry in fs::read_dir(&backup_dir)
        .with_context(|| format!("failed to read backup directory {}", backup_dir.display()))?
    {
        let entry = entry
            .with_context(|| format!("failed to read backup directory {}", backup_dir.display()))?;
        let path = entry.path();
        let metadata = fs::symlink_metadata(&path)
            .with_context(|| format!("failed to inspect {}", path.display()))?;
        if metadata.is_dir() && !metadata.file_type().is_symlink() {
            fs::remove_dir_all(&path)
                .with_context(|| format!("failed to remove {}", path.display()))?;
        } else {
            fs::remove_file(&path)
                .with_context(|| format!("failed to remove {}", path.display()))?;
        }
    }
    match fs::remove_dir(&backup_dir) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error)
            .with_context(|| format!("failed to remove backup directory {}", backup_dir.display())),
    }
}

fn clone_reflink(source: &File, target: &File) -> io::Result<()> {
    // SAFETY: both descriptors are open regular files; FICLONE expects the
    // source descriptor as the ioctl argument and does not touch memory.
    let result = unsafe { libc::ioctl(target.as_raw_fd(), FICLONE, source.as_raw_fd()) };
    if result == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

fn sync_dir(path: &Path) -> io::Result<()> {
    let directory = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(path)?;
    directory.sync_all()
}

#[cfg(test)]
#[allow(clippy::field_reassign_with_default)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn config(dir: &Path) -> Config {
        let mut config = Config::default();
        config.vms_dir = dir.join("vms");
        config
    }

    fn vm(name: &str) -> VmConfig {
        VmConfig {
            name: name.into(),
            ..VmConfig::default()
        }
    }

    fn write_fake_backup(config: &Config, vm: &VmConfig, name: &str, bytes: &[u8]) -> PathBuf {
        let dir = dir(config, vm);
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join(name);
        fs::write(&path, bytes).unwrap();
        path
    }

    #[test]
    fn list_orders_backups_newest_first_and_ignores_non_backups() {
        let tmp = tempfile::tempdir().unwrap();
        let config = config(tmp.path());
        let vm = vm("demo");
        let oldest = write_fake_backup(
            &config,
            &vm,
            "rootfs-20250101T000000Z-aaaaaaaa.qcow2",
            b"old",
        );
        let middle = write_fake_backup(
            &config,
            &vm,
            "rootfs-20250202T120000Z-bbbbbbbb.raw",
            b"middle",
        );
        let newest = write_fake_backup(
            &config,
            &vm,
            "rootfs-20250303T000000Z-cccccccc.qcow2",
            b"newest!",
        );
        write_fake_backup(&config, &vm, "notes.txt", b"ignored");
        write_fake_backup(&config, &vm, "other-x.qcow2", b"ignored");
        let trap = tmp.path().join("victim");
        fs::write(&trap, b"host").unwrap();
        std::os::unix::fs::symlink(
            &trap,
            dir(&config, &vm).join("rootfs-20250404T000000Z-dddddddd.qcow2"),
        )
        .unwrap();

        let backups = list(&config, &vm).unwrap();
        let paths: Vec<_> = backups.iter().map(|backup| backup.path.clone()).collect();
        assert!(
            paths.contains(&oldest) && paths.contains(&middle) && paths.contains(&newest),
            "{paths:?}"
        );
        assert_eq!(backups.len(), 3, "symlinks and unrelated names are ignored");
        assert_eq!(backups[0].path, newest);
        assert_eq!(backups[1].path, middle);
        assert_eq!(backups[2].path, oldest);
        assert_eq!(backups[0].size_bytes, 7);
        assert_eq!(
            backups[0].created_at,
            DateTime::<Utc>::from_naive_utc_and_offset(
                NaiveDateTime::parse_from_str("20250303T000000Z", "%Y%m%dT%H%M%SZ").unwrap(),
                Utc
            )
        );
    }

    #[test]
    fn list_falls_back_to_mtime_for_unparseable_names_and_handles_missing_dir() {
        let tmp = tempfile::tempdir().unwrap();
        let config = config(tmp.path());
        let vm = vm("demo");
        assert!(list(&config, &vm).unwrap().is_empty());

        write_fake_backup(&config, &vm, "rootfs-release-abcdef12.qcow2", b"data");
        let backups = list(&config, &vm).unwrap();
        assert_eq!(backups.len(), 1);
        assert!(backups[0].created_at > DateTime::<Utc>::UNIX_EPOCH);
    }

    #[test]
    fn prune_keeps_newest_and_zero_keeps_everything() {
        let tmp = tempfile::tempdir().unwrap();
        let config = config(tmp.path());
        let vm = vm("demo");
        let oldest =
            write_fake_backup(&config, &vm, "rootfs-20250101T000000Z-aaaaaaaa.qcow2", b"1");
        let middle =
            write_fake_backup(&config, &vm, "rootfs-20250202T000000Z-bbbbbbbb.qcow2", b"2");
        let newest =
            write_fake_backup(&config, &vm, "rootfs-20250303T000000Z-cccccccc.qcow2", b"3");

        prune(&config, &vm, 0).unwrap();
        assert_eq!(list(&config, &vm).unwrap().len(), 3);
        prune(&config, &vm, 2).unwrap();
        let remaining: Vec<_> = list(&config, &vm)
            .unwrap()
            .into_iter()
            .map(|backup| backup.path)
            .collect();
        assert!(remaining.contains(&newest) && remaining.contains(&middle));
        assert!(!oldest.exists());
    }

    #[test]
    fn remove_all_deletes_files_and_directory() {
        let tmp = tempfile::tempdir().unwrap();
        let config = config(tmp.path());
        let vm = vm("demo");
        write_fake_backup(&config, &vm, "rootfs-20250101T000000Z-aaaaaaaa.qcow2", b"1");
        remove_all(&config, &vm).unwrap();
        assert!(!dir(&config, &vm).exists());
        assert!(list(&config, &vm).unwrap().is_empty());
        remove_all(&config, &vm).unwrap();
    }

    #[test]
    fn create_and_restore_round_trip_when_reflinks_are_supported() {
        let tmp = tempfile::tempdir().unwrap();
        let config = config(tmp.path());
        let vm = vm("demo");
        let rootfs = vm.rootfs_path(&config);
        fs::create_dir_all(rootfs.parent().unwrap()).unwrap();
        fs::write(&rootfs, b"original-rootfs").unwrap();

        let backup = match create(&config, &vm, &rootfs) {
            Ok(backup) => backup,
            Err(error) => {
                let text = format!("{error:#}");
                assert!(text.contains("reflink"), "{text}");
                assert!(text.contains("[updates] backup = \"none\""), "{text}");
                assert_eq!(
                    fs::read_dir(dir(&config, &vm)).unwrap().count(),
                    0,
                    "a failed backup must not leave a partial file"
                );
                return;
            }
        };

        let name = backup.path.file_name().unwrap().to_string_lossy();
        assert!(name.starts_with("rootfs-"), "{name}");
        assert!(name.ends_with(".qcow2"), "{name}");
        assert_eq!(backup.size_bytes, b"original-rootfs".len() as u64);
        assert_eq!(
            fs::metadata(&backup.path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert_eq!(
            fs::metadata(dir(&config, &vm))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o700
        );
        assert_eq!(list(&config, &vm).unwrap(), vec![backup.clone()]);

        fs::write(&rootfs, b"changed-rootfs").unwrap();
        restore(&config, &vm, &backup.path, &rootfs).unwrap();
        assert_eq!(fs::read(&rootfs).unwrap(), b"original-rootfs");
        let leftovers: Vec<_> = fs::read_dir(rootfs.parent().unwrap())
            .unwrap()
            .flatten()
            .map(|entry| entry.file_name())
            .filter(|name| name.to_string_lossy().starts_with(".rootfs.restore-"))
            .collect();
        assert!(leftovers.is_empty(), "{leftovers:?}");
    }

    #[test]
    fn restore_refuses_backups_outside_the_vm_backup_directory() {
        let tmp = tempfile::tempdir().unwrap();
        let config = config(tmp.path());
        let vm = vm("demo");
        let rootfs = vm.rootfs_path(&config);
        fs::create_dir_all(rootfs.parent().unwrap()).unwrap();
        fs::write(&rootfs, b"rootfs").unwrap();
        let outside = tmp.path().join("outside.qcow2");
        fs::write(&outside, b"evil").unwrap();

        let err = restore(&config, &vm, &outside, &rootfs).unwrap_err();
        let text = format!("{err:#}");
        assert!(
            text.contains("outside") || text.contains("backup directory"),
            "{text}"
        );
        assert_eq!(fs::read(&rootfs).unwrap(), b"rootfs");
    }

    #[test]
    fn restore_refuses_a_symlinked_backup_directory() {
        let tmp = tempfile::tempdir().unwrap();
        let config = config(tmp.path());
        let vm = vm("demo");
        let rootfs = vm.rootfs_path(&config);
        fs::create_dir_all(rootfs.parent().unwrap()).unwrap();
        fs::write(&rootfs, b"rootfs").unwrap();

        let outside = tmp.path().join("outside-backups");
        fs::create_dir_all(&outside).unwrap();
        fs::write(
            outside.join("rootfs-20250101T000000Z-aaaaaaaa.qcow2"),
            b"evil",
        )
        .unwrap();
        let vm_dir = vm.dir(&config.vms_dir);
        fs::create_dir_all(&vm_dir).unwrap();
        std::os::unix::fs::symlink(&outside, dir(&config, &vm)).unwrap();

        let err = restore(
            &config,
            &vm,
            &outside.join("rootfs-20250101T000000Z-aaaaaaaa.qcow2"),
            &rootfs,
        )
        .unwrap_err();
        let text = format!("{err:#}");
        assert!(text.contains("symlinked backup directory"), "{text}");
        assert_eq!(fs::read(&rootfs).unwrap(), b"rootfs");
    }

    #[test]
    fn repeated_restores_leave_no_staging_files_and_ignore_stale_pid_names() {
        let tmp = tempfile::tempdir().unwrap();
        let config = config(tmp.path());
        let vm = vm("demo");
        let rootfs = vm.rootfs_path(&config);
        fs::create_dir_all(rootfs.parent().unwrap()).unwrap();
        fs::write(&rootfs, b"original").unwrap();
        let backup = match create(&config, &vm, &rootfs) {
            Ok(backup) => backup,
            Err(error) => {
                assert!(format!("{error:#}").contains("reflink"));
                return;
            }
        };
        // A leftover PID-named file from an older hegn must not block or be
        // overwritten by the randomized staging name.
        let stale = rootfs
            .parent()
            .unwrap()
            .join(format!(".rootfs.restore-{}", std::process::id()));
        fs::write(&stale, b"stale").unwrap();

        fs::write(&rootfs, b"changed-1").unwrap();
        restore(&config, &vm, &backup.path, &rootfs).unwrap();
        assert_eq!(fs::read(&rootfs).unwrap(), b"original");
        fs::write(&rootfs, b"changed-2").unwrap();
        restore(&config, &vm, &backup.path, &rootfs).unwrap();
        assert_eq!(fs::read(&rootfs).unwrap(), b"original");
        assert_eq!(fs::read(&stale).unwrap(), b"stale");

        let leftovers: Vec<_> = fs::read_dir(rootfs.parent().unwrap())
            .unwrap()
            .flatten()
            .map(|entry| entry.file_name())
            .filter(|name| {
                let name = name.to_string_lossy();
                name.starts_with(".rootfs.restore-")
                    && *name != *stale.file_name().unwrap().to_string_lossy()
            })
            .collect();
        assert!(leftovers.is_empty(), "{leftovers:?}");
    }

    #[test]
    fn create_refuses_symlinked_rootfs() {
        let tmp = tempfile::tempdir().unwrap();
        let config = config(tmp.path());
        let vm = vm("demo");
        let rootfs = vm.rootfs_path(&config);
        fs::create_dir_all(rootfs.parent().unwrap()).unwrap();
        let target = tmp.path().join("target");
        fs::write(&target, b"data").unwrap();
        std::os::unix::fs::symlink(&target, &rootfs).unwrap();

        let err = create(&config, &vm, &rootfs).unwrap_err().to_string();
        assert!(err.contains("not a regular file"), "{err}");
    }
}
