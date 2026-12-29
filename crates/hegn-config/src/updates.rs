//! Automatic guest update policy: global defaults and per-VM overrides.

use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};

const MIN_CHECK_INTERVAL_HOURS: u32 = 1;
const MAX_CHECK_INTERVAL_HOURS: u32 = 720;
const MIN_BACKUP_KEEP: u32 = 1;
const MAX_BACKUP_KEEP: u32 = 5;

/// When hegn checks for and applies guest updates.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum UpdateMode {
    /// Never check for updates automatically.
    Off,
    /// Check for updates and ask before applying them.
    #[default]
    Prompt,
    /// Check for and apply security updates without prompting.
    Security,
}

impl UpdateMode {
    pub const ALL: [Self; 3] = [Self::Off, Self::Prompt, Self::Security];

    /// Stable TOML/CLI spelling.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Prompt => "prompt",
            Self::Security => "security",
        }
    }

    /// Human-readable label for settings UIs.
    pub fn label(self) -> &'static str {
        match self {
            Self::Off => "Off",
            Self::Prompt => "Prompt",
            Self::Security => "Security only",
        }
    }
}

/// How a VM is backed up before updates are applied.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum BackupMode {
    /// Copy-on-write reflink snapshot; requires a reflink-capable filesystem.
    #[default]
    Reflink,
    /// Skip the pre-update backup.
    #[serde(rename = "none")]
    None,
}

impl BackupMode {
    pub const ALL: [Self; 2] = [Self::Reflink, Self::None];

    /// Stable TOML/CLI spelling.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Reflink => "reflink",
            Self::None => "none",
        }
    }
}

/// Global automatic-update policy from `config.toml`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct UpdateConfig {
    /// Whether updates run automatically, prompt, or stay off.
    pub mode: UpdateMode,
    /// Hours between update checks.
    pub check_interval_hours: u32,
    /// Ask before applying updates when attaching to a VM.
    pub prompt_on_attach: bool,
    /// Backup strategy used before applying updates.
    pub backup: BackupMode,
    /// Number of pre-update backups kept per VM.
    pub backup_keep: u32,
    /// Allow major-version guest upgrades.
    pub allow_major: bool,
}

impl Default for UpdateConfig {
    fn default() -> Self {
        Self {
            mode: UpdateMode::Prompt,
            check_interval_hours: 24,
            prompt_on_attach: true,
            backup: BackupMode::Reflink,
            backup_keep: 1,
            allow_major: false,
        }
    }
}

impl UpdateConfig {
    /// Validate ranges of the update policy.
    ///
    /// # Errors
    ///
    /// Returns an error if `check_interval_hours` is outside `1..=720` or
    /// `backup_keep` is outside `1..=5`.
    pub fn validate(&self) -> Result<()> {
        validate_check_interval_hours(self.check_interval_hours, "updates")?;
        if !(MIN_BACKUP_KEEP..=MAX_BACKUP_KEEP).contains(&self.backup_keep) {
            bail!(
                "updates.backup_keep must be between {MIN_BACKUP_KEEP} and {MAX_BACKUP_KEEP} (got {})",
                self.backup_keep
            );
        }
        Ok(())
    }

    /// Resolve the effective policy for a VM, layering its overrides on top of
    /// the global defaults. `None` yields the global policy unchanged.
    pub fn resolve(&self, vm: Option<&VmUpdates>) -> EffectiveUpdates {
        EffectiveUpdates {
            mode: vm.and_then(|vm| vm.mode).unwrap_or(self.mode),
            check_interval_hours: vm
                .and_then(|vm| vm.check_interval_hours)
                .unwrap_or(self.check_interval_hours),
            prompt_on_attach: self.prompt_on_attach,
            backup: self.backup,
            backup_keep: self.backup_keep,
            allow_major: self.allow_major,
        }
    }
}

/// Per-VM overrides stored in `vm.toml`. Unset fields inherit the global
/// [`UpdateConfig`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
pub struct VmUpdates {
    /// Override the global update mode.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mode: Option<UpdateMode>,
    /// Override the global check interval in hours.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub check_interval_hours: Option<u32>,
}

