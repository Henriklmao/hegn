//! Deterministic per-VM update plan.
//!
//! The guest helper is generated from static plan values only: the harness
//! manager/package, the toolchain update commands from the resolved profiles
//! and a stable plan id. Request ids, selections and other runtime values are
//! never interpolated into the generated script.

use anyhow::Result;
use hegn_config::vm::VmConfig;
use hegn_config::{Config, Harness};

use crate::profile::ProfileStore;

/// Path of the generated guest update helper.
pub const UPDATE_SCRIPT_PATH: &str = "/usr/local/sbin/hegn-update";
/// Optional systemd unit path for the update helper.
pub const UPDATE_SERVICE_PATH: &str = "/etc/systemd/system/hegn-update.service";
/// Name of the systemd unit that runs the update helper.
pub const UPDATE_SERVICE_NAME: &str = "hegn-update.service";

/// How the selected harness is installed and updated inside the guest.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HarnessManager {
    Npm {
        package: &'static str,
        /// Previous package name still accepted for installed-version
        /// detection on VMs provisioned before a package rename.
        legacy_package: Option<&'static str>,
    },
    Pip {
        package: &'static str,
    },
    Manual,
}

/// Harness part of an update plan.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HarnessRecipe {
    pub harness: Harness,
    pub manager: HarnessManager,
    pub command: &'static str,
}

impl HarnessRecipe {
    fn manager_kind(&self) -> &'static str {
        match self.manager {
            HarnessManager::Npm { .. } => "npm",
            HarnessManager::Pip { .. } => "pip",
            HarnessManager::Manual => "manual",
        }
    }

    fn package(&self) -> &'static str {
        match self.manager {
            HarnessManager::Npm { package, .. } | HarnessManager::Pip { package } => package,
            HarnessManager::Manual => "",
        }
    }

    fn legacy_package(&self) -> &'static str {
        match self.manager {
            HarnessManager::Npm {
                legacy_package: Some(package),
                ..
            } => package,
            _ => "",
        }
    }
}

/// How the guest detects whether a toolchain update is available.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolchainCheck {
    Rustup,
    Uv,
    NpmSvelte,
    None,
}

impl ToolchainCheck {
    fn as_str(self) -> &'static str {
        match self {
            Self::Rustup => "rustup",
            Self::Uv => "uv",
            Self::NpmSvelte => "npm-svelte",
            Self::None => "none",
        }
    }
}

/// Toolchain part of an update plan.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolchainRecipe {
    pub slug: String,
    pub check: ToolchainCheck,
    pub commands: Vec<String>,
}

/// Everything the guest update helper needs for one VM.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpdatePlan {
    pub harness: Option<HarnessRecipe>,
    pub toolchains: Vec<ToolchainRecipe>,
    pub plan_id: String,
}

impl UpdatePlan {
    /// Build the deterministic update plan for a VM configuration.
    pub fn for_vm(config: &Config, vm: &VmConfig) -> Result<Self> {
        let harness = harness_recipe(vm.harness);
        let store = ProfileStore::new(config);
        let resolved = store.resolve(vm)?;
        let mut toolchains = Vec::new();
        for slug in resolved.configs() {
            let profile = store.load_named(&slug)?;
            if profile.update.is_empty() {
                continue;
            }
            let check = match slug.as_str() {
                "rust" => ToolchainCheck::Rustup,
                "python" | "ml" => ToolchainCheck::Uv,
                "svelte" => ToolchainCheck::NpmSvelte,
                _ => ToolchainCheck::None,
            };
            toolchains.push(ToolchainRecipe {
                slug,
                check,
                commands: profile.update,
            });
        }
        let mut plan = Self {
            harness,
            toolchains,
            plan_id: String::new(),
        };
        plan.plan_id = compute_plan_id(&plan);
        Ok(plan)
    }

    pub fn plan_id(&self) -> &str {
        &self.plan_id
    }

