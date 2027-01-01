//! User configuration: schema, defaults, environment overrides, validation and
//! XDG paths.
//!
//! Validation lives in [`validate`], path helpers in [`paths`], environment
//! overrides in [`env`], value types in [`types`] and external-tool discovery
//! in [`tools`]. Public items are re-exported here. The interactive settings
//! editor lives in the `hegn-tui-app` crate.

pub mod constants;
pub mod launch;
pub mod pins;
pub mod presets;
pub mod updates;
pub mod validate;
pub mod vm;

mod defaults;
mod deprecated;
mod env;
mod paths;
mod tools;
mod types;

pub use self::constants::{
    CONTROL_TAP_POOL, DEFAULT_GUEST_PROJECTS_BASE, PROFILE_SHARE_TAG, TAP_POOL,
};
pub use self::defaults::DEFAULT_AGENTS_MD;
pub use self::deprecated::deprecated_keys;
pub use self::presets::{PRESETS, ToolchainPreset};
pub use self::tools::resolve_qemu_img;
pub use self::tools::{
    CLOUD_HYPERVISOR_FALLBACKS, CLOUD_HYPERVISOR_STATIC, QEMU_IMG_FALLBACKS, VIRTIOFSD_FALLBACKS,
};
pub use self::types::harness_serde;
pub use self::types::{
    BackendKind, FileManagerMode, Harness, LocalEndpoint, NetworkMode, QuitAction, RootfsFormat,
    SecurityMode, Shell, VirtiofsSandbox,
};
pub use self::updates::{BackupMode, EffectiveUpdates, UpdateConfig, UpdateMode, VmUpdates};
pub use self::validate::{
    safe_mount, safe_package_name, safe_profile_name, safe_token, validate_file_manager,
    validate_local_endpoints, validate_project_name,
};

use std::fs;
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

use crate::launch::LaunchConfig;

use self::tools::{alternate_cloud_hypervisor_name, resolve_binary};

/// Old v1 default for the deprecated `guest_mount` key. It is only a migration
/// marker: `/workspace` has no special meaning in the current schema.
const LEGACY_WORKSPACE_GUEST_BASE: &str = "/workspace";

/// One warning replacing both the generic deprecation notice and the silent
/// rewrite of the legacy `guest_mount = "/workspace"` default.
const GUEST_MOUNT_MIGRATION_WARNING: &str = r#"warning: legacy guest_mount = "/workspace" was the old default; using the modern guest_projects_base = "/projects" instead. Set guest_projects_base explicitly to silence this warning."#;