impl VmUpdates {
    /// Validate the override values that are set.
    ///
    /// # Errors
    ///
    /// Returns an error if `check_interval_hours` is set and outside `1..=720`.
    pub fn validate(&self) -> Result<()> {
        if let Some(hours) = self.check_interval_hours {
            validate_check_interval_hours(hours, "VM updates")?;
        }
        Ok(())
    }
}

/// Fully resolved update policy for one VM.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EffectiveUpdates {
    pub mode: UpdateMode,
    pub check_interval_hours: u32,
    pub prompt_on_attach: bool,
    pub backup: BackupMode,
    pub backup_keep: u32,
    pub allow_major: bool,
}

fn validate_check_interval_hours(hours: u32, scope: &str) -> Result<()> {
    if !(MIN_CHECK_INTERVAL_HOURS..=MAX_CHECK_INTERVAL_HOURS).contains(&hours) {
        bail!(
            "{scope}.check_interval_hours must be between {MIN_CHECK_INTERVAL_HOURS} and \
             {MAX_CHECK_INTERVAL_HOURS} (got {hours})"
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Config;

    #[test]
    fn defaults_match_the_documented_policy() {
        let updates = UpdateConfig::default();
        assert_eq!(updates.mode, UpdateMode::Prompt);
        assert_eq!(updates.check_interval_hours, 24);
        assert!(updates.prompt_on_attach);
        assert_eq!(updates.backup, BackupMode::Reflink);
        assert_eq!(updates.backup_keep, 1);
        assert!(!updates.allow_major);
        updates.validate().unwrap();

        assert_eq!(Config::default().updates, updates);
    }

    #[test]
    fn update_mode_parses_all_lowercase_values() {
        assert_eq!(UpdateMode::ALL.len(), 3);
        for (wire, mode) in [
            ("off", UpdateMode::Off),
            ("prompt", UpdateMode::Prompt),
            ("security", UpdateMode::Security),
        ] {
            #[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
            struct Doc {
                mode: UpdateMode,
            }

            let parsed: Doc = toml::from_str(&format!("mode = {wire:?}\n")).unwrap();
            assert_eq!(parsed.mode, mode);
            assert_eq!(mode.as_str(), wire);
            assert!(!mode.label().is_empty());
            let encoded = toml::to_string(&parsed).unwrap();
            assert!(encoded.contains(&format!("mode = {wire:?}")), "{encoded}");
        }
    }

    #[test]
    fn backup_mode_parses_all_lowercase_values() {
        assert_eq!(BackupMode::ALL.len(), 2);
        for (wire, backup) in [("reflink", BackupMode::Reflink), ("none", BackupMode::None)] {
            #[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
            struct Doc {
                backup: BackupMode,
            }

            let parsed: Doc = toml::from_str(&format!("backup = {wire:?}\n")).unwrap();
            assert_eq!(parsed.backup, backup);
            assert_eq!(backup.as_str(), wire);
            let encoded = toml::to_string(&parsed).unwrap();
            assert!(encoded.contains(&format!("backup = {wire:?}")), "{encoded}");
        }
    }

    #[test]
    fn updates_table_roundtrips_through_config_toml() {
        let raw = r#"
[updates]
mode = "security"
check_interval_hours = 12
prompt_on_attach = false
backup = "none"
backup_keep = 3
allow_major = true
"#;
        let parsed: Config = toml::from_str(raw).unwrap();
        assert_eq!(
            parsed.updates,
            UpdateConfig {
                mode: UpdateMode::Security,
                check_interval_hours: 12,
                prompt_on_attach: false,
                backup: BackupMode::None,
                backup_keep: 3,
                allow_major: true,
            }
        );

        let encoded = toml::to_string_pretty(&parsed).unwrap();
        assert!(encoded.contains("[updates]"), "{encoded}");
        let reparsed: Config = toml::from_str(&encoded).unwrap();
        assert_eq!(reparsed.updates, parsed.updates);

        let default_encoded = toml::to_string_pretty(&Config::default()).unwrap();
        let default_parsed: Config = toml::from_str(&default_encoded).unwrap();
        assert_eq!(default_parsed.updates, UpdateConfig::default());
    }

    #[test]
    fn unknown_update_keys_are_rejected() {
        let err = toml::from_str::<Config>("[updates]\nsurprise = true\n")
            .unwrap_err()
            .to_string();
        assert!(err.contains("unknown field"), "{err}");

        let err = toml::from_str::<UpdateConfig>("surprise = true\n")
            .unwrap_err()
            .to_string();
        assert!(err.contains("unknown field"), "{err}");

        let err = toml::from_str::<VmUpdates>("surprise = true\n")
            .unwrap_err()
            .to_string();
        assert!(err.contains("unknown field"), "{err}");
    }

    #[test]
    fn validation_bounds_check_interval_hours() {
        for hours in [0, 721, u32::MAX] {
            let updates = UpdateConfig {
                check_interval_hours: hours,
                ..UpdateConfig::default()
            };
            let err = updates.validate().unwrap_err().to_string();
            assert!(err.contains("check_interval_hours"), "{err}");
            assert!(err.contains("between 1 and 720"), "{err}");
            assert!(err.contains(&hours.to_string()), "{err}");
        }
        for hours in [1, 24, 720] {
            let updates = UpdateConfig {
                check_interval_hours: hours,
                ..UpdateConfig::default()
            };
            updates.validate().unwrap();
        }
    }

    #[test]
    fn validation_bounds_backup_keep() {
        for keep in [0, 6, u32::MAX] {
            let updates = UpdateConfig {
                backup_keep: keep,
                ..UpdateConfig::default()
            };
            let err = updates.validate().unwrap_err().to_string();
            assert!(err.contains("backup_keep"), "{err}");
            assert!(err.contains("between 1 and 5"), "{err}");
            assert!(err.contains(&keep.to_string()), "{err}");
        }
        for keep in [1, 5] {
            let updates = UpdateConfig {
                backup_keep: keep,
                ..UpdateConfig::default()
            };
            updates.validate().unwrap();
        }
    }

    #[test]
    fn config_validation_includes_the_update_policy() {
        let config = Config {
            updates: UpdateConfig {
                check_interval_hours: 0,
                ..UpdateConfig::default()
            },
            ..Config::default()
        };
        let err = config.validate().unwrap_err().to_string();
        assert!(err.contains("check_interval_hours"), "{err}");

        let config = Config {
            updates: UpdateConfig {
                backup_keep: 6,
                ..UpdateConfig::default()
            },
            ..Config::default()
        };
        let err = config.validate().unwrap_err().to_string();
        assert!(err.contains("backup_keep"), "{err}");
    }

    #[test]
    fn vm_overrides_layer_on_top_of_global_values() {
        let global = UpdateConfig {
            mode: UpdateMode::Security,
            check_interval_hours: 48,
            prompt_on_attach: false,
            backup: BackupMode::None,
            backup_keep: 4,
            allow_major: true,
        };
        assert_eq!(
            global.resolve(None),
            EffectiveUpdates {
                mode: UpdateMode::Security,
                check_interval_hours: 48,
                prompt_on_attach: false,
                backup: BackupMode::None,
                backup_keep: 4,
                allow_major: true,
            }
        );

        let overrides = VmUpdates {
            mode: Some(UpdateMode::Off),
            check_interval_hours: Some(6),
        };
        assert_eq!(
            global.resolve(Some(&overrides)),
            EffectiveUpdates {
                mode: UpdateMode::Off,
                check_interval_hours: 6,
                prompt_on_attach: false,
                backup: BackupMode::None,
                backup_keep: 4,
                allow_major: true,
            }
        );

        let partial = VmUpdates {
            mode: Some(UpdateMode::Prompt),
            check_interval_hours: None,
        };
        let resolved = global.resolve(Some(&partial));
        assert_eq!(resolved.mode, UpdateMode::Prompt);
        assert_eq!(resolved.check_interval_hours, 48);
    }

    #[test]
    fn vm_override_validation_bounds_check_interval_hours() {
        assert!(VmUpdates::default().validate().is_ok());
        for hours in [0, 721] {
            let overrides = VmUpdates {
                check_interval_hours: Some(hours),
                ..VmUpdates::default()
            };
            let err = overrides.validate().unwrap_err().to_string();
            assert!(err.contains("VM updates.check_interval_hours"), "{err}");
        }
        for hours in [1, 720] {
            let overrides = VmUpdates {
                check_interval_hours: Some(hours),
                ..VmUpdates::default()
            };
            overrides.validate().unwrap();
        }
    }
}
