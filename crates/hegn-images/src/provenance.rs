//! Provenance record for the base image a VM's private rootfs was copied from.
//!
//! Every VM that receives a private copy of the configured base image records
//! the pins it was created from in `base-image.json` next to `vm.toml`.
//! Comparing that record with the current configuration tells hegn whether the
//! VM's rootfs still matches the configured base image or predates a pin
//! change (for example after `hegn images update`).

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use hegn_config::vm::VmConfig;
use hegn_config::{Config, RootfsFormat};
use hegn_shared::fs::{create_private_dir, read_to_string_bounded, write_private_atomic};

/// Version of the persisted [`BaseImageProvenance`] schema.
pub const BASE_IMAGE_PROVENANCE_VERSION: u32 = 1;

/// File name of the provenance record inside the VM directory.
const PROVENANCE_FILE: &str = "base-image.json";

/// Largest provenance file hegn will read. The record only holds a handful of
/// URLs, digests and file names, so anything larger is corrupt.
const MAX_PROVENANCE_BYTES: u64 = 32 * 1024;

/// Pinned upstream image details a private VM rootfs was created from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct BaseImageProvenance {
    /// Schema version of this record.
    pub version: u32,
    /// When the private rootfs copy was created.
    pub created_at: DateTime<Utc>,
    /// Pinned upstream rootfs URL at creation time.
    pub rootfs_url: String,
    /// Pinned upstream rootfs SHA-256 at creation time.
    pub rootfs_sha256: String,
    /// Pinned upstream kernel URL at creation time.
    pub kernel_url: String,
    /// Pinned upstream kernel SHA-256 at creation time.
    pub kernel_sha256: String,
    /// File name of the configured rootfs image that was copied.
    pub rootfs_artifact: String,
    /// File name of the configured kernel image.
    pub kernel_artifact: String,
    /// On-disk format of the copied rootfs image.
    pub rootfs_format: RootfsFormat,
}

impl Default for BaseImageProvenance {
    fn default() -> Self {
        Self {
            version: BASE_IMAGE_PROVENANCE_VERSION,
            created_at: DateTime::<Utc>::UNIX_EPOCH,
            rootfs_url: String::new(),
            rootfs_sha256: String::new(),
            kernel_url: String::new(),
            kernel_sha256: String::new(),
            rootfs_artifact: String::new(),
            kernel_artifact: String::new(),
            rootfs_format: RootfsFormat::default(),
        }
    }
}

/// Whether a VM's private rootfs still matches the configured base image.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum BaseImageFreshness {
    /// The rootfs was copied from the currently configured pins.
    Current,
    /// The configured pins changed since the rootfs was copied.
    Outdated,
    /// No provenance record exists (for example a VM created by an older hegn).
    Unknown,
}

impl BaseImageFreshness {
    /// Stable lowercase label, matching the serialized value.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Current => "current",
            Self::Outdated => "outdated",
            Self::Unknown => "unknown",
        }
    }
}

/// Path of the provenance record: `<vms_dir>/<vm>/base-image.json`.
pub fn path(config: &Config, vm: &VmConfig) -> PathBuf {
    vm.dir(&config.vms_dir).join(PROVENANCE_FILE)
}

/// Record the current base image pins for a VM's freshly created rootfs.
///
/// The VM directory is created or tightened as a private (`0700`) directory and
/// the record is written atomically as a private (`0600`) file. A symlink at
/// the record path is replaced, never followed. Returns the written record.
///
/// # Errors
///
/// Returns an error when the private VM directory cannot be created, the record
/// cannot be serialized, or the atomic write fails.
pub fn write(config: &Config, vm: &VmConfig) -> Result<BaseImageProvenance> {
    let vms_dir = vm.dir(&config.vms_dir);
    let path = vms_dir.join(PROVENANCE_FILE);
    let provenance = BaseImageProvenance {
        version: BASE_IMAGE_PROVENANCE_VERSION,
        created_at: Utc::now(),
        rootfs_url: config.rootfs_url.clone(),
        rootfs_sha256: config.rootfs_sha256.clone(),
        kernel_url: config.kernel_url.clone(),
        kernel_sha256: config.kernel_sha256.clone(),
        rootfs_artifact: artifact_name(&config.rootfs_image),
        kernel_artifact: artifact_name(&config.kernel_image),
        rootfs_format: config.rootfs_format,
    };
    create_private_dir(&vms_dir)
        .with_context(|| format!("failed to create {}", vms_dir.display()))?;
    let raw = serde_json::to_vec_pretty(&provenance)
        .with_context(|| format!("failed to serialize {}", path.display()))?;
    write_private_atomic(&path, raw)
        .with_context(|| format!("failed to write {}", path.display()))?;
    Ok(provenance)
}

