//! Planning and persistence for `hegn images update`.
//!
//! The configured kernel and rootfs pins are compared with the compiled-in
//! current pin and the historical pin table. A configured pin that matches the
//! current pin is [`PinState::Current`]; one that matches a superseded history
//! record is [`PinState::Outdated`] and can be advanced to the current pin; any
//! other URL/SHA-256 pair is a user customization that hegn never rewrites.

use std::ffi::OsString;
use std::fs::{self, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use chrono::Local;
use serde::{Deserialize, Serialize};

use hegn_config::pins::PinRecord;
use hegn_config::{Config, RootfsFormat};
use hegn_shared::fs::{create_private_dir_if_missing, read_regular_bounded};

const KERNEL_ASSET: &str = "kernel";
const ROOTFS_ASSET: &str = "rootfs";

/// Largest existing config file hegn will read before rewriting it.
const MAX_CONFIG_BYTES: u64 = 4 * 1024 * 1024;

/// Classification of one configured image pin against the compiled-in pins.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PinState {
    /// The configured pair already matches the current compiled-in pin.
    Current,
    /// The configured pair matches a superseded pin in the history table.
    Outdated,
    /// The configured pair matches neither the current pin nor any history.
    Customized,
}

/// Planned update for a single pinned asset (kernel or rootfs).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ImagePinUpdate {
    /// Asset name: `"kernel"` or `"rootfs"`.
    pub asset: &'static str,
    /// Classification of the currently configured pin.
    pub state: PinState,
    /// Currently configured download URL.
    pub current_url: String,
    /// Currently configured expected SHA-256 digest.
    pub current_sha256: String,
    /// Currently configured image path.
    pub current_path: PathBuf,
    /// URL the updated pin would use, when the pin is outdated.
    pub target_url: Option<String>,
    /// SHA-256 digest the updated pin would use, when the pin is outdated.
    pub target_sha256: Option<String>,
    /// Image path after the update, when the pin is outdated.
    pub target_path: Option<PathBuf>,
    /// Rootfs format after the update; always `None` for the kernel.
    pub target_format: Option<RootfsFormat>,
}

/// Complete update plan for the configured kernel and rootfs pins.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImageUpdatePlan {
    /// One entry each for the kernel and the rootfs.
    pub items: Vec<ImagePinUpdate>,
    /// `true` when at least one pin is outdated and the config would change.
    pub changed: bool,
    /// Configuration after applying all outdated-pin updates.
    pub updated_config: Config,
}

/// Result of persisting an [`ImageUpdatePlan`] to disk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigWriteOutcome {
    /// Config path that was targeted.
    pub path: PathBuf,
    /// `true` when the config file was rewritten.
    pub written: bool,
    /// Backup of the previous config, when one existed.
    pub backup: Option<PathBuf>,
    /// Configuration now stored at [`Self::path`].
    pub config: Config,
}

enum Classification<'a> {
    Current,
    Outdated(&'a PinRecord),
    Customized,
}

impl Classification<'_> {
    fn state(&self) -> PinState {
        match self {
            Self::Current => PinState::Current,
            Self::Outdated(_) => PinState::Outdated,
            Self::Customized => PinState::Customized,
        }
    }
}

fn classify_kernel<'a>(
    config: &Config,
    current: &PinRecord,
    history: &'a [PinRecord],
) -> Classification<'a> {
    if config.kernel_url == current.kernel_url && config.kernel_sha256 == current.kernel_sha256 {
        return Classification::Current;
    }
    history
        .iter()
        .find(|record| {
            record.arch == current.arch
                && record.kernel_url == config.kernel_url
                && record.kernel_sha256 == config.kernel_sha256
        })
        .map_or(Classification::Customized, Classification::Outdated)
}

fn classify_rootfs<'a>(
    config: &Config,
    current: &PinRecord,
    history: &'a [PinRecord],
) -> Classification<'a> {
    if config.rootfs_url == current.rootfs_url && config.rootfs_sha256 == current.rootfs_sha256 {
        return Classification::Current;
    }
    history
        .iter()
        .find(|record| {
            record.arch == current.arch
                && record.rootfs_url == config.rootfs_url
                && record.rootfs_sha256 == config.rootfs_sha256
        })
        .map_or(Classification::Customized, Classification::Outdated)
}