    /// Alias for [`Self::plan_id`], kept for callers that compare plan hashes.
    pub fn plan_hash(&self) -> &str {
        &self.plan_id
    }

    /// The complete guest helper script installed at [`UPDATE_SCRIPT_PATH`].
    pub fn script(&self) -> String {
        super::script::render_script(self)
    }

    /// The systemd unit installed at [`UPDATE_SERVICE_PATH`].
    pub fn systemd_unit(&self) -> String {
        super::script::render_systemd_unit()
    }
}

fn harness_recipe(harness: Option<Harness>) -> Option<HarnessRecipe> {
    let harness = harness?;
    let manager = match harness {
        Harness::Opencode => HarnessManager::Npm {
            package: "@opencode/cli",
            legacy_package: Some("opencode-ai"),
        },
        Harness::ClaudeCode => HarnessManager::Npm {
            package: "@anthropic-ai/claude-code",
            legacy_package: None,
        },
        Harness::Codex => HarnessManager::Npm {
            package: "@openai/codex",
            legacy_package: None,
        },
        Harness::Pi => HarnessManager::Npm {
            package: "@earendil-works/pi-coding-agent",
            legacy_package: None,
        },
        Harness::GeminiCli => HarnessManager::Npm {
            package: "@google/gemini-cli",
            legacy_package: None,
        },
        Harness::Aider => HarnessManager::Pip {
            package: "aider-chat",
        },
        Harness::PrimeAgent => HarnessManager::Manual,
    };
    Some(HarnessRecipe {
        harness,
        manager,
        command: harness.command(),
    })
}

fn canonical_description(plan: &UpdatePlan) -> String {
    let mut out = String::from("hegn-update-plan\0v2\0");
    match &plan.harness {
        Some(recipe) => {
            out.push_str("harness\0");
            out.push_str(recipe.harness.slug());
            out.push('\0');
            out.push_str(recipe.manager_kind());
            out.push('\0');
            out.push_str(recipe.package());
            out.push('\0');
            out.push_str(recipe.legacy_package());
            out.push('\0');
            out.push_str(recipe.command);
            out.push('\n');
        }
        None => out.push_str("harness\0none\n"),
    }
    for recipe in &plan.toolchains {
        out.push_str("toolchain\0");
        out.push_str(&recipe.slug);
        out.push('\0');
        out.push_str(recipe.check.as_str());
        out.push('\0');
        for command in &recipe.commands {
            out.push_str(command);
            out.push('\0');
        }
        out.push('\n');
    }
    out
}

fn compute_plan_id(plan: &UpdatePlan) -> String {
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    hasher.update(canonical_description(plan).as_bytes());
    hex::encode(hasher.finalize())
}

#[cfg(test)]
mod tests {
    use super::*;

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

    fn vm(harness: Option<Harness>, profiles: &[&str]) -> VmConfig {
        VmConfig {
            name: "demo".into(),
            harness,
            profiles: profiles.iter().map(|slug| slug.to_string()).collect(),
            ..VmConfig::default()
        }
    }