/// User configuration, loaded from `~/.config/hegn/config.toml`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    /// Directory scanned by the project picker.
    pub projects_root: PathBuf,
    /// State (recent sessions, sockets, runtime files). Defaults to
    /// `~/.local/state/hegn`.
    pub state_dir: PathBuf,
    /// Snapshot metadata and memory files. Defaults to `~/.local/share/hegn/snapshots`.
    pub snapshots_dir: PathBuf,
    /// Per-VM configuration, runtime and cloned workspaces.
    /// Defaults to `~/.local/share/hegn/vms`.
    #[serde(alias = "instances_dir", alias = "sandboxes_dir")]
    pub vms_dir: PathBuf,
    /// Directory containing project templates (`agents.md`, language skeletons).
    pub templates_dir: PathBuf,
    /// Directory containing per-harness profile templates
    /// (`opencode.toml`, `claude-code.toml`, …). Profiles may contain API keys,
    /// so the directory is private.
    pub profiles_dir: PathBuf,
    pub cloud_hypervisor_bin: PathBuf,
    pub virtiofsd_bin: PathBuf,
    pub kernel_image: PathBuf,
    pub rootfs_image: PathBuf,
    /// Raw or qcow2. Cloud Hypervisor's official test rootfs is qcow2.
    pub rootfs_format: RootfsFormat,
    /// Guest root device, e.g. `/dev/vda` for a whole-disk ext4 image or
    /// `/dev/vda1` for a partitioned cloud image.
    pub root_device: String,
    /// Attach the generated NoCloud seed so official cloud images auto-login
    /// on the serial console. Ignored by images without cloud-init.
    pub cloud_init: bool,
    /// Opt-in guest credential hardening. When enabled, the serial console
    /// auto-logs in as the unprivileged `hegn` user and `sudo` requires a
    /// password instead of the default passwordless root console.
    pub guest_credential_hardening: bool,
    /// Upstream kernel URL and pinned SHA-256 used by `hegn images download`.
    pub kernel_url: String,
    pub kernel_sha256: String,
    /// Upstream root filesystem URL and pinned SHA-256.
    pub rootfs_url: String,
    pub rootfs_sha256: String,
    /// vCPUs assigned to a MicroVM.
    pub vcpus: u8,
    /// Guest memory in MiB.
    pub memory_mib: u32,
    /// Hard ceiling for per-VM root filesystem growth, in GiB. Sparse
    /// images only consume host space when the guest writes, but a runaway
    /// guest must not be able to fill the host filesystem.
    pub max_rootfs_gib: u32,
    /// Warn in `hegn doctor` when the filesystem holding the VMs is
    /// fuller than this percentage.
    pub disk_usage_warn_percent: u8,
    /// Prefix for the per-project virtio-fs tags. Each exported project gets
    /// `<share_tag_prefix>-<index>`, so the prefix must leave room for the
    /// suffix within the 36-byte virtio-fs tag limit.
    #[serde(alias = "shared_tag")]
    pub share_tag_prefix: String,
    /// Guest directory below which project shares are mounted.
    #[serde(alias = "guest_mount")]
    pub guest_projects_base: String,
    /// Hard ceiling for exported projects per VM. Each member is one
    /// virtio-fs device and one `virtiofsd` process.
    pub max_projects_per_vm: u32,
    pub virtiofs_sandbox: VirtiofsSandbox,
    pub backend: BackendKind,
    /// Optional harness launched when a project is opened. `None` means no
    /// coding agent is installed or launched.
    #[serde(default, with = "harness_serde")]
    pub harness: Option<Harness>,
    /// Default login shell for new VMs and the shell whose dotfile is synced
    /// from `shell_dir`.
    pub shell: Shell,
    /// Directory holding the host shell dotfiles (`bashrc`, `zshrc`,
    /// `config.fish`). Defaults to `~/.config/hegn/shell`.
    pub shell_dir: PathBuf,
    /// File manager used to open a VM's mounted filesystem. `"auto"` (the
    /// default) means `xdg-open`; any other value is a program name plus
    /// optional arguments, analogous to `$EDITOR`.
    pub file_manager: String,
    /// How the configured file manager is launched (`auto` detects terminal
    /// file managers from the command).
    pub file_manager_mode: FileManagerMode,
    /// Commands and terminal integrations launched after a VM starts.
    pub launch: LaunchConfig,
    /// Guest networking policy. `guarded` is an allow-listed TAP device;
    /// `off` removes the NIC entirely.
    pub network: NetworkMode,
    /// Host-loopback TCP services exposed to the guest (local LLM servers).
    pub local_endpoints: Vec<LocalEndpoint>,
    /// Extra packages installed while creating a VM template.
    pub extra_packages: Vec<String>,
    /// Opt-in: create and check out `agent/hegn-session-<timestamp>` when
    /// `hegn open` attaches, isolating agent work from your current branch.
    /// Off by default; `--no-branch` still forces it off for one run.
    pub auto_branch: bool,
    /// Keep a rolling automatic snapshot of a running VM so it can be resumed
    /// instead of cold booted.
    pub periodic_snapshots: bool,
    /// Seconds between automatic snapshots. Must be at least 30.
    pub snapshot_interval_secs: u64,
    /// Number of automatic snapshots kept per VM. Older ones are pruned.
    pub snapshot_keep: u32,
    /// Restore the newest automatic snapshot when starting a VM instead
    /// of cold booting it.
    pub auto_resume: bool,
    /// Opt-in: suspend a VM that has been idle for `idle_timeout_secs` and
    /// keep a restore checkpoint. Off by default.
    pub suspend_on_idle: bool,
    /// Seconds without guest activity before an idle VM is suspended.
    /// Must be between 300 and 86400.
    pub idle_timeout_secs: u64,
    /// Host-reported guest CPU percentage at or below which a VM counts as
    /// idle. Must be between 1 and 99.
    pub idle_cpu_percent: u8,
    /// What the TUI does when the user quits.
    pub quit_action: QuitAction,
    pub security: SecurityMode,
    /// Automatic guest update policy.
    pub updates: UpdateConfig,
}

impl Config {
    /// Load configuration, falling back to defaults when no file exists.
    ///
    /// Selected environment variables override the file so `hegn` can be
    /// exercised in CI without touching the user's real directories:
    /// `HEGN_PROJECTS_ROOT`, `HEGN_STATE_DIR`, `HEGN_SNAPSHOTS_DIR`,
    /// `HEGN_VMS_DIR` (with the deprecated `HEGN_INSTANCES_DIR` fallback),
    /// `HEGN_TEMPLATES_DIR`, `HEGN_PROFILES_DIR`, `HEGN_SHELL_DIR`,
    /// `HEGN_CLOUD_HYPERVISOR_BIN`, `HEGN_VIRTIOFSD_BIN`,
    /// `HEGN_KERNEL_IMAGE`, `HEGN_ROOTFS_IMAGE` and `HEGN_FILE_MANAGER`.
    ///
    /// Deprecated keys (`instances_dir`, `shared_tag`, `guest_mount`) still
    /// parse, but each one used in the file prints a warning to stderr. The
    /// legacy `guest_mount = "/workspace"` default is rewritten to the modern
    /// `/projects` base with one specific warning instead of the generic
    /// deprecation one.
    pub fn load() -> Result<Self> {
        let path = Self::config_path();
        let mut config = if path.exists() {
            let raw = fs::read_to_string(&path)
                .with_context(|| format!("failed to read config {}", path.display()))?;
            let (config, migrated) = Self::parse_with_migration(&path, &raw)?;
            Self::warn_deprecated_keys(&raw, migrated);
            config
        } else {
            Self::default()
        };
        config.apply_env_overrides();
        // `config.toml` documents `~/...` defaults, and an environment override
        // may use the same shorthand. Expand before validating absoluteness so
        // `~/Projects` keeps working instead of resolving against the cwd.
        config.expand_paths();
        config.validate()?;
        Ok(config)
    }

