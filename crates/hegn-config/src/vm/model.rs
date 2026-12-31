//! Persisted per-VM configuration (`vm.toml`) and its validation.
//!
//! A [`VmConfig`] is the tool profile and runtime of one named VM. Projects
//! are deliberately *not* listed here: membership lives in the private project
//! registry, so the project stays the primary object and there is only one
//! source of truth.

use std::path::PathBuf;

use anyhow::{Context, Result, bail};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::{Config, Harness, QuitAction, SecurityMode, Shell, VmUpdates};

pub const VM_CONFIG_FILE: &str = "vm.toml";
pub const CONFIG_VERSION: u32 = 2;
const MAX_NAME_BYTES: usize = 64;

/// Guest account used for SSH over the control NIC.
///
/// The key is installed for exactly this account. `root` is only valid without
/// [`crate::Config::guest_credential_hardening`]; see
/// [`VmConfig::effective_ssh_user`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SshUser {
    Root,
    Hegn,
    Ubuntu,
}

impl SshUser {
    pub const ALL: [Self; 3] = [Self::Root, Self::Hegn, Self::Ubuntu];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Root => "root",
            Self::Hegn => "hegn",
            Self::Ubuntu => "ubuntu",
        }
    }

    /// Parse a known guest account name.
    pub fn from_name(name: &str) -> Option<Self> {
        match name {
            "root" => Some(Self::Root),
            "hegn" => Some(Self::Hegn),
            "ubuntu" => Some(Self::Ubuntu),
            _ => None,
        }
    }

    /// The guest account used when the VM does not pin `ssh_user`.
    pub fn default_for(hardening: bool) -> Self {
        if hardening { Self::Hegn } else { Self::Root }
    }

    /// Home directory of this guest account.
    pub fn home(self) -> &'static str {
        match self {
            Self::Root => "/root",
            Self::Hegn => "/home/hegn",
            Self::Ubuntu => "/home/ubuntu",
        }
    }

    /// Guest account that auto-logs in on the serial console.
    pub fn serial_autologin(hardening: bool) -> Self {
        if hardening { Self::Hegn } else { Self::Root }
    }
}

/// Description of one VM: harness, resources and runtime policy.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct VmConfig {
    pub version: u32,
    /// VM name; also the directory name below `vms_dir`.
    pub name: String,
    /// Optional shared tool profile installed into this VM. `None` means no
    /// coding agent is installed.
    #[serde(default, with = "crate::harness_serde")]
    pub harness: Option<Harness>,
    /// Login shell configured for this VM.
    pub shell: Shell,
    pub vcpus: u8,
    pub memory_mib: u32,
    /// Additional apt packages on top of the harness preset.
    pub extra_packages: Vec<String>,
    /// Named toolchain configs, layered on top of the harness profile.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub profiles: Vec<String>,
    /// Optional shared root filesystem. `None` means a private copy of the
    /// base image.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rootfs_image: Option<PathBuf>,
    /// Picker name of the VM's primary member.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub primary: Option<String>,
    pub security: SecurityMode,
    pub periodic_snapshots: bool,
    pub snapshot_interval_secs: u64,
    pub snapshot_keep: u32,
    pub auto_resume: bool,
    /// Suspend this VM after it has been idle for `idle_timeout_secs`.
    pub suspend_on_idle: bool,
    /// Seconds without guest activity before an idle VM is suspended.
    pub idle_timeout_secs: u64,
    /// Guest CPU percentage at or below which this VM counts as idle.
    pub idle_cpu_percent: u8,
    /// What the TUI does when the user quits while this VM is selected.
    pub quit_action: QuitAction,
    /// Stable slice of the guarded-network TAP pool, kept across restores.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub network_index: Option<u8>,
    /// Guest account that receives the per-VM SSH key over the control NIC.
    /// `None` means `hegn` under credential hardening, otherwise `root`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ssh_user: Option<SshUser>,
    /// Optional per-VM overrides for the global update policy.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updates: Option<VmUpdates>,
    pub created_at: DateTime<Utc>,
}

