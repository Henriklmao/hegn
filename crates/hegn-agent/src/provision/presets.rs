//! Harness presets: the provision plan, its markers and per-stage estimates.
//!
//! The preset packages always win: selecting `git` for OpenCode cannot
//! accidentally omit Node.js or the CLI itself. User-supplied packages are
//! data: they are validated before they reach the generated script.

use std::time::Duration;

use anyhow::{Result, bail};

use crate::profile::ProfileStore;
use hegn_config::vm::VmConfig;
use hegn_config::{Config, Harness, presets, safe_package_name};

/// Version of the fingerprint input and of the guest marker layout.
///
/// The digests below are stored inside the guest, so changing what the
/// generated script depends on would otherwise leave existing VMs silently on a
/// stale package set or toolchain. Bump this constant whenever the hashed input
/// or the meaning of a marker changes: the new digest then makes every existing
/// VM re-run the provisioner exactly once.
pub const PROVISION_STATE_VERSION: u32 = 3;

/// Domain separator, so a provisioning digest cannot collide with a hash from
/// another part of hegn.
const FINGERPRINT_DOMAIN: &str = "hegn-provision-state";

/// Stages emitted by the guest provisioner, in execution order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stage {
    Prepare,
    Grow,
    Network,
    AptUpdate,
    Packages,
    Toolchains,
    Node,
    Harness,
}

impl Stage {
    pub fn label(self) -> &'static str {
        match self {
            Self::Prepare => "preparing the guest",
            Self::Grow => "growing the disk",
            Self::Network => "waiting for the network",
            Self::AptUpdate => "updating package lists",
            Self::Packages => "installing system packages",
            Self::Toolchains => "installing toolchain configs",
            Self::Node => "installing Node.js 22",
            Self::Harness => "installing the harness",
        }
    }

    pub(super) fn parse(value: &str) -> Option<Self> {
        Some(match value {
            "prepare" => Self::Prepare,
            "grow" => Self::Grow,
            "network" => Self::Network,
            "apt-update" => Self::AptUpdate,
            "packages" => Self::Packages,
            "toolchains" => Self::Toolchains,
            "node" => Self::Node,
            "harness" => Self::Harness,
            _ => return None,
        })
    }
}

/// Everything the guest provisioner needs for one VM.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProvisionPlan {
    pub harness: Harness,
    pub packages: Vec<String>,
    /// Commands of the harness installer.
    pub commands: Vec<String>,
    /// Commands of the selected toolchain configs, in install order.
    pub toolchain_commands: Vec<String>,
    /// Effective config slugs (implicit dependencies included).
    pub profiles: Vec<String>,
    pub needs_node: bool,
}

impl ProvisionPlan {
    /// Build a plan from a harness preset plus extra package selections.
    ///
    /// The preset packages always win: selecting `git` for OpenCode cannot
    /// accidentally omit Node.js or the CLI itself.
    pub fn new(harness: Harness, extra_packages: &[String]) -> Result<Self> {
        for package in extra_packages {
            if !safe_package_name(package) {
                bail!("invalid package name: {package:?}");
            }
        }
        let mut packages: Vec<String> = harness
            .packages()
            .iter()
            .map(|package| package.to_string())
            .collect();
        for package in extra_packages {
            if !packages.iter().any(|existing| existing == package) {
                packages.push(package.clone());
            }
        }
        Ok(Self {
            harness,
            packages,
            commands: harness
                .install_commands()
                .iter()
                .map(|command| command.to_string())
                .collect(),
            toolchain_commands: Vec::new(),
            profiles: Vec::new(),
            needs_node: harness.needs_node(),
        })
    }