/// Load a VM's provenance record.
///
/// Returns `Ok(None)` only when the record is missing. A symlink, a non-regular
/// file, an oversized file or malformed JSON is an error.
///
/// # Errors
///
/// Returns an error when the record exists but cannot be read as a bounded
/// regular file or cannot be parsed as [`BaseImageProvenance`].
pub fn load(config: &Config, vm: &VmConfig) -> Result<Option<BaseImageProvenance>> {
    let path = path(config, vm);
    let raw = match read_to_string_bounded(&path, MAX_PROVENANCE_BYTES) {
        Ok(raw) => raw,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => {
            return Err(error).with_context(|| format!("failed to read {}", path.display()));
        }
    };
    let provenance = serde_json::from_str(&raw)
        .with_context(|| format!("failed to parse {}", path.display()))?;
    Ok(Some(provenance))
}

/// Compare recorded provenance with the current base image pins.
///
/// `None` yields [`BaseImageFreshness::Unknown`]. Otherwise the rootfs is
/// [`BaseImageFreshness::Current`] only when the rootfs URL and digest, kernel
/// URL and digest, and rootfs format all still match the configuration.
pub fn freshness(provenance: Option<&BaseImageProvenance>, config: &Config) -> BaseImageFreshness {
    let Some(provenance) = provenance else {
        return BaseImageFreshness::Unknown;
    };
    let matches = provenance.rootfs_url == config.rootfs_url
        && provenance.rootfs_sha256 == config.rootfs_sha256
        && provenance.kernel_url == config.kernel_url
        && provenance.kernel_sha256 == config.kernel_sha256
        && provenance.rootfs_format == config.rootfs_format;
    if matches {
        BaseImageFreshness::Current
    } else {
        BaseImageFreshness::Outdated
    }
}

fn artifact_name(path: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default()
}