impl Default for VmConfig {
    fn default() -> Self {
        Self {
            version: CONFIG_VERSION,
            name: String::new(),
            harness: None,
            shell: Shell::Bash,
            vcpus: 2,
            memory_mib: 2048,
            extra_packages: Vec::new(),
            profiles: Vec::new(),
            rootfs_image: None,
            primary: None,
            security: SecurityMode::Enforce,
            periodic_snapshots: true,
            snapshot_interval_secs: 300,
            snapshot_keep: 2,
            auto_resume: true,
            suspend_on_idle: false,
            idle_timeout_secs: 900,
            idle_cpu_percent: 5,
            quit_action: QuitAction::Ask,
            network_index: None,
            ssh_user: None,
            updates: None,
            created_at: Utc::now(),
        }
    }
}

impl VmConfig {
    /// Directory holding this VM's config, runtime and workspaces.
    pub fn dir(&self, root: &std::path::Path) -> PathBuf {
        root.join(&self.name)
    }

    /// Root filesystem used by this VM without creating it.
    pub fn rootfs_path(&self, config: &Config) -> PathBuf {
        self.rootfs_image.clone().unwrap_or_else(|| {
            self.dir(&config.vms_dir)
                .join(format!("rootfs.{}", config.rootfs_format.as_str()))
        })
    }

    /// Build a v2 VM config seeded from the global defaults.
    ///
    /// `harness` is the already-resolved choice for this VM and is stored
    /// verbatim; passing `None` means no harness even when the global config
    /// selects one. The VM inherits the global `shell`.
    ///
    /// The share tag is intentionally absent: v2 derives one tag per exported
    /// project from `share_tag_prefix` at boot time.
    pub fn from_config(config: &Config, name: &str, harness: Option<Harness>) -> Self {
        Self {
            name: name.to_string(),
            harness,
            shell: config.shell,
            vcpus: config.vcpus,
            memory_mib: config.memory_mib,
            extra_packages: config.extra_packages.clone(),
            security: config.security,
            periodic_snapshots: config.periodic_snapshots,
            snapshot_interval_secs: config.snapshot_interval_secs,
            snapshot_keep: config.snapshot_keep,
            auto_resume: config.auto_resume,
            suspend_on_idle: config.suspend_on_idle,
            idle_timeout_secs: config.idle_timeout_secs,
            idle_cpu_percent: config.idle_cpu_percent,
            quit_action: config.quit_action,
            updates: None,
            ..Self::default()
        }
    }

    /// Resolve the guest SSH account for a boot.
    ///
    /// An explicit `ssh_user` always wins. Without one, hardening selects
    /// `hegn` and the relaxed default is `root`. Hardening together with an
    /// explicit `root` is contradictory and a hard error.
    pub fn effective_ssh_user(&self, hardening: bool) -> Result<SshUser> {
        match self.ssh_user {
            Some(SshUser::Root) if hardening => bail!(
                "VM '{}' selects ssh_user = \"root\", but guest credential hardening is enabled; \
                 choose \"hegn\" or \"ubuntu\", or disable guest_credential_hardening",
                self.name
            ),
            Some(user) => Ok(user),
            None => Ok(SshUser::default_for(hardening)),
        }
    }