    /// Parse a configuration file without applying environment overrides.
    ///
    /// Like [`Self::load`], a migrated `guest_mount` and other deprecated keys
    /// are reported on stderr.
    pub fn load_from(path: &Path) -> Result<Self> {
        let raw = fs::read_to_string(path)
            .with_context(|| format!("failed to read config {}", path.display()))?;
        let (mut config, migrated) = Self::parse_with_migration(path, &raw)?;
        Self::warn_deprecated_keys(&raw, migrated);
        config.expand_paths();
        Ok(config)
    }

    /// Report deprecated keys once per load, skipping the migrated
    /// `guest_mount` because the migration warning covers it.
    fn warn_deprecated_keys(raw: &str, migrated: bool) {
        for key in deprecated_keys(raw) {
            if migrated && key == "guest_mount" {
                continue;
            }
            let replacement = self::deprecated::replacement(key);
            eprintln!("warning: config key `{key}` is deprecated; use `{replacement}` instead");
        }
        if migrated {
            eprintln!("{GUEST_MOUNT_MIGRATION_WARNING}");
        }
    }

    /// Parse `raw` and migrate the legacy `guest_mount = "/workspace"` value.
    ///
    /// Older hegn versions used `/workspace` as the default projects base. A
    /// file that still says `guest_mount = "/workspace"` therefore means that
    /// old default, not a deliberate base choice, and is rewritten to the
    /// modern `/projects` base. Any other value, and an explicit
    /// `guest_projects_base`, is kept exactly as written.
    fn parse_with_migration(path: &Path, raw: &str) -> Result<(Self, bool)> {
        let mut config: Self = toml::from_str(raw)
            .with_context(|| format!("failed to parse config {}", path.display()))?;
        let migrated = config.guest_projects_base == LEGACY_WORKSPACE_GUEST_BASE
            && deprecated_keys(raw).contains(&"guest_mount");
        if migrated {
            config.guest_projects_base = crate::DEFAULT_GUEST_PROJECTS_BASE.to_string();
        }
        Ok((config, migrated))
    }