    /// Build a plan from a VM config: harness, toolchain configs, the harness
    /// profile, and both explicit package lists.
    pub fn for_vm(config: &Config, vm: &VmConfig) -> Result<Self> {
        for package in vm.extra_packages.iter().chain(config.extra_packages.iter()) {
            if !safe_package_name(package) {
                bail!("invalid package name: {package:?}");
            }
        }
        let resolved = ProfileStore::new(config).resolve(vm)?;
        let mut packages: Vec<String> = harness_packages(vm.harness);
        push_unique(&mut packages, resolved.profile.packages.iter().cloned());
        push_unique(&mut packages, vm.extra_packages.iter().cloned());
        push_unique(&mut packages, config.extra_packages.iter().cloned());

        let mut toolchain_commands = Vec::new();
        let mut profiles = Vec::new();
        let mut needs_node = vm.harness.needs_node();
        for slug in resolved.configs() {
            if let Some(preset) = presets::find(&slug) {
                if preset.packages.contains(&"nodejs") {
                    needs_node = true;
                }
                for command in preset.install {
                    toolchain_commands.push(command.to_string());
                }
            }
            profiles.push(slug);
        }

        Ok(Self {
            harness: vm.harness,
            packages,
            commands: vm
                .harness
                .install_commands()
                .iter()
                .map(|command| command.to_string())
                .collect(),
            toolchain_commands,
            profiles,
            needs_node,
        })
    }

    /// Marker written by the guest after a successful provision run.
    pub fn marker() -> &'static str {
        "/var/lib/hegn/provisioned"
    }

    /// Marker for the exact provision fingerprint, so adding a profile package
    /// later installs it without re-running the harness installer.
    pub fn package_marker() -> &'static str {
        "/var/lib/hegn/provisioned-packages"
    }

    /// Marker for [`ProvisionPlan::profile_hash`], the toolchain stage.
    ///
    /// The guest compares this digest before running the toolchain commands: a
    /// package-only change leaves the toolchains provably unchanged, so the
    /// guest prints `hegn: toolchain configs unchanged` instead of downloading
    /// rustup/uv/npm again. The marker is written again after every toolchain
    /// run so it always describes the installed state.
    pub fn profile_marker() -> &'static str {
        "/var/lib/hegn/provisioned-profiles"
    }

    /// Fingerprint of everything the generated script depends on.
    ///
    /// This is the value stored in [`Self::package_marker`]. It covers the apt
    /// package set, the profile slugs, the toolchain and harness command bodies
    /// plus [`PROVISION_STATE_VERSION`], so any upgrade that would generate a
    /// different script also re-runs the provisioner.
    pub fn package_hash(&self) -> String {
        let mut packages = self.packages.clone();
        packages.sort();
        let mut profiles = self.profiles.clone();
        profiles.sort();
        fingerprint(&[
            ("packages", &packages),
            ("profiles", &profiles),
            ("toolchain-commands", &self.toolchain_commands),
            ("harness-commands", &self.commands),
            ("harness", &[self.harness.slug().to_string()]),
            ("needs-node", &[self.needs_node.to_string()]),
        ])
    }

    /// Fingerprint of the toolchain stage alone, stored in
    /// [`Self::profile_marker`].
    ///
    /// It deliberately excludes the apt package list: a package-only change
    /// must not re-download the toolchains, while a changed profile slug or
    /// toolchain command body must.
    pub fn profile_hash(&self) -> String {
        let mut profiles = self.profiles.clone();
        profiles.sort();
        fingerprint(&[
            ("profiles", &profiles),
            ("toolchain-commands", &self.toolchain_commands),
        ])
    }
}

/// Hash named input sections into a short, stable digest.
///
/// Every label and every value is terminated by a NUL byte, which validated
/// package names and profile slugs can never contain, so no two distinct inputs
/// can produce the same byte stream.
fn fingerprint(sections: &[(&str, &[String])]) -> String {
    fingerprint_with_version(PROVISION_STATE_VERSION, sections)
}

fn fingerprint_with_version(version: u32, sections: &[(&str, &[String])]) -> String {
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    hasher.update(FINGERPRINT_DOMAIN.as_bytes());
    hasher.update(b"\0");
    hasher.update(version.to_string().as_bytes());
    hasher.update(b"\0");
    for (label, values) in sections {
        hasher.update(label.as_bytes());
        hasher.update(b"=");
        hasher.update(values.join("\0").as_bytes());
        hasher.update(b"\0");
    }
    hex::encode(&hasher.finalize()[..8])
}

fn harness_packages(harness: Harness) -> Vec<String> {
    harness
        .packages()
        .iter()
        .map(|package| package.to_string())
        .collect()
}