    #[test]
    fn no_harness_has_no_recipe_and_cli_harnesses_map_to_their_managers() {
        let dir = tempfile::tempdir().unwrap();
        let config = config(dir.path());

        let none = UpdatePlan::for_vm(&config, &vm(None, &[])).unwrap();
        assert!(none.harness.is_none());
        let script = none.script();
        assert!(script.contains("HARNESS_MANAGER=none"), "{script}");

        let opencode = UpdatePlan::for_vm(&config, &vm(Some(Harness::Opencode), &[])).unwrap();
        let harness = opencode.harness.expect("opencode recipe");
        assert_eq!(harness.command, "opencode");
        assert_eq!(
            harness.manager,
            HarnessManager::Npm {
                package: "@opencode/cli",
                legacy_package: Some("opencode-ai"),
            }
        );

        let claude = UpdatePlan::for_vm(&config, &vm(Some(Harness::ClaudeCode), &[])).unwrap();
        assert_eq!(
            claude.harness.unwrap().manager,
            HarnessManager::Npm {
                package: "@anthropic-ai/claude-code",
                legacy_package: None,
            }
        );
        let codex = UpdatePlan::for_vm(&config, &vm(Some(Harness::Codex), &[])).unwrap();
        assert_eq!(
            codex.harness.unwrap().manager,
            HarnessManager::Npm {
                package: "@openai/codex",
                legacy_package: None,
            }
        );
        let pi = UpdatePlan::for_vm(&config, &vm(Some(Harness::Pi), &[])).unwrap();
        assert_eq!(
            pi.harness.unwrap().manager,
            HarnessManager::Npm {
                package: "@earendil-works/pi-coding-agent",
                legacy_package: None,
            }
        );
        let gemini = UpdatePlan::for_vm(&config, &vm(Some(Harness::GeminiCli), &[])).unwrap();
        assert_eq!(
            gemini.harness.unwrap().manager,
            HarnessManager::Npm {
                package: "@google/gemini-cli",
                legacy_package: None,
            }
        );
        let aider = UpdatePlan::for_vm(&config, &vm(Some(Harness::Aider), &[])).unwrap();
        assert_eq!(
            aider.harness.unwrap().manager,
            HarnessManager::Pip {
                package: "aider-chat"
            }
        );
        let prime = UpdatePlan::for_vm(&config, &vm(Some(Harness::PrimeAgent), &[])).unwrap();
        assert_eq!(prime.harness.unwrap().manager, HarnessManager::Manual);
    }

    #[test]
    fn rust_profile_adds_toolchain_commands_and_custom_profiles_keep_their_update() {
        let dir = tempfile::tempdir().unwrap();
        let config = config(dir.path());
        let rust = UpdatePlan::for_vm(&config, &vm(None, &["rust"])).unwrap();
        assert_eq!(rust.toolchains.len(), 1);
        assert_eq!(rust.toolchains[0].slug, "rust");
        assert_eq!(rust.toolchains[0].check, ToolchainCheck::Rustup);
        assert!(
            rust.toolchains[0]
                .commands
                .iter()
                .any(|c| c.contains("rustup update stable"))
        );

        let store = ProfileStore::new(&config);
        std::fs::create_dir_all(store.configs_dir()).unwrap();
        std::fs::write(
            store.config_path("custom"),
            b"version = 1\nupdate = [\"echo custom-update\"]\n",
        )
        .unwrap();
        let custom = UpdatePlan::for_vm(&config, &vm(None, &["custom"])).unwrap();
        assert_eq!(custom.toolchains.len(), 1);
        assert_eq!(custom.toolchains[0].slug, "custom");
        assert_eq!(custom.toolchains[0].check, ToolchainCheck::None);
        assert_eq!(custom.toolchains[0].commands, vec!["echo custom-update"]);
    }

    #[test]
    fn plan_id_is_deterministic_and_changes_with_commands() {
        let dir = tempfile::tempdir().unwrap();
        let config = config(dir.path());
        let first = UpdatePlan::for_vm(&config, &vm(Some(Harness::Opencode), &["rust"])).unwrap();
        let second = UpdatePlan::for_vm(&config, &vm(Some(Harness::Opencode), &["rust"])).unwrap();
        assert_eq!(first.plan_id(), second.plan_id());
        assert_eq!(first.plan_hash(), first.plan_id());
        assert_eq!(first.plan_id().len(), 64);
        assert!(first.plan_id().chars().all(|ch| ch.is_ascii_hexdigit()));

        let mut changed = first.clone();
        changed.toolchains[0].commands = vec!["echo changed".into()];
        let new_id = compute_plan_id(&changed);
        assert_ne!(first.plan_id(), new_id);
        changed.plan_id = new_id;
        assert!(changed.script().contains(&changed.plan_id));

        let mut harness_changed = first.clone();
        harness_changed.harness.as_mut().unwrap().command = "other";
        assert_ne!(first.plan_id(), compute_plan_id(&harness_changed));
    }
}