/// Image path after advancing from `historical_artifact` to `current_artifact`.
///
/// Only an image still living at the default `<images_dir>/<artifact>` location
/// follows the new artifact filename; a custom path stays where the user put
/// it while its URL and digest are updated.
fn updated_image_path(
    configured: &Path,
    images_dir: &Path,
    historical_artifact: &str,
    current_artifact: &str,
) -> PathBuf {
    if configured == images_dir.join(historical_artifact) {
        images_dir.join(current_artifact)
    } else {
        configured.to_path_buf()
    }
}

/// Build an update plan from explicit pin records and image directory.
///
/// This is the injectable core of [`plan`] so callers and tests can classify
/// pins against synthetic history without touching compiled-in constants.
#[must_use]
pub fn plan_with(
    config: &Config,
    current: &PinRecord,
    history: &[PinRecord],
    images_dir: &Path,
) -> ImageUpdatePlan {
    let mut updated_config = config.clone();
    let mut changed = false;
    let mut items = Vec::with_capacity(2);

    let kernel_class = classify_kernel(config, current, history);
    let (target_url, target_sha256, target_path, target_format) = match kernel_class {
        Classification::Outdated(record) => {
            let target_path = updated_image_path(
                &config.kernel_image,
                images_dir,
                record.kernel_artifact,
                current.kernel_artifact,
            );
            let target_url = current.kernel_url.to_string();
            let target_sha256 = current.kernel_sha256.to_string();
            updated_config.kernel_url.clone_from(&target_url);
            updated_config.kernel_sha256.clone_from(&target_sha256);
            updated_config.kernel_image.clone_from(&target_path);
            changed = true;
            (
                Some(target_url),
                Some(target_sha256),
                Some(target_path),
                None,
            )
        }
        Classification::Current | Classification::Customized => (None, None, None, None),
    };
    items.push(ImagePinUpdate {
        asset: KERNEL_ASSET,
        state: kernel_class.state(),
        current_url: config.kernel_url.clone(),
        current_sha256: config.kernel_sha256.clone(),
        current_path: config.kernel_image.clone(),
        target_url,
        target_sha256,
        target_path,
        target_format,
    });

    let rootfs_class = classify_rootfs(config, current, history);
    let (target_url, target_sha256, target_path, target_format) = match rootfs_class {
        Classification::Outdated(record) => {
            let target_path = updated_image_path(
                &config.rootfs_image,
                images_dir,
                record.rootfs_artifact,
                current.rootfs_artifact,
            );
            let target_url = current.rootfs_url.to_string();
            let target_sha256 = current.rootfs_sha256.to_string();
            let target_format = current.rootfs_format;
            updated_config.rootfs_url.clone_from(&target_url);
            updated_config.rootfs_sha256.clone_from(&target_sha256);
            updated_config.rootfs_image.clone_from(&target_path);
            updated_config.rootfs_format = target_format;
            changed = true;
            (
                Some(target_url),
                Some(target_sha256),
                Some(target_path),
                Some(target_format),
            )
        }
        Classification::Current | Classification::Customized => (None, None, None, None),
    };
    items.push(ImagePinUpdate {
        asset: ROOTFS_ASSET,
        state: rootfs_class.state(),
        current_url: config.rootfs_url.clone(),
        current_sha256: config.rootfs_sha256.clone(),
        current_path: config.rootfs_image.clone(),
        target_url,
        target_sha256,
        target_path,
        target_format,
    });

    ImageUpdatePlan {
        items,
        changed,
        updated_config,
    }
}

fn default_images_dir() -> PathBuf {
    let home = dirs::home_dir().unwrap_or_else(|| PathBuf::from("."));
    dirs::data_dir()
        .unwrap_or_else(|| home.join(".local/share"))
        .join("hegn/images")
}

/// Build an update plan from the compiled-in pins and the default image dir.
#[must_use]
pub fn plan(config: &Config) -> ImageUpdatePlan {
    let current = hegn_config::pins::current_pin();
    plan_with(
        config,
        &current,
        hegn_config::pins::PIN_HISTORY,
        &default_images_dir(),
    )
}

fn config_parent(config_path: &Path) -> &Path {
    config_path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."))
}