fn push_unique(packages: &mut Vec<String>, incoming: impl Iterator<Item = String>) {
    for package in incoming {
        if !packages.iter().any(|existing| existing == &package) {
            packages.push(package);
        }
    }
}

/// Estimated wall-clock cost of one provisioning stage.
pub(super) fn stage_estimate(plan: &ProvisionPlan) -> Vec<(Stage, Duration)> {
    let mut stages = vec![
        (Stage::Prepare, Duration::from_secs(5)),
        (Stage::Grow, Duration::from_secs(8)),
        (Stage::Network, Duration::from_secs(15)),
        (Stage::AptUpdate, Duration::from_secs(60)),
        (
            Stage::Packages,
            Duration::from_secs(20 + 3 * plan.packages.len() as u64),
        ),
    ];
    if !plan.profiles.is_empty() {
        stages.push((
            Stage::Toolchains,
            Duration::from_secs(30 + 30 * plan.toolchain_commands.len() as u64),
        ));
    }
    if plan.needs_node {
        stages.push((Stage::Node, Duration::from_secs(60)));
    }
    if !plan.commands.is_empty() {
        stages.push((
            Stage::Harness,
            Duration::from_secs(45 + 20 * plan.commands.len() as u64),
        ));
    }
    stages
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preset_packages_cannot_be_dropped_by_extra_selection() {
        let plan = ProvisionPlan::new(Harness::Opencode, &["git".into()]).unwrap();
        assert!(plan.packages.iter().any(|package| package == "nodejs"));
        assert!(plan.needs_node);
        assert!(
            plan.commands
                .iter()
                .any(|command| command.contains("@opencode/cli"))
        );
        assert!(
            plan.commands
                .iter()
                .any(|command| command.contains("opencode-ai"))
        );
    }

    #[test]
    fn shell_preset_has_no_harness_command() {
        let plan = ProvisionPlan::new(Harness::Shell, &[]).unwrap();
        assert!(plan.commands.is_empty());
        assert!(!plan.needs_node);
        assert!(!plan.script().contains("npm install"));
    }

    #[test]
    fn extra_packages_are_union_deduped() {
        let plan = ProvisionPlan::new(Harness::Aider, &["git".into(), "jq".into()]).unwrap();
        assert_eq!(
            plan.packages
                .iter()
                .filter(|package| *package == "git")
                .count(),
            1
        );
        assert_eq!(
            plan.packages
                .iter()
                .filter(|package| *package == "jq")
                .count(),
            1
        );
    }

    #[test]
    fn rejects_shell_metacharacters_in_package_names() {
        for bad in ["git;reboot", "$(id)", "git\napt", "-oops", "a b"] {
            assert!(
                ProvisionPlan::new(Harness::Shell, &[bad.to_string()]).is_err(),
                "{bad:?} must be rejected"
            );
        }
    }

    #[test]
    fn package_changes_update_the_provisioned_package_set() {
        let base = ProvisionPlan::new(Harness::Opencode, &[]).unwrap();
        let extra = ProvisionPlan::new(Harness::Opencode, &["tmux".into()]).unwrap();
        assert_ne!(base.package_hash(), extra.package_hash());
        let script = extra.script();
        assert!(script.contains(&extra.package_hash()), "{script}");
        assert!(
            script.contains("harness already installed; package list updated"),
            "{script}"
        );
    }

    #[test]
    fn package_hash_is_deterministic_and_order_insensitive() {
        let a = ProvisionPlan::new(Harness::Shell, &["tmux".into(), "htop".into()]).unwrap();
        let b = ProvisionPlan::new(Harness::Shell, &["tmux".into(), "htop".into()]).unwrap();
        assert_eq!(a.package_hash(), b.package_hash());
        assert_eq!(a.package_hash().len(), 16);
        assert!(a.package_hash().chars().all(|ch| ch.is_ascii_hexdigit()));

        let reordered =
            ProvisionPlan::new(Harness::Shell, &["htop".into(), "tmux".into()]).unwrap();
        assert_eq!(
            a.package_hash(),
            reordered.package_hash(),
            "the package set is hashed independent of its order"
        );
    }

    #[test]
    fn profile_slugs_are_hashed_independent_of_their_order() {
        let mut a = ProvisionPlan::new(Harness::Shell, &[]).unwrap();
        a.profiles = vec!["rust".into(), "python".into()];
        let mut b = ProvisionPlan::new(Harness::Shell, &[]).unwrap();
        b.profiles = vec!["python".into(), "rust".into()];
        assert_eq!(a.package_hash(), b.package_hash());
        assert_eq!(a.profile_hash(), b.profile_hash());
    }

    #[test]
    fn toolchain_command_bodies_change_both_fingerprints() {
        let mut plan = ProvisionPlan::new(Harness::Shell, &[]).unwrap();
        plan.profiles = vec!["rust".into()];
        plan.toolchain_commands = vec!["echo old-toolchain".into()];
        let package_hash = plan.package_hash();
        let profile_hash = plan.profile_hash();

        // Same slug, same package set, only the command body changed. Reusing
        // the old fingerprint would leave the guest on the old toolchain.
        plan.toolchain_commands = vec!["echo new-toolchain".into()];
        assert_ne!(package_hash, plan.package_hash());
        assert_ne!(profile_hash, plan.profile_hash());
    }

    #[test]
    fn harness_command_bodies_change_the_provision_fingerprint() {
        let mut plan = ProvisionPlan::new(Harness::Shell, &[]).unwrap();
        plan.commands = vec!["npm install -g @opencode/cli@1.0.0".into()];
        let before = plan.package_hash();
        plan.commands = vec!["npm install -g @opencode/cli@2.0.0".into()];
        assert_ne!(before, plan.package_hash());
    }

    #[test]
    fn package_only_changes_keep_the_profile_hash() {
        let base = ProvisionPlan::new(Harness::Opencode, &[]).unwrap();
        let extra = ProvisionPlan::new(Harness::Opencode, &["tmux".into()]).unwrap();
        assert_ne!(base.package_hash(), extra.package_hash());
        assert_eq!(
            base.profile_hash(),
            extra.profile_hash(),
            "the toolchain stage is unchanged when only the packages changed"
        );

        let dir = tempfile::tempdir().unwrap();
        let config = config(dir.path());
        let rust = ProvisionPlan::for_vm(&config, &vm(&["rust"])).unwrap();
        let rust_python = ProvisionPlan::for_vm(&config, &vm(&["rust", "python"])).unwrap();
        assert_ne!(rust.profile_hash(), rust_python.profile_hash());
    }

    #[test]
    fn a_state_version_bump_invalidates_every_fingerprint() {
        let packages = vec!["git".to_string()];
        let sections: &[(&str, &[String])] = &[("packages", &packages)];
        assert_ne!(
            fingerprint_with_version(PROVISION_STATE_VERSION, sections),
            fingerprint_with_version(PROVISION_STATE_VERSION - 1, sections),
            "bumping PROVISION_STATE_VERSION must change every digest so existing VMs re-provision"
        );
    }

    #[test]
    fn package_names_are_length_bounded_and_may_not_lead_with_a_dash() {
        let longest = "a".repeat(64);
        assert!(ProvisionPlan::new(Harness::Shell, &[longest]).is_ok());
        assert!(ProvisionPlan::new(Harness::Shell, &["a".repeat(65)]).is_err());
        assert!(ProvisionPlan::new(Harness::Shell, &["-oops".into()]).is_err());

        for good in ["git", "python3-dev", "libssl3.0", "g++", "foo_bar"] {
            assert!(
                ProvisionPlan::new(Harness::Shell, &[good.into()]).is_ok(),
                "{good:?} must be accepted"
            );
        }
    }

    #[test]
    fn stage_estimates_follow_the_plan() {
        let shell = ProvisionPlan::new(Harness::Shell, &[]).unwrap();
        let shell_stages: Vec<_> = stage_estimate(&shell)
            .into_iter()
            .map(|(stage, _)| stage)
            .collect();
        assert_eq!(
            shell_stages,
            vec![
                Stage::Prepare,
                Stage::Grow,
                Stage::Network,
                Stage::AptUpdate,
                Stage::Packages
            ]
        );

        let opencode = ProvisionPlan::new(Harness::Opencode, &[]).unwrap();
        let opencode_stages: Vec<_> = stage_estimate(&opencode)
            .into_iter()
            .map(|(stage, _)| stage)
            .collect();
        assert!(opencode_stages.contains(&Stage::Node));
        assert_eq!(opencode_stages.last(), Some(&Stage::Harness));
        let total = |plan: &ProvisionPlan| {
            stage_estimate(plan)
                .iter()
                .map(|(_, duration)| duration.as_secs())
                .sum::<u64>()
        };
        assert!(total(&opencode) > total(&shell));
    }

    fn config(dir: &std::path::Path) -> Config {
        let config = Config {
            profiles_dir: dir.join("profiles"),
            vms_dir: dir.join("vms"),
            projects_root: dir.join("projects"),
            ..Config::default()
        };
        std::fs::create_dir_all(&config.profiles_dir).unwrap();
        config
    }

    fn vm(profiles: &[&str]) -> VmConfig {
        VmConfig {
            name: "demo".into(),
            profiles: profiles.iter().map(|slug| slug.to_string()).collect(),
            ..VmConfig::default()
        }
    }

    #[test]
    fn for_vm_unions_preset_profile_and_extra_packages() {
        let dir = tempfile::tempdir().unwrap();
        let mut config = config(dir.path());
        config.extra_packages = vec!["htop".into()];
        let mut target = vm(&["rust", "svelte"]);
        target.extra_packages = vec!["tmux".into()];

        let plan = ProvisionPlan::for_vm(&config, &target).unwrap();
        assert!(plan.packages.iter().any(|p| p == "build-essential"));
        assert!(plan.packages.iter().any(|p| p == "nodejs"));
        assert!(plan.packages.iter().any(|p| p == "tmux"));
        assert!(plan.packages.iter().any(|p| p == "htop"));
        assert_eq!(
            plan.packages
                .iter()
                .filter(|package| *package == "nodejs")
                .count(),
            1
        );
        assert!(plan.needs_node);
        assert_eq!(plan.profiles, vec!["rust", "node", "svelte"]);
        assert!(plan.toolchain_commands.iter().any(|c| c.contains("rustup")));
        assert!(plan.toolchain_commands.iter().any(|c| c.contains("sv")));
    }

    #[test]
    fn config_changes_change_the_package_hash() {
        let dir = tempfile::tempdir().unwrap();
        let config = config(dir.path());
        let rust = ProvisionPlan::for_vm(&config, &vm(&["rust"])).unwrap();
        let rust_python = ProvisionPlan::for_vm(&config, &vm(&["rust", "python"])).unwrap();
        assert_ne!(rust.package_hash(), rust_python.package_hash());
        assert!(rust.profiles.contains(&"rust".to_string()));
        assert!(rust.toolchain_commands.iter().any(|c| c.contains("rustup")));
        assert!(
            rust_python
                .toolchain_commands
                .iter()
                .any(|c| c.contains("hegn-uv"))
        );
    }

    #[test]
    fn user_config_packages_reach_the_plan() {
        let dir = tempfile::tempdir().unwrap();
        let config = config(dir.path());
        let store = ProfileStore::new(&config);
        std::fs::create_dir_all(store.configs_dir()).unwrap();
        std::fs::write(
            store.config_path("zig"),
            b"version = 1\npackages = [\"zig\"]\n",
        )
        .unwrap();

        let plan = ProvisionPlan::for_vm(&config, &vm(&["zig"])).unwrap();
        assert!(plan.packages.iter().any(|p| p == "zig"));
        assert_eq!(plan.profiles, vec!["zig"]);
        assert!(plan.toolchain_commands.is_empty());
    }

    #[test]
    fn stage_estimates_include_toolchains() {
        let dir = tempfile::tempdir().unwrap();
        let config = config(dir.path());
        let plan = ProvisionPlan::for_vm(&config, &vm(&["rust"])).unwrap();
        let stages: Vec<_> = stage_estimate(&plan)
            .into_iter()
            .map(|(stage, _)| stage)
            .collect();
        let packages = stages.iter().position(|stage| *stage == Stage::Packages);
        let toolchains = stages.iter().position(|stage| *stage == Stage::Toolchains);
        assert!(packages.is_some() && toolchains.is_some());
        assert!(packages < toolchains);
    }
}