    /// Create runtime and config directories. Safe to call repeatedly.
    pub fn ensure_dirs(&self) -> Result<()> {
        // Every directory below is created or written into by hegn. A planted
        // symlink would redirect that work (and the guest-visible state) to an
        // arbitrary location, so refuse the link itself instead of following it.
        for (name, dir) in [
            ("state_dir", &self.state_dir),
            ("snapshots_dir", &self.snapshots_dir),
            ("vms_dir", &self.vms_dir),
            ("profiles_dir", &self.profiles_dir),
            ("shell_dir", &self.shell_dir),
            ("templates_dir", &self.templates_dir),
            ("projects_root", &self.projects_root),
        ] {
            refuse_symlinked(name, dir)?;
        }
        for dir in [
            &self.state_dir,
            &self.snapshots_dir,
            &self.vms_dir,
            &self.profiles_dir,
            &self.shell_dir,
        ] {
            fs::create_dir_all(dir)
                .with_context(|| format!("failed to create {}", dir.display()))?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                fs::set_permissions(dir, fs::Permissions::from_mode(0o700))
                    .with_context(|| format!("failed to secure {}", dir.display()))?;
            }
        }
        for dir in [&self.templates_dir, &self.projects_root] {
            fs::create_dir_all(dir)
                .with_context(|| format!("failed to create {}", dir.display()))?;
        }
        // Logs may contain secrets printed by an agent; never rely on the
        // process umask for this directory. The log store tightens the same
        // directory again when it opens; sharing the primitive keeps `config`
        // free of session dependencies.
        hegn_shared::fs::create_private_dir(&self.logs_dir())
            .with_context(|| format!("failed to create {}", self.logs_dir().display()))?;
        Ok(())
    }

    /// Write a commented default configuration if none exists yet.
    pub fn write_default_if_missing(&self) -> Result<bool> {
        self.write_default_to(&Self::config_path())
    }

    /// [`Self::write_default_if_missing`] for an explicit path.
    ///
    /// `Path::exists` follows symbolic links, so a dangling link would look
    /// absent and a plain `fs::write` would create the link target. The link
    /// itself is inspected first and the file is then created with
    /// `create_new`/`O_NOFOLLOW`, so a config can never be written through a
    /// symlink planted in the config directory. An existing file is left alone
    /// and reported as "not written".
    fn write_default_to(&self, path: &Path) -> Result<bool> {
        match fs::symlink_metadata(path) {
            Ok(metadata) if metadata.file_type().is_symlink() => {
                bail!(
                    "refusing to write config through symlinked {}",
                    path.display()
                );
            }
            Ok(_) => return Ok(false),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(error).with_context(|| format!("failed to inspect {}", path.display()));
            }
        }
        if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
            hegn_shared::fs::create_private_dir_if_missing(parent)
                .with_context(|| format!("failed to create {}", parent.display()))?;
        }
        let toml = toml::to_string_pretty(self)?;
        let header = "# hegn configuration\n# Docs: https://github.com/Henriklmao/hegn\n\n";
        let mut file = match fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
            .open(path)
        {
            Ok(file) => file,
            // A concurrent writer (or a link that appeared after the check
            // above) already created the entry: never clobber it.
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => return Ok(false),
            Err(error) => {
                return Err(error).with_context(|| format!("failed to write {}", path.display()));
            }
        };
        file.write_all(format!("{header}{toml}").as_bytes())
            .with_context(|| format!("failed to write {}", path.display()))?;
        file.sync_all()?;
        Ok(true)
    }

    /// Persist this configuration to `path`, replacing an existing file.
    ///
    /// The interactive settings editor (`Space`, then "Settings") uses this. The file is
    /// rewritten from the schema, so hand-written comments are not preserved;
    /// use the "Edit file" action for comment-preserving edits. Writes are
    /// atomic: a sibling temporary file is fsynced and renamed into place with
    /// private permissions, so a crash can never leave a half-written config.
    pub fn save_to(&self, path: &Path) -> Result<()> {
        self.validate()?;
        if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
            hegn_shared::fs::create_private_dir_if_missing(parent)
                .with_context(|| format!("failed to create {}", parent.display()))?;
        }
        let raw = toml::to_string_pretty(self)?;
        let tmp = path.with_extension(format!("tmp-{}", std::process::id()));
        let _ = fs::remove_file(&tmp);
        let result = (|| -> Result<()> {
            let mut file = fs::OpenOptions::new()
                .create_new(true)
                .write(true)
                .mode(0o600)
                .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
                .open(&tmp)
                .with_context(|| format!("failed to create {}", tmp.display()))?;
            file.write_all(raw.as_bytes())
                .with_context(|| format!("failed to write {}", tmp.display()))?;
            file.sync_all()?;
            fs::rename(&tmp, path)
                .with_context(|| format!("failed to replace {}", path.display()))?;
            Ok(())
        })();
        if result.is_err() {
            let _ = fs::remove_file(&tmp);
        }
        result
    }

    /// Locate the `virtiofsd` executable.
    ///
    /// An explicitly configured `virtiofsd_bin` is used as-is. A bare
    /// `virtiofsd` is resolved through `PATH` and then through
    /// [`VIRTIOFSD_FALLBACKS`], because Arch, Fedora and Debian install it
    /// outside `PATH`. Returns `None` when no candidate exists.
    pub fn resolved_virtiofsd(&self) -> Option<PathBuf> {
        resolve_binary(&self.virtiofsd_bin, VIRTIOFSD_FALLBACKS)
    }

    /// Locate the Cloud Hypervisor executable.
    ///
    /// Besides the configured name/path this accepts the static binary shipped
    /// by AUR's `cloud-hypervisor-bin` package, which does not install a
    /// `cloud-hypervisor` symlink. An explicit path is still used verbatim.
    pub fn resolved_cloud_hypervisor(&self) -> Option<PathBuf> {
        if let Some(found) = resolve_binary(&self.cloud_hypervisor_bin, CLOUD_HYPERVISOR_FALLBACKS)
        {
            return Some(found);
        }
        if self.cloud_hypervisor_bin.components().count() > 1 {
            // An explicit path can still point at the non-static name while
            // the package installed only the static sibling.
            let file_name = self.cloud_hypervisor_bin.file_name()?;
            let alternate = alternate_cloud_hypervisor_name(Path::new(file_name))?;
            let sibling = self.cloud_hypervisor_bin.with_file_name(alternate);
            return sibling.is_file().then_some(sibling);
        }
        let alternate = alternate_cloud_hypervisor_name(&self.cloud_hypervisor_bin)?;
        resolve_binary(Path::new(alternate), CLOUD_HYPERVISOR_FALLBACKS)
    }

    /// Locate the `qemu-img` executable used as a qcow2 growth fallback.
    ///
    /// `qemu-img` is not configurable. A bare `qemu-img` is resolved through
    /// `PATH` and then the common install locations, matching the other VM
    /// tools, and only real files are accepted.
    pub fn resolved_qemu_img(&self) -> Option<PathBuf> {
        resolve_qemu_img()
    }

    /// The binary used for process matching and termination.
    ///
    /// Falls back to the configured path when discovery fails, so a VM started
    /// before the binary disappeared can still be identified and stopped.
    pub fn vm_binary(&self) -> PathBuf {
        self.resolved_cloud_hypervisor()
            .unwrap_or_else(|| self.cloud_hypervisor_bin.clone())
    }

    /// Static assets are only usable when both images are real files.
    ///
    /// Symlinks are rejected: a swapped link could make hegn boot an arbitrary
    /// host file as the guest kernel or root filesystem.
    pub fn vm_assets_ready(&self) -> bool {
        hegn_shared::fs::is_regular_file(&self.kernel_image)
            && hegn_shared::fs::is_regular_file(&self.rootfs_image)
    }

    /// The backend actually used for work. hegn never falls back to a host
    /// process, so this is always Cloud Hypervisor.
    pub fn effective_backend(&self) -> BackendKind {
        BackendKind::CloudHypervisor
    }

    /// Resolve the file manager command and whether it needs the terminal.
    ///
    /// `"auto"` (the default) opens the directory with `xdg-open`. Any other
    /// command is split on ASCII whitespace when launched; with
    /// [`FileManagerMode::Auto`] its first token's basename is checked against
    /// known terminal file managers. An explicit `gui` or `tui` mode overrides
    /// that detection. Leading/trailing whitespace is ignored.
    pub fn resolve_file_manager(&self) -> (String, bool) {
        let raw = self.file_manager.trim();
        let command = if raw.is_empty() { "auto" } else { raw };
        let is_alias = command.eq_ignore_ascii_case("auto");
        let resolved = if is_alias { "xdg-open" } else { command };
        match self.file_manager_mode {
            FileManagerMode::Auto => {
                if is_alias {
                    return (resolved.to_string(), false);
                }
                let is_tui = first_token_basename(command).is_some_and(|name| {
                    TUI_FILE_MANAGERS
                        .iter()
                        .any(|tui| name.eq_ignore_ascii_case(tui))
                });
                (resolved.to_string(), is_tui)
            }
            FileManagerMode::Gui => (resolved.to_string(), false),
            FileManagerMode::Tui => (resolved.to_string(), true),
        }
    }

    /// Assert that the VM assets required to do any work are present.
    pub fn require_vm_assets(&self) -> Result<()> {
        if !self.vm_assets_ready() {
            bail!(
                "missing VM assets: {} and/or {} do not exist; \
                 run `hegn doctor` and configure kernel_image/rootfs_image",
                self.kernel_image.display(),
                self.rootfs_image.display()
            );
        }
        Ok(())
    }
}