#[cfg(test)]
#[allow(clippy::field_reassign_with_default)]
mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::fs::PermissionsExt;

    fn config(dir: &Path) -> Config {
        let mut config = Config::default();
        config.vms_dir = dir.join("vms");
        config.kernel_image = dir.join("images/vmlinux");
        config.rootfs_image = dir.join("images/rootfs.qcow2");
        config.kernel_url = "https://example.test/pinned/vmlinux".into();
        config.kernel_sha256 = "a".repeat(64);
        config.rootfs_url = "https://example.test/pinned/rootfs.qcow2".into();
        config.rootfs_sha256 = "b".repeat(64);
        config.rootfs_format = RootfsFormat::Qcow2;
        config
    }

    fn vm(name: &str) -> VmConfig {
        VmConfig {
            name: name.into(),
            ..VmConfig::default()
        }
    }

    #[test]
    fn write_then_load_roundtrips_the_current_config_pins() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = config(dir.path());
        let vm = vm("demo");
        let before = Utc::now();

        let written = write(&cfg, &vm).unwrap();
        let loaded = load(&cfg, &vm).unwrap().unwrap();

        assert_eq!(loaded, written);
        assert_eq!(written.version, BASE_IMAGE_PROVENANCE_VERSION);
        assert!(written.created_at >= before);
        assert!(written.created_at <= Utc::now());
        assert_eq!(written.rootfs_url, cfg.rootfs_url);
        assert_eq!(written.rootfs_sha256, cfg.rootfs_sha256);
        assert_eq!(written.kernel_url, cfg.kernel_url);
        assert_eq!(written.kernel_sha256, cfg.kernel_sha256);
        assert_eq!(written.rootfs_artifact, "rootfs.qcow2");
        assert_eq!(written.kernel_artifact, "vmlinux");
        assert_eq!(written.rootfs_format, RootfsFormat::Qcow2);
        assert_eq!(freshness(Some(&loaded), &cfg), BaseImageFreshness::Current);
    }

    #[test]
    fn write_creates_a_private_0600_record_without_leftovers() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = config(dir.path());
        let vm = vm("demo");

        write(&cfg, &vm).unwrap();
        let path = path(&cfg, &vm);
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        let entries: Vec<_> = fs::read_dir(path.parent().unwrap())
            .unwrap()
            .flatten()
            .map(|entry| entry.file_name())
            .collect();
        assert_eq!(entries, vec![std::ffi::OsString::from("base-image.json")]);
    }

    #[test]
    fn write_replaces_a_symlink_without_following_it() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = config(dir.path());
        let vm = vm("demo");
        let vm_dir = vm.dir(&cfg.vms_dir);
        fs::create_dir_all(&vm_dir).unwrap();
        let target = dir.path().join("target.json");
        fs::write(&target, b"keep").unwrap();
        let link = path(&cfg, &vm);
        std::os::unix::fs::symlink(&target, &link).unwrap();

        let written = write(&cfg, &vm).unwrap();

        assert_eq!(fs::read(&target).unwrap(), b"keep");
        assert!(
            !fs::symlink_metadata(&link)
                .unwrap()
                .file_type()
                .is_symlink(),
            "the rename must replace the symlink itself"
        );
        assert_eq!(load(&cfg, &vm).unwrap(), Some(written));
    }

    #[test]
    fn load_returns_none_for_a_missing_record() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = config(dir.path());

        assert_eq!(load(&cfg, &vm("demo")).unwrap(), None);
        assert_eq!(freshness(None, &cfg), BaseImageFreshness::Unknown);
    }

    #[test]
    fn load_rejects_a_symlinked_record() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = config(dir.path());
        let vm = vm("demo");
        write(&cfg, &vm).unwrap();
        let record = path(&cfg, &vm);
        let real = dir.path().join("real.json");
        fs::rename(&record, &real).unwrap();
        std::os::unix::fs::symlink(&real, &record).unwrap();

        let err = load(&cfg, &vm).unwrap_err();
        assert!(format!("{err:#}").contains("base-image.json"), "{err:#}");
    }

    #[test]
    fn load_rejects_a_directory_and_an_oversized_record() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = config(dir.path());
        let vm = vm("demo");
        let record = path(&cfg, &vm);
        fs::create_dir_all(&record).unwrap();
        let err = load(&cfg, &vm).unwrap_err();
        assert!(format!("{err:#}").contains("not a regular file"), "{err:#}");

        fs::remove_dir(&record).unwrap();
        fs::write(&record, vec![b' '; MAX_PROVENANCE_BYTES as usize + 1]).unwrap();
        let err = load(&cfg, &vm).unwrap_err();
        assert!(
            format!("{err:#}").contains("exceeds maximum size"),
            "{err:#}"
        );
    }

    #[test]
    fn load_rejects_corrupt_json_and_unknown_fields() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = config(dir.path());
        let vm = vm("demo");
        let record = path(&cfg, &vm);
        fs::create_dir_all(record.parent().unwrap()).unwrap();

        fs::write(&record, b"{not json").unwrap();
        let err = load(&cfg, &vm).unwrap_err();
        assert!(format!("{err:#}").contains("failed to parse"), "{err:#}");

        fs::write(&record, br#"{"unexpected": true}"#).unwrap();
        let err = load(&cfg, &vm).unwrap_err();
        assert!(format!("{err:#}").contains("failed to parse"), "{err:#}");
    }

    #[test]
    fn freshness_tracks_url_digest_and_format_changes() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = config(dir.path());
        let vm = vm("demo");
        let provenance = write(&cfg, &vm).unwrap();

        let mut changed = cfg.clone();
        changed.rootfs_url = "https://example.test/updated/rootfs.qcow2".into();
        assert_eq!(
            freshness(Some(&provenance), &changed),
            BaseImageFreshness::Outdated
        );

        let mut changed = cfg.clone();
        changed.rootfs_sha256 = "c".repeat(64);
        assert_eq!(
            freshness(Some(&provenance), &changed),
            BaseImageFreshness::Outdated
        );

        let mut changed = cfg.clone();
        changed.kernel_url = "https://example.test/updated/vmlinux".into();
        assert_eq!(
            freshness(Some(&provenance), &changed),
            BaseImageFreshness::Outdated
        );

        let mut changed = cfg.clone();
        changed.kernel_sha256 = "d".repeat(64);
        assert_eq!(
            freshness(Some(&provenance), &changed),
            BaseImageFreshness::Outdated
        );

        let mut changed = cfg.clone();
        changed.rootfs_format = RootfsFormat::Raw;
        assert_eq!(
            freshness(Some(&provenance), &changed),
            BaseImageFreshness::Outdated
        );

        assert_eq!(
            freshness(Some(&provenance), &cfg),
            BaseImageFreshness::Current
        );
    }
}