    pub fn validate(&self) -> Result<()> {
        validate_name(&self.name)?;
        if self.version != CONFIG_VERSION {
            bail!(
                "unsupported VM config version {} (expected {CONFIG_VERSION})",
                self.version
            );
        }
        if self.vcpus == 0 || self.vcpus > 32 {
            bail!("VM vcpus must be between 1 and 32 (got {})", self.vcpus);
        }
        if !(128..=262_144).contains(&self.memory_mib) {
            bail!(
                "VM memory_mib must be between 128 and 262144 (got {})",
                self.memory_mib
            );
        }
        for package in &self.extra_packages {
            if !crate::safe_package_name(package) {
                bail!("VM extra_packages contains an invalid name: {package:?}");
            }
        }
        let mut seen_profiles = Vec::new();
        for profile in &self.profiles {
            if !crate::safe_profile_name(profile) {
                bail!(
                    "VM profiles contains an invalid config name: {profile:?} \
                     (use lowercase letters, digits and '-')"
                );
            }
            if crate::Harness::ALL
                .iter()
                .any(|harness| harness.slug() == profile)
            {
                bail!(
                    "VM profiles must not reuse the harness slug {profile:?}; \
                     the harness is selected separately"
                );
            }
            if seen_profiles.iter().any(|seen| seen == profile) {
                bail!("VM profiles contains the duplicate config {profile:?}");
            }
            seen_profiles.push(profile.as_str());
        }
        if let Some(primary) = &self.primary {
            crate::validate::validate_project_name(primary)
                .context("VM primary must be a valid project name")?;
        }
        // A snapshot pauses the guest while memory is written; below 30
        // seconds the VM would spend most of its life paused.
        if self.snapshot_interval_secs < 30 {
            bail!("VM snapshot_interval_secs must be at least 30");
        }
        if !(1..=100).contains(&self.snapshot_keep) {
            bail!(
                "VM snapshot_keep must be between 1 and 100 (got {})",
                self.snapshot_keep
            );
        }
        if !(300..=86_400).contains(&self.idle_timeout_secs) {
            bail!(
                "VM idle_timeout_secs must be between 300 and 86400 (got {})",
                self.idle_timeout_secs
            );
        }
        if !(1..=99).contains(&self.idle_cpu_percent) {
            bail!(
                "VM idle_cpu_percent must be between 1 and 99 (got {})",
                self.idle_cpu_percent
            );
        }
        if let Some(rootfs) = &self.rootfs_image {
            if rootfs.as_os_str().is_empty() || !rootfs.is_absolute() {
                bail!("VM rootfs_image must be an absolute path");
            }
            // Cloud Hypervisor packs this path into `path=...,image_type=...`.
            if rootfs.to_string_lossy().contains(',') {
                bail!("VM rootfs_image must not contain a comma");
            }
        }
        if let Some(index) = self.network_index
            && index >= crate::TAP_POOL
        {
            bail!(
                "VM network_index {index} is outside the {} TAP pool",
                crate::TAP_POOL
            );
        }
        if let Some(updates) = &self.updates {
            updates.validate()?;
        }
        Ok(())
    }
}

/// Validate a VM name. It becomes a directory name, so traversal and hidden
/// entries are rejected.
pub fn validate_name(name: &str) -> Result<()> {
    if name != name.trim() {
        bail!("VM name must not start or end with whitespace");
    }
    if name.is_empty() {
        bail!("VM name cannot be empty");
    }
    if name.len() > MAX_NAME_BYTES {
        bail!("VM name is too long");
    }
    if name.starts_with('.') || name.contains('/') || name.contains('\\') {
        bail!("VM name must not contain path separators or start with '.'");
    }
    if !name
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
    {
        bail!("VM name may only contain ASCII letters, digits, '-', '_' and '.'");
    }
    Ok(())
}

#[cfg(test)]
#[allow(clippy::field_reassign_with_default)]
mod tests {
    use super::*;
    use crate::{UpdateConfig, UpdateMode};

    fn valid() -> VmConfig {
        VmConfig {
            name: "rust".into(),
            ..VmConfig::default()
        }
    }

