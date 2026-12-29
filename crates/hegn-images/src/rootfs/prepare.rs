//! Per-VM root filesystem preparation.
//!
//! The first start copies (or reflinks) the shared base image into the VM and
//! grows it so cloud-init has room for the harness preset. Every VM therefore
//! has its own writable disk, shared by all of that VM's projects.

use std::fs;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};

use hegn_config::Config;
use hegn_config::vm::VmConfig;

use crate::provenance;

/// Ensure the VM has a private root filesystem and return its path.
///
/// The first start copies (or reflinks) the global image into the VM and
/// records its base image provenance. A pre-existing explicit image is never
/// copied; a missing one is an error.
pub fn prepare_rootfs(config: &Config, vm: &VmConfig) -> Result<PathBuf> {
    let dest = vm.rootfs_path(config);
    if crate::is_regular_file(&dest) {
        // A VM created by an older hegn version may still use the cloud
        // image's 2.2 GiB size. Grow it before the next boot so the
        // provisioner has room for Node.js and the harness.
        grow_rootfs(config, &dest)?;
        return Ok(dest);
    }
    if vm.rootfs_image.is_some() {
        bail!("VM rootfs_image {} does not exist", dest.display());
    }
    let source_path = canonical_rootfs_image(&config.rootfs_image)?;
    hegn_shared::fs::create_private_dir(dest.parent().unwrap_or(&dest))?;
    let tmp = dest.with_file_name(format!(".rootfs.part-{}", std::process::id()));
    let _ = fs::remove_file(&tmp);
    let result = (|| -> Result<()> {
        let mut source = fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
            .open(&source_path)
            .with_context(|| format!("failed to open {}", config.rootfs_image.display()))?;
        let mut target = fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
            .open(&tmp)
            .with_context(|| format!("failed to create {}", tmp.display()))?;
        // FICLONE is supported by btrfs/XFS/overlayfs. Fall back to a
        // sparse-aware copy on filesystems without reflink support so multi-GiB
        // sparse raw images do not materialize gigabytes of zero blocks.
        use std::os::unix::io::AsRawFd;
        const FICLONE: libc::Ioctl = 0x4004_9409 as libc::Ioctl;
        let cloned = unsafe { libc::ioctl(target.as_raw_fd(), FICLONE, source.as_raw_fd()) } == 0;
        if !cloned {
            target.set_len(0)?;
            copy_sparse(&mut source, &mut target)?;
        }
        target.sync_all()?;
        fs::rename(&tmp, &dest).with_context(|| format!("failed to install {}", dest.display()))?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result?;
    grow_rootfs(config, &dest)?;
    provenance::write(config, vm)?;
    Ok(dest)
}

/// Resolve the configured base image to a canonical regular file.
///
/// The configured path may be a symlink to a versioned image, but the target
/// must be a regular file. Callers open the returned path with `O_NOFOLLOW`,
/// so the final component cannot be swapped for a symlink after validation.
/// Errors name the configured path, not the resolved target.
fn canonical_rootfs_image(configured: &Path) -> Result<PathBuf> {
    let canonical = configured
        .canonicalize()
        .with_context(|| format!("base rootfs {} is missing", configured.display()))?;
    if !crate::is_regular_file(&canonical) {
        bail!("base rootfs {} is not a regular file", configured.display());
    }
    Ok(canonical)
}

/// Copy `source` to `target`, preserving sparse holes via `SEEK_DATA`/`SEEK_HOLE`
/// when supported by the filesystem.
fn copy_sparse(source: &mut fs::File, target: &mut fs::File) -> Result<()> {
    use std::io::{Read, Seek, SeekFrom, Write};
    use std::os::unix::io::AsRawFd;

    let total_len = source.metadata()?.len();
    target.set_len(total_len)?;
    if total_len == 0 {
        return Ok(());
    }

    let src_fd = source.as_raw_fd();
    let mut offset: u64 = 0;
    let mut buf = vec![0u8; 256 * 1024];
    while offset < total_len {
        let data_start = unsafe { libc::lseek(src_fd, offset as libc::off_t, libc::SEEK_DATA) };
        if data_start < 0 {
            let err = std::io::Error::last_os_error();
            if err.raw_os_error() == Some(libc::ENXIO) {
                // Rest of the file is a trailing sparse hole; `set_len` already sized it.
                return Ok(());
            }
            // Filesystem does not support SEEK_DATA: fall back to a regular buffered copy.
            source.seek(SeekFrom::Start(0))?;
            target.seek(SeekFrom::Start(0))?;
            std::io::copy(source, target)?;
            return Ok(());
        }
        let data_start = data_start as u64;
        let hole_start = unsafe { libc::lseek(src_fd, data_start as libc::off_t, libc::SEEK_HOLE) };
        let data_end = if hole_start < 0 {
            total_len
        } else {
            (hole_start as u64).min(total_len)
        };
        source.seek(SeekFrom::Start(data_start))?;
        target.seek(SeekFrom::Start(data_start))?;
        let mut remaining = data_end.saturating_sub(data_start);
        while remaining > 0 {
            let to_read = (remaining as usize).min(buf.len());
            let read = source.read(&mut buf[..to_read])?;
            if read == 0 {
                break;
            }
            target.write_all(&buf[..read])?;
            remaining -= read as u64;
        }
        offset = data_end;
    }
    Ok(())
}

/// Grow the guest disk before the first boot. Cloud-init installs the harness
/// inside the guest, so the upstream 2.2 GiB image is too small.
fn grow_rootfs(config: &Config, path: &Path) -> Result<()> {
    if !config.cloud_init {
        return Ok(());
    }
    crate::rootfs::grow_to_minimum_with_qemu_img(
        path,
        config.rootfs_format,
        config.max_rootfs_bytes(),
        config.resolved_qemu_img().as_deref(),
    )
    .with_context(|| {
        format!(
            "failed to grow the VM rootfs {} (the first boot needs room for the harness \
             preset)",
            path.display()
        )
    })?;
    Ok(())
}

#[cfg(test)]
#[allow(clippy::field_reassign_with_default)]
mod tests {
    use super::*;
    use crate::provenance::{self, BASE_IMAGE_PROVENANCE_VERSION, BaseImageFreshness};
    use hegn_config::vm::VmConfig;

    fn config(dir: &Path) -> Config {
        let mut config = Config::default();
        config.vms_dir = dir.join("vms");
        config.projects_root = dir.join("projects");
        config
    }

    fn vm(name: &str) -> VmConfig {
        VmConfig {
            name: name.into(),
            ..VmConfig::default()
        }
    }

    #[test]
    fn prepares_a_private_rootfs_copy_without_touching_the_base() {
        let dir = tempfile::tempdir().unwrap();
        let mut cfg = config(dir.path());
        cfg.rootfs_image = dir.path().join("base.qcow2");
        cfg.rootfs_format = hegn_config::RootfsFormat::Qcow2;
        // This fixture is not a real qcow2 image, so disable the first-boot
        // growth path and assert the plain copy behaviour.
        cfg.cloud_init = false;
        fs::write(&cfg.rootfs_image, b"rootfs-bytes").unwrap();
        let rootfs = prepare_rootfs(&cfg, &vm("demo")).unwrap();
        assert!(rootfs.starts_with(cfg.vms_dir.join("demo")));
        assert_eq!(fs::read(&rootfs).unwrap(), b"rootfs-bytes");
        assert_eq!(fs::read(&cfg.rootfs_image).unwrap(), b"rootfs-bytes");
        // A second call reuses the same private copy.
        assert_eq!(prepare_rootfs(&cfg, &vm("demo")).unwrap(), rootfs);
    }

    #[test]
    fn prepare_rootfs_records_base_image_provenance_for_a_new_copy() {
        let dir = tempfile::tempdir().unwrap();
        let mut cfg = config(dir.path());
        cfg.rootfs_image = dir.path().join("base.qcow2");
        cfg.cloud_init = false;
        fs::write(&cfg.rootfs_image, b"rootfs-bytes").unwrap();
        let vm = vm("demo");

        let rootfs = prepare_rootfs(&cfg, &vm).unwrap();

        let record_path = provenance::path(&cfg, &vm);
        assert!(record_path.is_file(), "{}", record_path.display());
        let record = provenance::load(&cfg, &vm).unwrap().unwrap();
        assert_eq!(record.version, BASE_IMAGE_PROVENANCE_VERSION);
        assert_eq!(record.rootfs_url, cfg.rootfs_url);
        assert_eq!(record.rootfs_sha256, cfg.rootfs_sha256);
        assert_eq!(record.kernel_url, cfg.kernel_url);
        assert_eq!(record.kernel_sha256, cfg.kernel_sha256);
        assert_eq!(record.rootfs_artifact, "base.qcow2");
        assert_eq!(
            record.kernel_artifact,
            cfg.kernel_image
                .file_name()
                .unwrap()
                .to_string_lossy()
                .into_owned()
        );
        assert_eq!(record.rootfs_format, cfg.rootfs_format);
        assert_eq!(
            provenance::freshness(Some(&record), &cfg),
            BaseImageFreshness::Current
        );

        let raw_before = fs::read(&record_path).unwrap();
        assert_eq!(prepare_rootfs(&cfg, &vm).unwrap(), rootfs);
        assert_eq!(fs::read(&record_path).unwrap(), raw_before);
        assert_eq!(provenance::load(&cfg, &vm).unwrap(), Some(record));
    }

    #[test]
    fn prepare_rootfs_leaves_an_explicit_vm_image_without_provenance() {
        let dir = tempfile::tempdir().unwrap();
        let mut cfg = config(dir.path());
        cfg.rootfs_image = dir.path().join("base.qcow2");
        cfg.cloud_init = false;
        fs::write(&cfg.rootfs_image, b"base").unwrap();
        let explicit = dir.path().join("custom.qcow2");
        fs::write(&explicit, b"custom").unwrap();
        let mut vm = vm("demo");
        vm.rootfs_image = Some(explicit.clone());

        let rootfs = prepare_rootfs(&cfg, &vm).unwrap();

        assert_eq!(rootfs, explicit);
        assert!(!provenance::path(&cfg, &vm).exists());
        assert_eq!(provenance::load(&cfg, &vm).unwrap(), None);
    }

    #[test]
    fn prepare_rootfs_keeps_an_existing_vm_without_provenance() {
        let dir = tempfile::tempdir().unwrap();
        let mut cfg = config(dir.path());
        cfg.cloud_init = false;
        let vm = vm("demo");
        let existing = vm.rootfs_path(&cfg);
        fs::create_dir_all(existing.parent().unwrap()).unwrap();
        fs::write(&existing, b"existing-rootfs").unwrap();

        assert_eq!(prepare_rootfs(&cfg, &vm).unwrap(), existing);

        assert!(!provenance::path(&cfg, &vm).exists());
        assert_eq!(provenance::load(&cfg, &vm).unwrap(), None);
        assert_eq!(fs::read(&existing).unwrap(), b"existing-rootfs");
    }

    #[test]
    fn rootfs_path_uses_the_vm_directory_and_configured_format() {
        let dir = tempfile::tempdir().unwrap();
        let mut cfg = config(dir.path());
        cfg.rootfs_format = hegn_config::RootfsFormat::Raw;
        let vm = vm("demo");
        assert_eq!(vm.rootfs_path(&cfg), cfg.vms_dir.join("demo/rootfs.raw"));
        cfg.rootfs_format = hegn_config::RootfsFormat::Qcow2;
        assert_eq!(vm.rootfs_path(&cfg), cfg.vms_dir.join("demo/rootfs.qcow2"));
        // An explicit per-VM image always wins.
        let mut vm = vm;
        vm.rootfs_image = Some(dir.path().join("explicit.img"));
        assert_eq!(vm.rootfs_path(&cfg), dir.path().join("explicit.img"));
    }

    #[test]
    fn prepare_rootfs_reports_a_missing_base_image() {
        let dir = tempfile::tempdir().unwrap();
        let mut cfg = config(dir.path());
        cfg.rootfs_image = dir.path().join("missing-base.qcow2");
        cfg.cloud_init = false;

        let err = prepare_rootfs(&cfg, &vm("demo")).unwrap_err().to_string();
        assert!(err.contains("base rootfs"), "{err}");
        assert!(!vm("demo").rootfs_path(&cfg).exists());
    }

    #[test]
    fn prepare_rootfs_follows_a_symlinked_base_image() {
        let dir = tempfile::tempdir().unwrap();
        let mut cfg = config(dir.path());
        cfg.cloud_init = false;
        let real = dir.path().join("base-v1.qcow2");
        fs::write(&real, b"base-bytes").unwrap();
        let link = dir.path().join("base.qcow2");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        cfg.rootfs_image = link.clone();

        let rootfs = prepare_rootfs(&cfg, &vm("demo")).unwrap();
        assert!(rootfs.starts_with(cfg.vms_dir.join("demo")));
        assert_eq!(fs::read(&rootfs).unwrap(), b"base-bytes");
        assert_eq!(fs::read(&real).unwrap(), b"base-bytes");
    }

    #[test]
    fn prepare_rootfs_rejects_dangling_and_directory_base_symlinks() {
        let dir = tempfile::tempdir().unwrap();
        let mut cfg = config(dir.path());
        cfg.cloud_init = false;

        let dangling = dir.path().join("dangling.qcow2");
        std::os::unix::fs::symlink(dir.path().join("missing.qcow2"), &dangling).unwrap();
        cfg.rootfs_image = dangling;
        let err = prepare_rootfs(&cfg, &vm("demo")).unwrap_err().to_string();
        assert!(err.contains("base rootfs"), "{err}");
        assert!(err.contains("dangling.qcow2"), "{err}");

        let target = dir.path().join("images");
        fs::create_dir(&target).unwrap();
        let directory_link = dir.path().join("directory.qcow2");
        std::os::unix::fs::symlink(&target, &directory_link).unwrap();
        cfg.rootfs_image = directory_link;
        let err = prepare_rootfs(&cfg, &vm("demo")).unwrap_err().to_string();
        assert!(err.contains("not a regular file"), "{err}");
        assert!(err.contains("directory.qcow2"), "{err}");
        assert!(!vm("demo").rootfs_path(&cfg).exists());
    }

    #[test]
    fn prepare_rootfs_reports_a_missing_explicit_vm_image() {
        let dir = tempfile::tempdir().unwrap();
        let mut cfg = config(dir.path());
        cfg.rootfs_image = dir.path().join("base.qcow2");
        cfg.cloud_init = false;
        fs::write(&cfg.rootfs_image, b"base").unwrap();
        let mut vm = vm("demo");
        vm.rootfs_image = Some(dir.path().join("gone.qcow2"));

        let err = prepare_rootfs(&cfg, &vm).unwrap_err().to_string();
        assert!(err.contains("does not exist"), "{err}");
        assert_eq!(fs::read(&cfg.rootfs_image).unwrap(), b"base");
    }

    #[test]
    fn prepared_rootfs_is_private_and_leaves_no_partial_file() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let mut cfg = config(dir.path());
        cfg.rootfs_image = dir.path().join("base.img");
        cfg.cloud_init = false;
        fs::write(&cfg.rootfs_image, b"base").unwrap();
        let rootfs = prepare_rootfs(&cfg, &vm("demo")).unwrap();

        assert_eq!(
            fs::metadata(&rootfs).unwrap().permissions().mode() & 0o777,
            0o600
        );
        let leftovers: Vec<_> = fs::read_dir(rootfs.parent().unwrap())
            .unwrap()
            .filter_map(|entry| entry.ok())
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .filter(|name| name.starts_with(".rootfs.part-"))
            .collect();
        assert!(leftovers.is_empty(), "{leftovers:?}");
    }
}