/// Terminal file managers that take over the terminal when launched.
const TUI_FILE_MANAGERS: &[&str] = &[
    "yazi",
    "ranger",
    "lf",
    "mc",
    "nnn",
    "vifm",
    "broot",
    "superfile",
    "joshuto",
];

/// Basename of the first whitespace-separated token of a command line.
fn first_token_basename(command: &str) -> Option<&str> {
    let token = command.split_ascii_whitespace().next()?;
    Path::new(token)
        .file_name()
        .and_then(|name| name.to_str())
        .or(Some(token))
}

/// Refuse a directory that is itself a symbolic link.
///
/// `symlink_metadata` describes the link, not its target, so a directory that
/// merely *contains* a symlink is still accepted. The setting name is part of
/// the message so a rejected path can be fixed in `config.toml`.
fn refuse_symlinked(name: &str, dir: &Path) -> Result<()> {
    if let Ok(metadata) = fs::symlink_metadata(dir)
        && metadata.file_type().is_symlink()
    {
        bail!("refusing symlinked {name} {}", dir.display());
    }
    Ok(())
}

#[cfg(test)]
#[allow(clippy::field_reassign_with_default)]
mod tests {
    use super::*;
    use std::io::Write;

    fn temp_config(contents: &str) -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        fs::write(&path, contents).unwrap();
        (dir, path)
    }

    #[test]
    fn parses_partial_config_and_fills_defaults() {
        let (_dir, path) = temp_config(
            r#"
vcpus = 4
memory_mib = 4096
harness = "opencode"
backend = "cloud-hypervisor"
rootfs_format = "raw"
root_device = "/dev/vda"
"#,
        );
        let config = Config::load_from(&path).unwrap();
        config.validate().unwrap();
        assert_eq!(config.vcpus, 4);
        assert_eq!(config.memory_mib, 4096);
        assert_eq!(config.harness, Some(Harness::Opencode));
        assert_eq!(config.backend, BackendKind::CloudHypervisor);
        assert_eq!(config.rootfs_format, RootfsFormat::Raw);
        assert_eq!(config.root_device, "/dev/vda");
        assert_eq!(config.projects_root, Config::default().projects_root);
    }

    #[test]
    fn legacy_shell_and_none_harness_values_load_as_none() {
        for raw in [
            "harness = \"shell\"\n",
            "harness = \"none\"\n",
            "harness = \"\"\n",
            "vcpus = 4\n",
        ] {
            let (_dir, path) = temp_config(raw);
            let config = Config::load_from(&path).unwrap();
            assert_eq!(config.harness, None, "{raw:?}");
            config.validate().unwrap();
        }
    }

    #[test]
    fn harness_serializes_none_and_named_agents() {
        let mut config = Config::default();
        let raw = toml::to_string_pretty(&config).unwrap();
        assert!(raw.contains("harness = \"none\""), "{raw}");
        assert!(raw.contains("shell = \"bash\""), "{raw}");
        assert!(raw.contains("shell_dir = "), "{raw}");

        config.harness = Some(Harness::Codex);
        let raw = toml::to_string_pretty(&config).unwrap();
        assert!(raw.contains("harness = \"codex\""), "{raw}");
        let parsed: Config = toml::from_str(&raw).unwrap();
        assert_eq!(parsed.harness, Some(Harness::Codex));
        assert_eq!(parsed, config);
    }

    #[test]
    fn old_config_without_shell_fields_uses_bash_and_default_shell_dir() {
        let (_dir, path) = temp_config("vcpus = 4\n");
        let config = Config::load_from(&path).unwrap();
        assert_eq!(config.shell, Shell::Bash);
        assert_eq!(config.shell_dir, Config::default().shell_dir);
        assert!(config.shell_dir.ends_with("hegn/shell"));
        config.validate().unwrap();
    }

    #[test]
    fn shell_and_shell_dir_parse_from_toml() {
        let (_dir, path) = temp_config(
            "shell = \"fish\"\nshell_dir = \"/data/hegn/shell\"\nharness = \"claude-code\"\n",
        );
        let config = Config::load_from(&path).unwrap();
        assert_eq!(config.shell, Shell::Fish);
        assert_eq!(config.shell_dir, PathBuf::from("/data/hegn/shell"));
        assert_eq!(config.harness, Some(Harness::ClaudeCode));
        config.validate().unwrap();
    }

    #[test]
    fn idle_suspend_and_quit_settings_parse_from_toml() {
        let (_dir, path) = temp_config(
            r#"
suspend_on_idle = true
idle_timeout_secs = 1800
idle_cpu_percent = 12
quit_action = "suspend"
"#,
        );
        let config = Config::load_from(&path).unwrap();
        config.validate().unwrap();
        assert!(config.suspend_on_idle);
        assert_eq!(config.idle_timeout_secs, 1800);
        assert_eq!(config.idle_cpu_percent, 12);
        assert_eq!(config.quit_action, QuitAction::Suspend);
    }

    #[test]
    fn config_without_idle_keys_keeps_the_defaults() {
        let (_dir, path) = temp_config("vcpus = 4\n");
        let config = Config::load_from(&path).unwrap();
        config.validate().unwrap();
        assert!(!config.suspend_on_idle);
        assert_eq!(config.idle_timeout_secs, 900);
        assert_eq!(config.idle_cpu_percent, 5);
        assert_eq!(config.quit_action, QuitAction::Ask);
    }

    #[test]
    fn rejects_unknown_keys() {
        let (_dir, path) = temp_config("vcpu = 4\n");
        let err = format!("{:#}", Config::load_from(&path).unwrap_err());
        assert!(err.contains("unknown field"), "{err}");
    }

    #[test]
    fn profiles_dir_is_private_and_protected() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let mut config = Config::default();
        config.state_dir = dir.path().join("state");
        config.snapshots_dir = dir.path().join("snapshots");
        config.vms_dir = dir.path().join("vms");
        config.templates_dir = dir.path().join("templates");
        config.profiles_dir = dir.path().join("profiles");
        config.shell_dir = dir.path().join("shell");
        config.projects_root = dir.path().join("projects");
        config.ensure_dirs().unwrap();
        for path in [
            config.profiles_dir.clone(),
            config.shell_dir.clone(),
            config.state_dir.clone(),
            config.snapshots_dir.clone(),
            config.vms_dir.clone(),
        ] {
            assert_eq!(
                fs::metadata(&path).unwrap().permissions().mode() & 0o777,
                0o700,
                "{} must be private",
                path.display()
            );
        }
        let protected = config.protected_paths();
        assert!(protected.iter().any(|path| path == &config.profiles_dir));
        assert!(protected.iter().any(|path| path == &config.shell_dir));
    }

    #[test]
    fn pty_backend_is_rejected() {
        let (_dir, path) = temp_config("backend = \"pty\"\n");
        let err = format!("{:#}", Config::load_from(&path).unwrap_err());
        assert!(err.contains("unknown variant"), "{err}");
    }

    #[test]
    fn resolves_the_static_sibling_of_an_explicit_path() {
        let dir = tempfile::tempdir().unwrap();
        let static_binary = dir.path().join("cloud-hypervisor-static");
        fs::write(&static_binary, b"").unwrap();
        let mut config = Config::default();
        config.cloud_hypervisor_bin = dir.path().join("cloud-hypervisor");
        assert_eq!(config.resolved_cloud_hypervisor(), Some(static_binary));
    }

    #[test]
    fn symlinked_vm_assets_are_not_ready() {
        let dir = tempfile::tempdir().unwrap();
        let real = dir.path().join("real-kernel");
        std::fs::write(&real, b"kernel").unwrap();
        let link = dir.path().join("kernel");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        let rootfs = dir.path().join("rootfs");
        std::fs::write(&rootfs, b"rootfs").unwrap();

        let mut config = Config::default();
        config.kernel_image = link;
        config.rootfs_image = rootfs;
        assert!(!config.vm_assets_ready());
        assert!(config.require_vm_assets().is_err());
    }

    #[test]
    fn endpoints_deserialize_from_toml() {
        let config: Config =
            toml::from_str("[[local_endpoints]]\nname = \"ollama\"\nport = 11434\n").unwrap();
        assert_eq!(config.endpoint_ports(), vec![11434]);
        assert_eq!(config.local_endpoints[0].env_name(), "HEGN_ENDPOINT_OLLAMA");
    }

    #[test]
    fn missing_vm_assets_are_a_hard_error() {
        let mut config = Config::default();
        config.kernel_image = PathBuf::from("/definitely/missing/kernel");
        config.rootfs_image = PathBuf::from("/definitely/missing/rootfs");
        assert_eq!(config.effective_backend(), BackendKind::CloudHypervisor);
        assert!(!config.vm_assets_ready());
        assert!(config.require_vm_assets().is_err());
    }

    #[test]
    fn ensure_dirs_creates_private_state_snapshot_and_log_directories() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let mut config = Config::default();
        config.state_dir = dir.path().join("state");
        config.snapshots_dir = dir.path().join("snapshots");
        config.vms_dir = dir.path().join("vms");
        config.templates_dir = dir.path().join("templates");
        config.profiles_dir = dir.path().join("profiles");
        config.shell_dir = dir.path().join("shell");
        config.projects_root = dir.path().join("projects");
        config.ensure_dirs().unwrap();
        for path in [
            config.logs_dir(),
            config.state_dir.clone(),
            config.snapshots_dir.clone(),
            config.shell_dir.clone(),
        ] {
            let mode = fs::metadata(path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o700);
        }
    }

    #[test]
    fn ensure_dirs_refuses_symlinked_private_directories() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("target");
        fs::create_dir(&target).unwrap();
        let link = dir.path().join("state");
        std::os::unix::fs::symlink(&target, &link).unwrap();

        let mut config = Config::default();
        config.state_dir = link;
        config.snapshots_dir = dir.path().join("snapshots");
        config.vms_dir = dir.path().join("vms");
        config.templates_dir = dir.path().join("templates");
        config.profiles_dir = dir.path().join("profiles");
        config.shell_dir = dir.path().join("shell");
        config.projects_root = dir.path().join("projects");
        let err = config.ensure_dirs().unwrap_err().to_string();
        assert!(err.contains("symlinked"), "{err}");
    }

    #[test]
    fn ensure_dirs_refuses_symlinked_templates_and_projects_root() {
        for setting in ["templates_dir", "projects_root"] {
            let dir = tempfile::tempdir().unwrap();
            let target = dir.path().join("target");
            fs::create_dir(&target).unwrap();
            let link = dir.path().join(setting);
            std::os::unix::fs::symlink(&target, &link).unwrap();

            let mut config = Config::default();
            config.state_dir = dir.path().join("state");
            config.snapshots_dir = dir.path().join("snapshots");
            config.vms_dir = dir.path().join("vms");
            config.templates_dir = dir.path().join("templates");
            config.profiles_dir = dir.path().join("profiles");
            config.shell_dir = dir.path().join("shell");
            config.projects_root = dir.path().join("projects");
            let expected = format!("refusing symlinked {setting} {}", link.display());
            if setting == "templates_dir" {
                config.templates_dir = link;
            } else {
                config.projects_root = link;
            }

            let err = config.ensure_dirs().unwrap_err().to_string();
            assert_eq!(err, expected);
        }
    }

    #[test]
    fn write_default_if_missing_never_writes_through_a_symlink() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("target.toml");
        fs::write(&target, b"vcpus = 4\n").unwrap();
        let link = dir.path().join("config.toml");
        std::os::unix::fs::symlink(&target, &link).unwrap();

        let config = Config::default();
        let err = config.write_default_to(&link).unwrap_err().to_string();
        assert!(err.contains("symlinked"), "{err}");
        assert_eq!(
            fs::read(&target).unwrap(),
            b"vcpus = 4\n",
            "the symlink target must be left untouched"
        );
        assert!(
            fs::symlink_metadata(&link)
                .unwrap()
                .file_type()
                .is_symlink()
        );

        // A dangling link is the dangerous case: `Path::exists` reports it as
        // absent, so a plain `fs::write` would create the link's target.
        let missing = dir.path().join("missing.toml");
        let dangling = dir.path().join("dangling.toml");
        std::os::unix::fs::symlink(&missing, &dangling).unwrap();
        assert!(config.write_default_to(&dangling).is_err());
        assert!(!missing.exists(), "no file is created behind the link");
        assert!(
            fs::symlink_metadata(&dangling)
                .unwrap()
                .file_type()
                .is_symlink()
        );
    }

    #[test]
    fn write_default_to_writes_once_with_private_permissions() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("hegn/config.toml");
        let config = Config::default();
        assert!(config.write_default_to(&path).unwrap());
        assert!(
            !config.write_default_to(&path).unwrap(),
            "an existing config is never clobbered"
        );
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert_eq!(Config::load_from(&path).unwrap(), config);
    }

    #[test]
    fn tilde_prefixed_paths_are_expanded_before_validation() {
        let Some(home) = dirs::home_dir() else {
            return;
        };
        let (_dir, path) = temp_config("projects_root = \"~/hegn-test-projects\"\n");
        let config = Config::load_from(&path).unwrap();
        assert_eq!(config.projects_root, home.join("hegn-test-projects"));
        config.validate().unwrap();
    }

    #[test]
    fn saves_config_to_an_explicit_path() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("hegn/config.toml");
        let mut config = Config::default();
        config.projects_root = dir.path().join("projects");
        config.harness = Some(Harness::Codex);
        config.save_to(&path).unwrap();
        let loaded = Config::load_from(&path).unwrap();
        assert_eq!(loaded, config);
        assert!(dir.path().join("hegn").is_dir());
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }

    #[test]
    fn saving_an_invalid_config_does_not_touch_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        fs::write(&path, b"vcpus = 4\n").unwrap();
        let mut config = Config::default();
        config.vcpus = 0;
        assert!(config.save_to(&path).is_err());
        assert_eq!(fs::read(&path).unwrap(), b"vcpus = 4\n");
    }

    #[test]
    fn legacy_keys_still_parse_through_aliases() {
        let (_dir, path) = temp_config(
            r#"
instances_dir = "/data/legacy-instances"
shared_tag = "legacy-tag"
guest_mount = "/legacy-workspace"
"#,
        );
        let raw = fs::read_to_string(&path).unwrap();
        let config = Config::load_from(&path).unwrap();
        assert_eq!(config.vms_dir, PathBuf::from("/data/legacy-instances"));
        assert_eq!(config.share_tag_prefix, "legacy-tag");
        assert_eq!(config.guest_projects_base, "/legacy-workspace");
        assert!(config.validate().is_ok());
        assert_eq!(
            deprecated_keys(&raw),
            vec!["instances_dir", "shared_tag", "guest_mount"]
        );
    }

    #[test]
    fn legacy_guest_mount_workspace_migrates_to_the_new_default() {
        let (_dir, path) = temp_config("guest_mount = \"/workspace\"\n");
        let raw = fs::read_to_string(&path).unwrap();
        let config = Config::load_from(&path).unwrap();

        assert_eq!(config.guest_projects_base, "/projects");
        assert!(config.validate().is_ok());
        assert_eq!(deprecated_keys(&raw), vec!["guest_mount"]);
    }

    #[test]
    fn new_guest_projects_base_workspace_is_not_migrated() {
        let (_dir, path) = temp_config("guest_projects_base = \"/workspace\"\n");
        let raw = fs::read_to_string(&path).unwrap();
        let config = Config::load_from(&path).unwrap();

        assert_eq!(config.guest_projects_base, "/workspace");
        assert!(
            config.validate().is_ok(),
            "/workspace is an ordinary guest path"
        );
        assert!(deprecated_keys(&raw).is_empty());
    }

    #[test]
    fn new_guest_projects_base_is_not_rewritten() {
        let (_dir, path) = temp_config("guest_projects_base = \"/custom-base\"\n");
        let config = Config::load_from(&path).unwrap();
        assert_eq!(config.guest_projects_base, "/custom-base");
        assert!(config.validate().is_ok());
    }

    #[test]
    fn workspace_migration_warning_names_the_old_and_new_values() {
        assert_eq!(
            GUEST_MOUNT_MIGRATION_WARNING,
            r#"warning: legacy guest_mount = "/workspace" was the old default; using the modern guest_projects_base = "/projects" instead. Set guest_projects_base explicitly to silence this warning."#
        );
    }

    #[test]
    fn new_keys_parse_without_deprecation_warnings() {
        let (_dir, path) = temp_config(
            r#"
vms_dir = "/data/vms"
share_tag_prefix = "hegn-prj"
guest_projects_base = "/projects"
max_projects_per_vm = 4
"#,
        );
        let raw = fs::read_to_string(&path).unwrap();
        let config = Config::load_from(&path).unwrap();
        assert_eq!(config.max_projects_per_vm, 4);
        assert!(deprecated_keys(&raw).is_empty());
    }

    #[test]
    fn file_manager_defaults_resolve_to_xdg_open() {
        let config = Config::default();
        assert_eq!(config.file_manager, "auto");
        assert_eq!(config.file_manager_mode, FileManagerMode::Auto);
        assert_eq!(
            config.resolve_file_manager(),
            ("xdg-open".to_string(), false)
        );
    }

    #[test]
    fn auto_mode_detects_known_tui_file_managers() {
        let mut config = Config::default();
        for tui in [
            "yazi",
            "ranger",
            "lf",
            "mc",
            "nnn",
            "vifm",
            "broot",
            "superfile",
            "joshuto",
        ] {
            config.file_manager = tui.to_string();
            assert_eq!(
                config.resolve_file_manager(),
                (tui.to_string(), true),
                "{tui} is a TUI file manager"
            );
        }
    }

    #[test]
    fn auto_mode_uses_command_basename_and_first_token() {
        let mut config = Config::default();
        config.file_manager = "  /usr/bin/yazi --hidden  ".to_string();
        assert_eq!(
            config.resolve_file_manager(),
            ("/usr/bin/yazi --hidden".to_string(), true)
        );

        config.file_manager = "nautilus --new-window".to_string();
        assert_eq!(
            config.resolve_file_manager(),
            ("nautilus --new-window".to_string(), false)
        );

        config.file_manager = "  auto  ".to_string();
        assert_eq!(
            config.resolve_file_manager(),
            ("xdg-open".to_string(), false)
        );
    }

    #[test]
    fn explicit_file_manager_modes_override_auto_detection() {
        let mut config = Config::default();
        config.file_manager = "yazi".to_string();
        config.file_manager_mode = FileManagerMode::Gui;
        assert_eq!(config.resolve_file_manager(), ("yazi".to_string(), false));

        config.file_manager = "nautilus".to_string();
        config.file_manager_mode = FileManagerMode::Tui;
        assert_eq!(
            config.resolve_file_manager(),
            ("nautilus".to_string(), true)
        );

        config.file_manager = "auto".to_string();
        config.file_manager_mode = FileManagerMode::Gui;
        assert_eq!(
            config.resolve_file_manager(),
            ("xdg-open".to_string(), false)
        );
    }

    #[test]
    fn file_manager_keys_parse_from_toml() {
        let (_dir, path) = temp_config(
            r#"
file_manager = "dolphin"
file_manager_mode = "gui"
"#,
        );
        let config = Config::load_from(&path).unwrap();
        config.validate().unwrap();
        assert_eq!(config.file_manager, "dolphin");
        assert_eq!(config.file_manager_mode, FileManagerMode::Gui);
    }

    #[test]
    fn config_rejects_control_characters_in_file_manager() {
        let (_dir, path) = temp_config("file_manager = \"yazi\\nrm -rf /\"\n");
        let config = Config::load_from(&path).unwrap();
        let err = config.validate().unwrap_err().to_string();
        assert!(err.contains("control characters"), "{err}");
    }

    #[test]
    fn writes_default_config_once() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("hegn/config.toml");
        // Safety: tests that mutate process env are run serially by the test
        // harness only when using `--test-threads=1`; this test only needs a
        // stable path, so write the file directly instead of touching env.
        let mut config = Config::default();
        config.state_dir = dir.path().join("state");
        let _ = &path;
        let raw = toml::to_string_pretty(&config).unwrap();
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let mut file = fs::File::create(&path).unwrap();
        file.write_all(raw.as_bytes()).unwrap();
        let parsed = Config::load_from(&path).unwrap();
        assert_eq!(parsed.state_dir, config.state_dir);
    }
}