    #[test]
    fn from_config_seeds_the_global_defaults() {
        let mut config = Config::default();
        config.vcpus = 8;
        config.memory_mib = 16_384;
        config.extra_packages = vec!["rustup".into()];
        config.security = SecurityMode::Warn;
        config.snapshot_keep = 5;
        config.auto_resume = false;
        config.suspend_on_idle = true;
        config.idle_timeout_secs = 1200;
        config.idle_cpu_percent = 12;
        config.quit_action = QuitAction::Suspend;
        config.shell = Shell::Fish;

        let vm = VmConfig::from_config(&config, "rust", Some(Harness::Opencode));
        assert_eq!(vm.version, CONFIG_VERSION);
        assert_eq!(vm.name, "rust");
        assert_eq!(vm.harness, Some(Harness::Opencode));
        assert_eq!(vm.shell, Shell::Fish);
        assert_eq!(vm.vcpus, 8);
        assert_eq!(vm.memory_mib, 16_384);
        assert_eq!(vm.extra_packages, vec!["rustup"]);
        assert_eq!(vm.security, SecurityMode::Warn);
        assert_eq!(vm.snapshot_keep, 5);
        assert!(!vm.auto_resume);
        assert!(vm.suspend_on_idle);
        assert_eq!(vm.idle_timeout_secs, 1200);
        assert_eq!(vm.idle_cpu_percent, 12);
        assert_eq!(vm.quit_action, QuitAction::Suspend);
        assert!(vm.primary.is_none());
        assert!(vm.rootfs_image.is_none());
        assert!(vm.updates.is_none());
        assert!(vm.validate().is_ok());
    }

    #[test]
    fn from_config_stores_the_already_resolved_harness() {
        let mut config = Config::default();
        config.harness = Some(Harness::Codex);

        // `None` means no harness; it must not fall back to `config.harness`.
        let vm = VmConfig::from_config(&config, "rust", None);
        assert_eq!(vm.harness, None);

        // An explicit choice wins regardless of the global default.
        let vm = VmConfig::from_config(&config, "rust", Some(Harness::Opencode));
        assert_eq!(vm.harness, Some(Harness::Opencode));
        assert_eq!(vm.shell, Shell::Bash);
    }

    #[test]
    fn vm_config_harness_and_shell_deserialize_with_legacy_compatibility() {
        let old: VmConfig = toml::from_str("version = 2\nname = \"rust\"\n").unwrap();
        assert_eq!(old.harness, None);
        assert_eq!(old.shell, Shell::Bash);
        assert!(old.validate().is_ok());

        for raw in [
            "harness = \"shell\"\n",
            "harness = \"none\"\n",
            "harness = \"\"\n",
        ] {
            let parsed: VmConfig =
                toml::from_str(&format!("version = 2\nname = \"rust\"\n{raw}")).unwrap();
            assert_eq!(parsed.harness, None, "{raw:?}");
            assert_eq!(parsed.shell, Shell::Bash);
            assert!(parsed.validate().is_ok());
        }

        let parsed: VmConfig = toml::from_str(
            "version = 2\nname = \"rust\"\nharness = \"opencode\"\nshell = \"zsh\"\n",
        )
        .unwrap();
        assert_eq!(parsed.harness, Some(Harness::Opencode));
        assert_eq!(parsed.shell, Shell::Zsh);
        assert!(parsed.validate().is_ok());

        let err = toml::from_str::<VmConfig>("version = 2\nname = \"rust\"\nshell = \"tcsh\"\n")
            .unwrap_err()
            .to_string();
        assert!(err.contains("unknown variant"), "{err}");
    }

    #[test]
    fn vm_config_serializes_shell_and_harness() {
        let mut vm = valid();
        let raw = toml::to_string_pretty(&vm).unwrap();
        assert!(raw.contains("shell = \"bash\""), "{raw}");
        assert!(raw.contains("harness = \"none\""), "{raw}");

        vm.harness = Some(Harness::Opencode);
        vm.shell = Shell::Fish;
        let raw = toml::to_string_pretty(&vm).unwrap();
        assert!(raw.contains("shell = \"fish\""), "{raw}");
        assert!(raw.contains("harness = \"opencode\""), "{raw}");
        let parsed: VmConfig = toml::from_str(&raw).unwrap();
        assert_eq!(parsed.harness, Some(Harness::Opencode));
        assert_eq!(parsed.shell, Shell::Fish);
        assert!(parsed.validate().is_ok());
    }