fn write_backup(config_path: &Path, original: &[u8], stamp: &str) -> Result<PathBuf> {
    let parent = config_parent(config_path);
    let file_name = config_path
        .file_name()
        .with_context(|| format!("config path {} has no file name", config_path.display()))?;
    let mut counter: u32 = 0;
    loop {
        let mut name = OsString::from(file_name);
        if counter == 0 {
            name.push(format!(".bak-{stamp}"));
        } else {
            name.push(format!(".bak-{stamp}-{counter}"));
        }
        let candidate = parent.join(name);
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
            .open(&candidate)
        {
            Ok(mut file) => {
                let result = (|| -> Result<()> {
                    file.set_permissions(fs::Permissions::from_mode(0o600))
                        .with_context(|| {
                            format!("failed to secure backup {}", candidate.display())
                        })?;
                    file.write_all(original).with_context(|| {
                        format!("failed to write backup {}", candidate.display())
                    })?;
                    file.sync_all().with_context(|| {
                        format!("failed to sync backup {}", candidate.display())
                    })?;
                    Ok(())
                })();
                if let Err(error) = result {
                    let _ = fs::remove_file(&candidate);
                    return Err(error);
                }
                return Ok(candidate);
            }
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                counter = counter
                    .checked_add(1)
                    .context("too many config backup files")?;
            }
            Err(error) => {
                return Err(error)
                    .with_context(|| format!("failed to create backup {}", candidate.display()));
            }
        }
    }
}

/// Persist an image update plan to `config_path`.
///
/// Returns without touching the filesystem when the plan changes no pins.
/// Otherwise an existing config is copied to a private timestamped backup and
/// the updated config is written atomically through a private sibling temporary
/// file. Symlinked config paths are refused.
///
/// # Errors
///
/// Returns an error if `config_path` is a symlink or not a regular file, if a
/// backup cannot be created, or if the updated configuration cannot be
/// serialized or written.
pub fn write_plan(plan: &ImageUpdatePlan, config_path: &Path) -> Result<ConfigWriteOutcome> {
    if !plan.changed {
        return Ok(ConfigWriteOutcome {
            path: config_path.to_path_buf(),
            written: false,
            backup: None,
            config: plan.updated_config.clone(),
        });
    }

    let original = match fs::symlink_metadata(config_path) {
        Ok(metadata) if metadata.file_type().is_symlink() => {
            bail!("refusing symlinked config {}", config_path.display());
        }
        Ok(metadata) if !metadata.file_type().is_file() => {
            bail!("config {} is not a regular file", config_path.display());
        }
        Ok(_) => Some(
            read_regular_bounded(config_path, MAX_CONFIG_BYTES)
                .with_context(|| format!("failed to read config {}", config_path.display()))?,
        ),
        Err(error) if error.kind() == io::ErrorKind::NotFound => None,
        Err(error) => {
            return Err(error)
                .with_context(|| format!("failed to inspect config {}", config_path.display()));
        }
    };

    let serialized = toml::to_string_pretty(&plan.updated_config)
        .context("failed to serialize updated config")?;

    let parent = config_parent(config_path);
    create_private_dir_if_missing(parent)
        .with_context(|| format!("failed to create {}", parent.display()))?;

    let backup = match original.as_deref() {
        Some(bytes) => {
            let stamp = Local::now().format("%Y%m%d-%H%M%S").to_string();
            Some(write_backup(config_path, bytes, &stamp)?)
        }
        None => None,
    };

    let file_name = config_path
        .file_name()
        .with_context(|| format!("config path {} has no file name", config_path.display()))?;
    let mut last_collision = None;
    for _ in 0..8 {
        let suffix = random_hex8().context("failed to generate a temporary file suffix")?;
        let mut temp_name = OsString::from(".");
        temp_name.push(file_name);
        temp_name.push(format!(".hegn-update.{suffix}.tmp"));
        let temporary = parent.join(temp_name);
        let mut file = match OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
            .open(&temporary)
        {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                last_collision = Some(error);
                continue;
            }
            Err(error) => {
                return Err(error)
                    .with_context(|| format!("failed to create {}", temporary.display()));
            }
        };
        let result = (|| -> Result<()> {
            file.set_permissions(fs::Permissions::from_mode(0o600))
                .with_context(|| format!("failed to secure {}", temporary.display()))?;
            file.write_all(serialized.as_bytes())
                .with_context(|| format!("failed to write {}", temporary.display()))?;
            file.sync_all()
                .with_context(|| format!("failed to sync {}", temporary.display()))?;
            drop(file);
            fs::rename(&temporary, config_path)
                .with_context(|| format!("failed to replace {}", config_path.display()))?;
            Ok(())
        })();
        if let Err(error) = result {
            let _ = fs::remove_file(&temporary);
            return Err(error);
        }
        // Best-effort directory fsync makes the rename durable where supported.
        if let Ok(directory) = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC)
            .open(parent)
        {
            let _ = directory.sync_all();
        }
        return Ok(ConfigWriteOutcome {
            path: config_path.to_path_buf(),
            written: true,
            backup,
            config: plan.updated_config.clone(),
        });
    }
    let detail = last_collision
        .map(|error| error.to_string())
        .unwrap_or_else(|| "too many name collisions".to_string());
    bail!(
        "failed to create a unique temporary config file in {}: {detail}",
        parent.display()
    )
}

