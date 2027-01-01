//! Profile payload types: the on-disk TOML schema, the exported share and the
//! reports returned by the skill sync commands.

use std::collections::BTreeMap;
use std::path::PathBuf;

use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};

use hegn_config::{Harness, safe_package_name};

use super::MAX_UPDATE_COMMANDS;
use super::PROFILE_VERSION;
use super::template::default_skills;
use super::validate::{
    validate_env, validate_guest_path, validate_mode, validate_source, validate_update_command,
};

/// A file or directory copied from the host into the guest.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProfileFile {
    /// Host path. `~` expands to the user's home directory.
    pub source: PathBuf,
    /// Absolute guest path. Only user/config locations are accepted.
    pub target: String,
    /// Guest mode such as `"0600"`. Defaults are chosen from the source type.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<String>,
}

/// A host skill directory copied into the guest.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProfileSkill {
    /// Host skill directory. `~` expands to the user's home directory.
    pub source: PathBuf,
    /// Absolute guest directory. The guest target links to the per-VM
    /// copy, never to the host directory.
    pub target: String,
    /// Permit `hegn skills sync-back` to copy guest changes to the host.
    #[serde(default = "default_true")]
    pub sync_back: bool,
}

fn default_true() -> bool {
    true
}

/// A per-harness guest profile.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Profile {
    pub version: u32,
    /// Extra apt packages installed on first boot, on top of the harness preset.
    pub packages: Vec<String>,
    /// Host files copied into the guest on every start.
    pub files: Vec<ProfileFile>,
    /// Host skill directories copied into the guest.
    pub skills: Vec<ProfileSkill>,
    /// Environment variables exported to login shells and the agent process.
    pub environment: BTreeMap<String, String>,
    /// Shell commands that update this profile's toolchain inside the guest.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub update: Vec<String>,
}

impl Default for Profile {
    fn default() -> Self {
        Self {
            version: PROFILE_VERSION,
            packages: Vec::new(),
            files: Vec::new(),
            skills: Vec::new(),
            environment: BTreeMap::new(),
            update: Vec::new(),
        }
    }
}

impl Profile {
    /// Default profile for a harness. Only skill locations are pre-filled;
    /// configuration files stay commented out in the generated templates so a
    /// missing file never breaks a start.
    pub fn for_harness(harness: Harness) -> Self {
        Self {
            skills: default_skills(harness),
            ..Self::default()
        }
    }

    /// Validate every value before it reaches a root-owned guest script.
    pub fn validate(&self) -> Result<()> {
        if self.version != PROFILE_VERSION {
            bail!(
                "unsupported profile version {} (expected {PROFILE_VERSION})",
                self.version
            );
        }
        for package in &self.packages {
            if !safe_package_name(package) {
                bail!("invalid package name in profile: {package:?}");
            }
        }
        for file in &self.files {
            validate_source(&file.source)?;
            validate_guest_path(&file.target)?;
            if let Some(mode) = &file.mode {
                validate_mode(mode)?;
            }
        }
        for skill in &self.skills {
            validate_source(&skill.source)?;
            validate_guest_path(&skill.target)?;
        }
        for (name, value) in &self.environment {
            validate_env(name, value)?;
        }
        if self.update.len() > MAX_UPDATE_COMMANDS {
            bail!(
                "profile has too many update commands ({} > {MAX_UPDATE_COMMANDS})",
                self.update.len()
            );
        }
        for command in &self.update {
            validate_update_command(command)?;
        }
        Ok(())
    }

    /// A stable digest of everything that changes the guest-facing payload.
    pub(super) fn manifest_id(&self, profiles: &[String], manifest: &str, env: &str) -> String {
        use sha2::{Digest, Sha256};
        let mut hasher = Sha256::new();
        hasher.update(PROFILE_VERSION.to_le_bytes());
        for profile in profiles {
            hasher.update(profile.as_bytes());
            hasher.update([0u8]);
        }
        hasher.update(manifest.as_bytes());
        hasher.update(env.as_bytes());
        hex::encode(hasher.finalize())
    }
}

