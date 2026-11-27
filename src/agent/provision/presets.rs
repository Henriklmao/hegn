//! Harness presets: the provision plan, its markers and per-stage estimates.
//!
//! The preset packages always win: selecting `git` for OpenCode cannot
//! accidentally omit Node.js or the CLI itself. User-supplied packages are
//! data: they are validated before they reach the generated script.

use std::time::Duration;

use anyhow::{Result, bail};

use crate::agent::profile::ProfileStore;
use crate::config::{Config, Harness, presets, safe_package_name};
use crate::vm::config::VmConfig;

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

    /// Marker for the exact package set, so adding a profile package later
    /// installs it without re-running the harness installer.
    pub fn package_marker() -> &'static str {
        "/var/lib/hegn/provisioned-packages"
    }

    /// Marker for the effective toolchain config list.
    pub fn profile_marker() -> &'static str {
        "/var/lib/hegn/provisioned-profiles"
    }

    /// Stable digest of the apt package list and the config slugs.
    pub fn package_hash(&self) -> String {
        use sha2::{Digest, Sha256};
        let mut packages = self.packages.clone();
        packages.sort();
        let mut profiles = self.profiles.clone();
        profiles.sort();
        let mut hasher = Sha256::new();
        hasher.update(packages.join("\n").as_bytes());
        hasher.update(b"\0");
        hasher.update(profiles.join("\n").as_bytes());
        hex::encode(&hasher.finalize()[..8])
    }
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