fn random_hex8() -> io::Result<String> {
    let mut bytes = [0u8; 4];
    let mut file = std::fs::File::open("/dev/urandom")?;
    file.read_exact(&mut bytes)?;
    Ok(hex::encode(bytes))
}

#[cfg(test)]
mod tests {
    use super::*;
    use hegn_config::pins::current_arch;

    const OLD_KERNEL_SHA: &str = "1111111111111111111111111111111111111111111111111111111111111111";
    const NEW_KERNEL_SHA: &str = "2222222222222222222222222222222222222222222222222222222222222222";
    const OLD_ROOTFS_SHA: &str = "3333333333333333333333333333333333333333333333333333333333333333";
    const NEW_ROOTFS_SHA: &str = "4444444444444444444444444444444444444444444444444444444444444444";
    const CUSTOM_SHA: &str = "5555555555555555555555555555555555555555555555555555555555555555";

    fn current_record() -> PinRecord {
        PinRecord {
            arch: current_arch(),
            kernel_version: "kernel-new",
            kernel_artifact: "vmlinux-new",
            kernel_url: "https://example.invalid/kernel-new",
            kernel_sha256: NEW_KERNEL_SHA,
            rootfs_version: "rootfs-new",
            rootfs_artifact: "rootfs-new.qcow2",
            rootfs_url: "https://example.invalid/rootfs-new.qcow2",
            rootfs_sha256: NEW_ROOTFS_SHA,
            rootfs_format: RootfsFormat::Qcow2,
        }
    }

    fn historical_record() -> PinRecord {
        PinRecord {
            arch: current_arch(),
            kernel_version: "kernel-old",
            kernel_artifact: "vmlinux-old",
            kernel_url: "https://example.invalid/kernel-old",
            kernel_sha256: OLD_KERNEL_SHA,
            rootfs_version: "rootfs-old",
            rootfs_artifact: "rootfs-old.raw",
            rootfs_url: "https://example.invalid/rootfs-old.raw",
            rootfs_sha256: OLD_ROOTFS_SHA,
            rootfs_format: RootfsFormat::Raw,
        }
    }

    fn apply_pins(config: &mut Config, record: &PinRecord) {
        config.kernel_url = record.kernel_url.to_string();
        config.kernel_sha256 = record.kernel_sha256.to_string();
        config.kernel_image = PathBuf::from("/tmp/placeholder-kernel");
        config.rootfs_url = record.rootfs_url.to_string();
        config.rootfs_sha256 = record.rootfs_sha256.to_string();
        config.rootfs_image = PathBuf::from("/tmp/placeholder-rootfs");
        config.rootfs_format = record.rootfs_format;
    }

    fn current_config(images_dir: &Path) -> (Config, PinRecord) {
        let current = current_record();
        let mut config = Config::default();
        apply_pins(&mut config, &current);
        config.kernel_image = images_dir.join(current.kernel_artifact);
        config.rootfs_image = images_dir.join(current.rootfs_artifact);
        (config, current)
    }

    fn outdated_config(images_dir: &Path, history: &[PinRecord]) -> Config {
        let record = &history[0];
        let mut config = Config::default();
        apply_pins(&mut config, record);
        config.kernel_image = images_dir.join(record.kernel_artifact);
        config.rootfs_image = images_dir.join(record.rootfs_artifact);
        config
    }