/// The exported profile share.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProfileShare {
    /// Host directory exported through a second `virtiofsd`.
    pub bundle_dir: PathBuf,
    /// Hash of the manifest and environment file, used by the cloud-init id.
    pub manifest_id: String,
}

/// Result of preparing a profile for a VM start.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ProfilePlan {
    /// Packages contributed by the profile.
    pub packages: Vec<String>,
    /// Share to attach, if the profile actually carries files, skills or env.
    pub share: Option<ProfileShare>,
    /// Non-fatal problems (missing optional sources, skipped symlinks, …).
    pub warnings: Vec<String>,
}

/// Report from `hegn skills sync`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncReport {
    #[serde(alias = "instance")]
    pub vm: String,
    #[serde(default, with = "hegn_config::harness_serde")]
    pub harness: Option<Harness>,
    pub sources: usize,
    pub copied_files: usize,
    pub warnings: Vec<String>,
}

/// Report from `hegn skills sync-back`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncBackReport {
    #[serde(alias = "instance")]
    pub vm: String,
    #[serde(default, with = "hegn_config::harness_serde")]
    pub harness: Option<Harness>,
    pub copied_files: usize,
    pub skipped_files: usize,
    pub dry_run: bool,
    pub warnings: Vec<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sync_reports_serialize_vm_and_read_the_legacy_instance_alias() {
        let legacy =
            r#"{"instance":"demo","harness":"shell","sources":0,"copied_files":0,"warnings":[]}"#;
        let report: SyncReport = serde_json::from_str(legacy).unwrap();
        assert_eq!(report.vm, "demo");
        assert_eq!(report.harness, None);

        let json = serde_json::to_value(&report).unwrap();
        assert_eq!(json["vm"], "demo");
        assert_eq!(json["harness"], "none");
        assert!(json.get("instance").is_none());

        let back_legacy = r#"{"instance":"demo","harness":"shell","copied_files":0,"skipped_files":0,"dry_run":false,"warnings":[]}"#;
        let back: SyncBackReport = serde_json::from_str(back_legacy).unwrap();
        assert_eq!(back.harness, None);
        assert_eq!(serde_json::to_value(&back).unwrap()["harness"], "none");
    }

    #[test]
    fn sync_reports_round_trip_some_and_no_harness() {
        for harness in [None, Some(Harness::Opencode)] {
            let report = SyncReport {
                vm: "demo".into(),
                harness,
                sources: 1,
                copied_files: 2,
                warnings: vec!["warn".into()],
            };
            let json = serde_json::to_string(&report).unwrap();
            let parsed: SyncReport = serde_json::from_str(&json).unwrap();
            assert_eq!(parsed, report);
            let expected = harness.map(Harness::slug).unwrap_or("none");
            assert_eq!(serde_json::to_value(&report).unwrap()["harness"], expected);

            let back = SyncBackReport {
                vm: "demo".into(),
                harness,
                copied_files: 1,
                skipped_files: 2,
                dry_run: false,
                warnings: vec![],
            };
            let json = serde_json::to_string(&back).unwrap();
            let parsed: SyncBackReport = serde_json::from_str(&json).unwrap();
            assert_eq!(parsed, back);
            assert_eq!(serde_json::to_value(&back).unwrap()["harness"], expected);
        }
    }

    #[test]
    fn manifest_id_changes_with_the_payload() {
        let profile = Profile::default();
        let a = profile.manifest_id(&[], "f\t0\t/x\t0600\n", "");
        let b = profile.manifest_id(&[], "f\t1\t/x\t0600\n", "");
        assert_ne!(a, b);
        let rust = profile.manifest_id(&["rust".into()], "", "");
        let python = profile.manifest_id(&["python".into()], "", "");
        assert_ne!(rust, python, "the config list changes the bundle id");
        let env = profile.manifest_id(&[], "", "export TOKEN='a'\0set -gx TOKEN 'a'");
        let changed_fish = profile.manifest_id(&[], "", "export TOKEN='a'\0set -gx TOKEN 'b'");
        assert_ne!(
            env, changed_fish,
            "the fish environment changes the bundle id too"
        );
        assert_eq!(a.len(), 64);
    }
}