    #[test]
    fn validation_bounds_resources_and_snapshots() {
        for vcpus in [0, 33, u8::MAX] {
            let mut vm = valid();
            vm.vcpus = vcpus;
            assert!(vm.validate().is_err(), "vcpus={vcpus}");
        }
        for vcpus in [1, 32] {
            let mut vm = valid();
            vm.vcpus = vcpus;
            assert!(vm.validate().is_ok(), "vcpus={vcpus}");
        }
        for memory in [0, 127, 262_145, u32::MAX] {
            let mut vm = valid();
            vm.memory_mib = memory;
            assert!(vm.validate().is_err(), "memory={memory}");
        }
        for memory in [128, 262_144] {
            let mut vm = valid();
            vm.memory_mib = memory;
            assert!(vm.validate().is_ok(), "memory={memory}");
        }

        let mut vm = valid();
        vm.snapshot_interval_secs = 29;
        assert!(vm.validate().is_err());
        vm.snapshot_interval_secs = 30;
        assert!(vm.validate().is_ok());

        for keep in [0, 101] {
            let mut vm = valid();
            vm.snapshot_keep = keep;
            assert!(vm.validate().is_err(), "keep={keep}");
        }
        for keep in [1, 100] {
            let mut vm = valid();
            vm.snapshot_keep = keep;
            assert!(vm.validate().is_ok(), "keep={keep}");
        }
    }

    #[test]
    fn old_vm_configs_without_idle_keys_use_the_defaults() {
        // A v2 file written before idle suspension existed has none of the
        // new keys; it must keep loading and stay valid.
        let old: VmConfig = toml::from_str(
            "version = 2\nname = \"rust\"\nvcpus = 4\nmemory_mib = 4096\nauto_resume = false\n",
        )
        .unwrap();
        assert!(!old.suspend_on_idle);
        assert_eq!(old.idle_timeout_secs, 900);
        assert_eq!(old.idle_cpu_percent, 5);
        assert_eq!(old.quit_action, QuitAction::Ask);
        assert!(!old.auto_resume, "existing keys keep their values");
        assert!(old.validate().is_ok());
    }

    #[test]
    fn validation_bounds_idle_settings() {
        for timeout in [0, 299, 86_401] {
            let mut vm = valid();
            vm.idle_timeout_secs = timeout;
            assert!(vm.validate().is_err(), "timeout={timeout}");
        }
        for timeout in [300, 86_400] {
            let mut vm = valid();
            vm.idle_timeout_secs = timeout;
            assert!(vm.validate().is_ok(), "timeout={timeout}");
        }
        for cpu in [0, 100] {
            let mut vm = valid();
            vm.idle_cpu_percent = cpu;
            assert!(vm.validate().is_err(), "cpu={cpu}");
        }
        for cpu in [1, 99] {
            let mut vm = valid();
            vm.idle_cpu_percent = cpu;
            assert!(vm.validate().is_ok(), "cpu={cpu}");
        }
    }

    #[test]
    fn validation_rejects_bad_names_versions_and_packages() {
        for name in ["", " ", "..", "../escape", "a/b", ".hidden", "a b", "café"] {
            let mut vm = valid();
            vm.name = name.into();
            assert!(vm.validate().is_err(), "{name:?}");
        }

        let mut vm = valid();
        vm.version = 3;
        let err = vm.validate().unwrap_err().to_string();
        assert!(err.contains("version"), "{err}");

        let mut vm = valid();
        vm.extra_packages = vec!["pkg;rm -rf /".into()];
        assert!(vm.validate().is_err());
        vm.extra_packages = vec!["build-essential".into(), "python3.12".into()];
        assert!(vm.validate().is_ok());
    }

    #[test]
    fn profiles_are_optional_unique_and_valid() {
        // Old state without a `profiles` key still loads.
        let old: VmConfig = toml::from_str("version = 2\nname = \"rust\"\n").unwrap();
        assert!(old.profiles.is_empty());
        assert!(old.validate().is_ok());

        let mut vm = valid();
        vm.profiles = vec!["rust".into(), "svelte".into()];
        assert!(vm.validate().is_ok());

        vm.profiles = vec!["rust".into(), "rust".into()];
        let err = vm.validate().unwrap_err().to_string();
        assert!(err.contains("duplicate"), "{err}");

        for bad in ["Rust", "-rust", "rust_1", "rust.toml", "rust/lang", ""] {
            let mut vm = valid();
            vm.profiles = vec![bad.into()];
            assert!(vm.validate().is_err(), "{bad:?} must be rejected");
        }

        let mut vm = valid();
        vm.profiles = vec!["opencode".into()];
        let err = vm.validate().unwrap_err().to_string();
        assert!(err.contains("harness"), "{err}");
    }