    fn item<'a>(plan: &'a ImageUpdatePlan, asset: &str) -> &'a ImagePinUpdate {
        plan.items
            .iter()
            .find(|item| item.asset == asset)
            .expect("planned item for asset")
    }

    #[test]
    fn current_pins_are_unchanged_without_targets() {
        let dir = tempfile::tempdir().unwrap();
        let images_dir = dir.path().join("images");
        let history = [historical_record()];
        let (config, current) = current_config(&images_dir);

        let plan = plan_with(&config, &current, &history, &images_dir);

        assert!(!plan.changed);
        assert_eq!(plan.items.len(), 2);
        for update in &plan.items {
            assert_eq!(update.state, PinState::Current);
            assert_eq!(update.target_url, None);
            assert_eq!(update.target_sha256, None);
            assert_eq!(update.target_path, None);
            assert_eq!(update.target_format, None);
        }
        let kernel = item(&plan, KERNEL_ASSET);
        assert_eq!(kernel.current_url, current.kernel_url);
        assert_eq!(kernel.current_sha256, current.kernel_sha256);
        assert_eq!(kernel.current_path, config.kernel_image);
        assert_eq!(plan.updated_config, config);
    }

    #[test]
    fn outdated_pins_follow_default_artifact_paths_and_format() {
        let dir = tempfile::tempdir().unwrap();
        let images_dir = dir.path().join("images");
        let current = current_record();
        let history = [historical_record()];
        let config = outdated_config(&images_dir, &history);

        let plan = plan_with(&config, &current, &history, &images_dir);

        assert!(plan.changed);
        let kernel = item(&plan, KERNEL_ASSET);
        assert_eq!(kernel.state, PinState::Outdated);
        assert_eq!(kernel.current_url, history[0].kernel_url);
        assert_eq!(kernel.current_sha256, history[0].kernel_sha256);
        assert_eq!(kernel.current_path, images_dir.join("vmlinux-old"));
        assert_eq!(kernel.target_url.as_deref(), Some(current.kernel_url));
        assert_eq!(kernel.target_sha256.as_deref(), Some(current.kernel_sha256));
        assert_eq!(kernel.target_path, Some(images_dir.join("vmlinux-new")));
        assert_eq!(kernel.target_format, None);

        let rootfs = item(&plan, ROOTFS_ASSET);
        assert_eq!(rootfs.state, PinState::Outdated);
        assert_eq!(rootfs.current_url, history[0].rootfs_url);
        assert_eq!(rootfs.current_sha256, history[0].rootfs_sha256);
        assert_eq!(rootfs.current_path, images_dir.join("rootfs-old.raw"));
        assert_eq!(rootfs.target_url.as_deref(), Some(current.rootfs_url));
        assert_eq!(rootfs.target_sha256.as_deref(), Some(current.rootfs_sha256));
        assert_eq!(
            rootfs.target_path,
            Some(images_dir.join("rootfs-new.qcow2"))
        );
        assert_eq!(rootfs.target_format, Some(RootfsFormat::Qcow2));

        assert_eq!(plan.updated_config.kernel_url, current.kernel_url);
        assert_eq!(plan.updated_config.kernel_sha256, current.kernel_sha256);
        assert_eq!(
            plan.updated_config.kernel_image,
            images_dir.join("vmlinux-new")
        );
        assert_eq!(plan.updated_config.rootfs_url, current.rootfs_url);
        assert_eq!(plan.updated_config.rootfs_sha256, current.rootfs_sha256);
        assert_eq!(
            plan.updated_config.rootfs_image,
            images_dir.join("rootfs-new.qcow2")
        );
        assert_eq!(plan.updated_config.rootfs_format, RootfsFormat::Qcow2);
    }

    #[test]
    fn outdated_pins_preserve_custom_image_paths() {
        let dir = tempfile::tempdir().unwrap();
        let images_dir = dir.path().join("images");
        let current = current_record();
        let history = [historical_record()];
        let mut config = outdated_config(&images_dir, &history);
        let custom_kernel = dir.path().join("custom/vmlinux");
        let custom_rootfs = dir.path().join("custom/rootfs.img");
        config.kernel_image = custom_kernel.clone();
        config.rootfs_image = custom_rootfs.clone();

        let plan = plan_with(&config, &current, &history, &images_dir);

        let kernel = item(&plan, KERNEL_ASSET);
        assert_eq!(kernel.state, PinState::Outdated);
        assert_eq!(kernel.target_path, Some(custom_kernel.clone()));
        let rootfs = item(&plan, ROOTFS_ASSET);
        assert_eq!(rootfs.state, PinState::Outdated);
        assert_eq!(rootfs.target_path, Some(custom_rootfs.clone()));
        assert_eq!(rootfs.target_format, Some(RootfsFormat::Qcow2));
        assert_eq!(plan.updated_config.kernel_image, custom_kernel);
        assert_eq!(plan.updated_config.rootfs_image, custom_rootfs);
        assert_eq!(plan.updated_config.kernel_url, current.kernel_url);
        assert_eq!(plan.updated_config.rootfs_url, current.rootfs_url);
    }

    #[test]
    fn customized_pins_are_left_untouched() {
        let dir = tempfile::tempdir().unwrap();
        let images_dir = dir.path().join("images");
        let current = current_record();
        let history = [historical_record()];
        let (mut config, _) = current_config(&images_dir);
        config.kernel_url = "https://example.invalid/custom-kernel".to_string();
        config.kernel_sha256 = CUSTOM_SHA.to_string();
        config.rootfs_url = "https://example.invalid/custom-rootfs".to_string();
        config.rootfs_sha256 = CUSTOM_SHA.to_string();

        let plan = plan_with(&config, &current, &history, &images_dir);

        assert!(!plan.changed);
        for update in &plan.items {
            assert_eq!(update.state, PinState::Customized);
            assert_eq!(update.target_url, None);
            assert_eq!(update.target_sha256, None);
            assert_eq!(update.target_path, None);
            assert_eq!(update.target_format, None);
        }
        assert_eq!(plan.updated_config, config);
    }

    #[test]
    fn mixed_plan_only_updates_outdated_rootfs() {
        let dir = tempfile::tempdir().unwrap();
        let images_dir = dir.path().join("images");
        let current = current_record();
        let history = [historical_record()];
        let mut config = outdated_config(&images_dir, &history);
        config.kernel_url = "https://example.invalid/custom-kernel".to_string();
        config.kernel_sha256 = CUSTOM_SHA.to_string();
        let custom_kernel_path = dir.path().join("custom/vmlinux");
        config.kernel_image = custom_kernel_path.clone();

        let plan = plan_with(&config, &current, &history, &images_dir);

        assert!(plan.changed);
        let kernel = item(&plan, KERNEL_ASSET);
        assert_eq!(kernel.state, PinState::Customized);
        assert_eq!(kernel.target_url, None);
        assert_eq!(kernel.target_sha256, None);
        assert_eq!(kernel.target_path, None);
        assert_eq!(kernel.target_format, None);

        let rootfs = item(&plan, ROOTFS_ASSET);
        assert_eq!(rootfs.state, PinState::Outdated);
        assert_eq!(rootfs.target_url.as_deref(), Some(current.rootfs_url));
        assert_eq!(
            rootfs.target_path,
            Some(images_dir.join("rootfs-new.qcow2"))
        );

        assert_eq!(plan.updated_config.kernel_url, config.kernel_url);
        assert_eq!(plan.updated_config.kernel_sha256, config.kernel_sha256);
        assert_eq!(plan.updated_config.kernel_image, custom_kernel_path);
        assert_eq!(plan.updated_config.rootfs_url, current.rootfs_url);
        assert_eq!(plan.updated_config.rootfs_sha256, current.rootfs_sha256);
        assert_eq!(
            plan.updated_config.rootfs_image,
            images_dir.join("rootfs-new.qcow2")
        );
        assert_eq!(plan.updated_config.rootfs_format, RootfsFormat::Qcow2);
    }

    #[test]
    fn history_entries_for_other_architectures_do_not_match() {
        let dir = tempfile::tempdir().unwrap();
        let images_dir = dir.path().join("images");
        let current = current_record();
        let mut foreign = historical_record();
        foreign.arch = "foreign-arch";
        let history = [foreign];
        let config = outdated_config(&images_dir, &history);

        let plan = plan_with(&config, &current, &history, &images_dir);

        assert!(!plan.changed);
        assert_eq!(item(&plan, KERNEL_ASSET).state, PinState::Customized);
        assert_eq!(item(&plan, ROOTFS_ASSET).state, PinState::Customized);
        assert_eq!(plan.updated_config, config);
    }

    #[test]
    fn pin_state_serializes_lowercase() {
        for (state, wire) in [
            (PinState::Current, "\"current\""),
            (PinState::Outdated, "\"outdated\""),
            (PinState::Customized, "\"customized\""),
        ] {
            assert_eq!(serde_json::to_string(&state).unwrap(), wire);
            let parsed: PinState = serde_json::from_str(wire).unwrap();
            assert_eq!(parsed, state);
        }
    }

    fn current_plan(images_dir: &Path) -> ImageUpdatePlan {
        let history = [historical_record()];
        let (config, current) = current_config(images_dir);
        plan_with(&config, &current, &history, images_dir)
    }

    fn outdated_plan(images_dir: &Path) -> ImageUpdatePlan {
        let current = current_record();
        let history = [historical_record()];
        let config = outdated_config(images_dir, &history);
        plan_with(&config, &current, &history, images_dir)
    }

    #[test]
    fn write_plan_leaves_unchanged_config_untouched() {
        let dir = tempfile::tempdir().unwrap();
        let images_dir = dir.path().join("images");
        let plan = current_plan(&images_dir);
        let config_path = dir.path().join("hegn/config.toml");

        let outcome = write_plan(&plan, &config_path).unwrap();
        assert!(!outcome.written);
        assert_eq!(outcome.backup, None);
        assert_eq!(outcome.path, config_path);
        assert_eq!(outcome.config, plan.updated_config);
        assert!(!config_path.exists());
        assert!(!config_path.parent().unwrap().exists());

        fs::create_dir_all(config_path.parent().unwrap()).unwrap();
        fs::write(&config_path, b"original bytes").unwrap();
        let outcome = write_plan(&plan, &config_path).unwrap();
        assert!(!outcome.written);
        assert_eq!(outcome.backup, None);
        assert_eq!(fs::read(&config_path).unwrap(), b"original bytes");
        assert_eq!(
            fs::read_dir(config_path.parent().unwrap()).unwrap().count(),
            1
        );
    }

    #[test]
    fn write_plan_backs_up_existing_config_and_writes_updated_toml() {
        let dir = tempfile::tempdir().unwrap();
        let images_dir = dir.path().join("images");
        let plan = outdated_plan(&images_dir);
        let config_path = dir.path().join("hegn/config.toml");
        fs::create_dir_all(config_path.parent().unwrap()).unwrap();
        let original = b"# old config\nkernel_url = \"old\"\n";
        fs::write(&config_path, original).unwrap();

        let outcome = write_plan(&plan, &config_path).unwrap();

        assert!(outcome.written);
        assert_eq!(outcome.path, config_path);
        assert_eq!(outcome.config, plan.updated_config);
        let backup = outcome.backup.expect("backup path");
        let backup_name = backup.file_name().unwrap().to_string_lossy();
        assert!(backup_name.starts_with("config.toml.bak-"), "{backup_name}");
        assert_eq!(backup.parent(), config_path.parent());
        assert_eq!(fs::read(&backup).unwrap(), original);
        assert_eq!(
            fs::metadata(&backup).unwrap().permissions().mode() & 0o777,
            0o600
        );

        let written = fs::read_to_string(&config_path).unwrap();
        let parsed: Config = toml::from_str(&written).unwrap();
        assert_eq!(parsed, plan.updated_config);
        let current = current_record();
        assert_eq!(parsed.kernel_url, current.kernel_url);
        assert_eq!(parsed.kernel_sha256, current.kernel_sha256);
        assert_eq!(parsed.rootfs_url, current.rootfs_url);
        assert_eq!(parsed.rootfs_sha256, current.rootfs_sha256);
        assert_eq!(parsed.rootfs_format, RootfsFormat::Qcow2);
        assert_eq!(
            fs::metadata(&config_path).unwrap().permissions().mode() & 0o777,
            0o600
        );

        let leftovers: Vec<_> = fs::read_dir(config_path.parent().unwrap())
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|name| name.contains("hegn-update"))
            .collect();
        assert!(leftovers.is_empty(), "{leftovers:?}");
    }

    #[test]
    fn write_plan_creates_missing_config_without_backup() {
        let dir = tempfile::tempdir().unwrap();
        let images_dir = dir.path().join("images");
        let plan = outdated_plan(&images_dir);
        let config_path = dir.path().join("fresh/hegn/config.toml");

        let outcome = write_plan(&plan, &config_path).unwrap();

        assert!(outcome.written);
        assert_eq!(outcome.backup, None);
        assert_eq!(outcome.path, config_path);
        let parsed: Config = toml::from_str(&fs::read_to_string(&config_path).unwrap()).unwrap();
        assert_eq!(parsed, plan.updated_config);
        assert_eq!(
            fs::metadata(config_path.parent().unwrap())
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o700
        );
        assert_eq!(
            fs::metadata(&config_path).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }

    #[test]
    fn write_plan_refuses_symlinked_config() {
        let dir = tempfile::tempdir().unwrap();
        let images_dir = dir.path().join("images");
        let plan = outdated_plan(&images_dir);
        let target = dir.path().join("real-config.toml");
        fs::write(&target, b"target original").unwrap();
        let config_path = dir.path().join("config.toml");
        std::os::unix::fs::symlink(&target, &config_path).unwrap();

        let error = write_plan(&plan, &config_path).unwrap_err();

        assert!(
            format!("{error:#}").contains("refusing symlinked config"),
            "{error:#}"
        );
        assert_eq!(fs::read(&target).unwrap(), b"target original");
        assert!(
            fs::symlink_metadata(&config_path)
                .unwrap()
                .file_type()
                .is_symlink()
        );
        let backups: Vec<_> = fs::read_dir(dir.path())
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|name| name.contains(".bak-"))
            .collect();
        assert!(backups.is_empty(), "{backups:?}");

        let dangling_target = dir.path().join("missing.toml");
        let dangling = dir.path().join("dangling.toml");
        std::os::unix::fs::symlink(&dangling_target, &dangling).unwrap();
        let error = write_plan(&plan, &dangling).unwrap_err();
        assert!(
            format!("{error:#}").contains("refusing symlinked config"),
            "{error:#}"
        );
        assert!(!dangling_target.exists());
    }

    #[test]
    fn write_plan_rejects_an_oversized_config_before_backup_or_write() {
        let dir = tempfile::tempdir().unwrap();
        let images_dir = dir.path().join("images");
        let plan = outdated_plan(&images_dir);
        let config_path = dir.path().join("hegn/config.toml");
        fs::create_dir_all(config_path.parent().unwrap()).unwrap();
        fs::write(&config_path, vec![b' '; MAX_CONFIG_BYTES as usize + 1]).unwrap();

        let error = write_plan(&plan, &config_path).unwrap_err();
        let text = format!("{error:#}");
        assert!(text.contains("exceeds maximum size"), "{text}");
        assert_eq!(
            fs::read_dir(config_path.parent().unwrap()).unwrap().count(),
            1,
            "no backup or temp file may be created"
        );
    }

    #[test]
    fn write_plan_uses_random_temp_names_and_ignores_stale_pid_files() {
        let dir = tempfile::tempdir().unwrap();
        let images_dir = dir.path().join("images");
        let plan = outdated_plan(&images_dir);
        let config_path = dir.path().join("hegn/config.toml");
        fs::create_dir_all(config_path.parent().unwrap()).unwrap();
        fs::write(&config_path, b"old = true\n").unwrap();
        let stale = config_path.parent().unwrap().join(format!(
            ".config.toml.hegn-update.{}.tmp",
            std::process::id()
        ));
        fs::write(&stale, b"stale").unwrap();

        let outcome = write_plan(&plan, &config_path).unwrap();
        assert!(outcome.written);
        assert_eq!(fs::read(&stale).unwrap(), b"stale");
        let stale_name = stale.file_name().unwrap().to_string_lossy().into_owned();
        let leftovers: Vec<_> = fs::read_dir(config_path.parent().unwrap())
            .unwrap()
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .filter(|name| name.contains("hegn-update") && *name != stale_name)
            .collect();
        assert!(leftovers.is_empty(), "{leftovers:?}");

        let first = random_hex8().unwrap();
        let second = random_hex8().unwrap();
        assert_eq!(first.len(), 8);
        assert_eq!(second.len(), 8);
        assert_ne!(first, second);
    }

    #[test]
    fn backup_names_append_a_counter_on_collision() {
        let dir = tempfile::tempdir().unwrap();
        let config_path = dir.path().join("config.toml");
        let stamp = "20261229-120000";

        let first = write_backup(&config_path, b"first", stamp).unwrap();
        let second = write_backup(&config_path, b"second", stamp).unwrap();

        assert_eq!(first, dir.path().join("config.toml.bak-20261229-120000"));
        assert_eq!(second, dir.path().join("config.toml.bak-20261229-120000-1"));
        assert_eq!(fs::read(&first).unwrap(), b"first");
        assert_eq!(fs::read(&second).unwrap(), b"second");
        assert_eq!(
            fs::metadata(&first).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert_eq!(
            fs::metadata(&second).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }
}