    #[test]
    fn validation_checks_primary_rootfs_and_network() {
        let mut vm = valid();
        vm.primary = Some("../escape".into());
        assert!(vm.validate().is_err());
        vm.primary = Some("parser".into());
        assert!(vm.validate().is_ok());

        let mut vm = valid();
        vm.rootfs_image = Some(PathBuf::from("relative.qcow2"));
        assert!(vm.validate().is_err());
        vm.rootfs_image = Some(PathBuf::from("/disks/vm,backup.qcow2"));
        assert!(vm.validate().is_err());
        vm.rootfs_image = Some(PathBuf::from("/disks/rust.qcow2"));
        assert!(vm.validate().is_ok());

        let mut vm = valid();
        vm.network_index = Some(crate::TAP_POOL);
        let err = vm.validate().unwrap_err().to_string();
        assert!(err.contains("TAP pool"), "{err}");
        vm.network_index = Some(crate::TAP_POOL - 1);
        assert!(vm.validate().is_ok());
    }

    #[test]
    fn ssh_user_defaults_to_none_and_parses_known_values() {
        assert_eq!(VmConfig::default().ssh_user, None);

        let parsed: VmConfig = toml::from_str("name = \"rust\"\nssh_user = \"hegn\"\n").unwrap();
        assert_eq!(parsed.ssh_user, Some(SshUser::Hegn));
        for (value, expected) in [
            ("root", SshUser::Root),
            ("hegn", SshUser::Hegn),
            ("ubuntu", SshUser::Ubuntu),
        ] {
            let parsed: VmConfig =
                toml::from_str(&format!("name = \"rust\"\nssh_user = \"{value}\"\n")).unwrap();
            assert_eq!(parsed.ssh_user, Some(expected));
            assert_eq!(expected.as_str(), value);
        }

        let err = toml::from_str::<VmConfig>("name = \"rust\"\nssh_user = \"admin\"\n")
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("unknown variant") || err.contains("admin"),
            "{err}"
        );
    }

    #[test]
    fn ssh_user_homes_and_serial_autologin() {
        assert_eq!(SshUser::Root.home(), "/root");
        assert_eq!(SshUser::Hegn.home(), "/home/hegn");
        assert_eq!(SshUser::Ubuntu.home(), "/home/ubuntu");

        assert_eq!(SshUser::serial_autologin(false), SshUser::Root);
        assert_eq!(SshUser::serial_autologin(true), SshUser::Hegn);
    }

    #[test]
    fn ssh_user_from_name_parses_known_accounts_only() {
        for user in SshUser::ALL {
            assert_eq!(SshUser::from_name(user.as_str()), Some(user));
        }
        for name in ["", "admin", "ROOT", "root ", "hegn\n"] {
            assert_eq!(SshUser::from_name(name), None, "{name:?}");
        }
    }

    #[test]
    fn effective_ssh_user_prefers_the_explicit_value() {
        let mut vm = valid();
        assert_eq!(vm.effective_ssh_user(false).unwrap(), SshUser::Root);
        assert_eq!(vm.effective_ssh_user(true).unwrap(), SshUser::Hegn);

        vm.ssh_user = Some(SshUser::Ubuntu);
        assert_eq!(vm.effective_ssh_user(false).unwrap(), SshUser::Ubuntu);
        assert_eq!(vm.effective_ssh_user(true).unwrap(), SshUser::Ubuntu);

        vm.ssh_user = Some(SshUser::Hegn);
        assert_eq!(vm.effective_ssh_user(false).unwrap(), SshUser::Hegn);

        vm.ssh_user = Some(SshUser::Root);
        let err = vm.effective_ssh_user(true).unwrap_err().to_string();
        assert!(err.contains("ssh_user"), "{err}");
        assert!(err.contains("root"), "{err}");
        assert!(err.contains("hardening"), "{err}");
        assert_eq!(vm.effective_ssh_user(false).unwrap(), SshUser::Root);
    }

    #[test]
    fn unknown_fields_are_rejected() {
        let err = toml::from_str::<VmConfig>("name = \"rust\"\nsurprise = true\n")
            .unwrap_err()
            .to_string();
        assert!(err.contains("unknown field"), "{err}");
    }

    #[test]
    fn old_vm_configs_without_updates_parse_without_overrides() {
        let old: VmConfig = toml::from_str("version = 2\nname = \"rust\"\n").unwrap();
        assert!(old.updates.is_none());
        assert!(old.validate().is_ok());
    }

    #[test]
    fn vm_update_overrides_inherit_and_override_global_values() {
        let vm: VmConfig = toml::from_str(
            "version = 2\nname = \"rust\"\n[updates]\nmode = \"security\"\ncheck_interval_hours = 6\n",
        )
        .unwrap();
        assert_eq!(
            vm.updates,
            Some(VmUpdates {
                mode: Some(UpdateMode::Security),
                check_interval_hours: Some(6),
            })
        );
        assert!(vm.validate().is_ok());

        let config = Config {
            updates: UpdateConfig {
                backup_keep: 3,
                allow_major: true,
                ..UpdateConfig::default()
            },
            ..Config::default()
        };
        let effective = config.updates.resolve(vm.updates.as_ref());
        assert_eq!(effective.mode, UpdateMode::Security);
        assert_eq!(effective.check_interval_hours, 6);
        assert_eq!(effective.backup_keep, 3, "unset fields inherit global");
        assert!(effective.allow_major, "unset fields inherit global");
        assert!(effective.prompt_on_attach);
        assert_eq!(effective.backup, crate::BackupMode::Reflink);

        let partial: VmConfig =
            toml::from_str("version = 2\nname = \"rust\"\n[updates]\nmode = \"off\"\n").unwrap();
        let effective = config.updates.resolve(partial.updates.as_ref());
        assert_eq!(effective.mode, UpdateMode::Off);
        assert_eq!(
            effective.check_interval_hours,
            config.updates.check_interval_hours
        );
    }

    #[test]
    fn vm_updates_serialize_compactly_and_roundtrip() {
        let plain = toml::to_string(&valid()).unwrap();
        assert!(!plain.contains("updates"), "{plain}");

        let mut vm = valid();
        vm.updates = Some(VmUpdates {
            mode: Some(UpdateMode::Security),
            check_interval_hours: None,
        });
        let raw = toml::to_string_pretty(&vm).unwrap();
        assert!(raw.contains("[updates]"), "{raw}");
        assert!(raw.contains("mode = \"security\""), "{raw}");
        assert!(!raw.contains("check_interval_hours"), "{raw}");
        let parsed: VmConfig = toml::from_str(&raw).unwrap();
        assert_eq!(parsed.updates, vm.updates);
    }

    #[test]
    fn invalid_vm_update_overrides_are_rejected() {
        for hours in [0, 721] {
            let mut vm = valid();
            vm.updates = Some(VmUpdates {
                mode: None,
                check_interval_hours: Some(hours),
            });
            let err = vm.validate().unwrap_err().to_string();
            assert!(err.contains("check_interval_hours"), "{err}");
        }

        let mut vm = valid();
        vm.updates = Some(VmUpdates {
            mode: Some(UpdateMode::Off),
            check_interval_hours: Some(720),
        });
        vm.validate().unwrap();

        let err = toml::from_str::<VmConfig>(
            "version = 2\nname = \"rust\"\n[updates]\nsurprise = true\n",
        )
        .unwrap_err()
        .to_string();
        assert!(err.contains("unknown field"), "{err}");
    }
}
