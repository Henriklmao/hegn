//! Launch configuration schema: the global `[launch]` table and its named
//! commands.
//!
//! Validation rejects reserved or duplicate selectors and refuses command
//! strings that could not be typed into the guest safely.

use std::env;

use anyhow::{Result, bail};
use clap::ValueEnum;
use serde::{Deserialize, Serialize};

/// Where the serial console (and therefore the launched command) is displayed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ValueEnum, Default)]
#[serde(rename_all = "lowercase")]
pub enum Integration {
    /// Prefer herdr, then tmux, then the current terminal.
    #[default]
    Auto,
    /// Keep the command in the TUI's embedded terminal.
    Embedded,
    /// Suspend the TUI and hand the current terminal to `hegn attach`.
    External,
    /// Open a new tmux window running `hegn attach`.
    Tmux,
    /// Open a new herdr tab running `hegn attach`.
    Herdr,
}

impl Integration {
    /// Cyclable order for the project settings/launch pickers.
    pub const ALL: [Self; 5] = [
        Self::Auto,
        Self::Embedded,
        Self::External,
        Self::Tmux,
        Self::Herdr,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Embedded => "embedded",
            Self::External => "external",
            Self::Tmux => "tmux",
            Self::Herdr => "herdr",
        }
    }

    /// One-line explanation for menus and the help screen.
    pub fn description(self) -> &'static str {
        match self {
            Self::Auto => "herdr → tmux → current terminal",
            Self::Embedded => "TUI terminal pane (scrollback)",
            Self::External => "suspend the TUI, attach this terminal",
            Self::Tmux => "new tmux window running hegn attach",
            Self::Herdr => "new herdr tab running hegn attach",
        }
    }

    /// Whether the host can honour this integration right now.
    pub fn available(self) -> bool {
        match self.resolve() {
            Self::Tmux => env::var_os("TMUX").is_some(),
            Self::Herdr => env::var("HERDR_ENV").is_ok_and(|value| value == "1"),
            _ => true,
        }
    }

    /// Resolve [`Integration::Auto`] for the current host session.
    pub fn resolve(self) -> Self {
        match self {
            Self::Auto if env::var("HERDR_ENV").is_ok_and(|value| value == "1") => Self::Herdr,
            Self::Auto if env::var_os("TMUX").is_some() => Self::Tmux,
            Self::Auto => Self::External,
            other => other,
        }
    }
}

/// Built-in selector that resolves to the VM's harness executable.
pub const HARNESS: &str = "harness";
/// Built-in selector that only opens a maintenance shell.
pub const SHELL: &str = "shell";

/// A named command that can be selected from the launcher or CLI.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
pub struct LaunchCommand {
    pub name: String,
    /// Shell command typed into the guest. Empty means a maintenance shell.
    pub command: String,
    /// Per-command integration override.
    pub integration: Option<Integration>,
    /// Keep the attach status bar for this command.
    pub bar: bool,
}

/// Global `[launch]` configuration.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct LaunchConfig {
    /// Command name launched after Enter boots a VM. `harness` and `shell` are
    /// always available; other names refer to `commands`.
    pub default: Option<String>,
    /// Default integration for commands that do not set one.
    pub integration: Integration,
    /// Launch the default command after the TUI starts a VM with Enter.
    pub auto_start: bool,
    /// Forward guest agent state to Herdr through the SSH sideband bridge when
    /// attaching from a Herdr pane (`HERDR_ENV=1`).
    pub herdr_agent_bridge: bool,
    pub commands: Vec<LaunchCommand>,
}

impl Default for LaunchConfig {
    fn default() -> Self {
        Self {
            default: Some(HARNESS.to_string()),
            integration: Integration::Auto,
            auto_start: true,
            herdr_agent_bridge: true,
            commands: Vec::new(),
        }
    }
}

impl LaunchConfig {
    pub fn validate(&self) -> Result<()> {
        if let Some(name) = &self.default {
            safe_selector(name)?;
            if !self.commands.iter().any(|command| &command.name == name)
                && !matches!(name.as_str(), HARNESS | SHELL)
            {
                bail!("launch.default '{name}' is not a defined launch command");
            }
        }
        let mut seen = std::collections::HashSet::new();
        for command in &self.commands {
            safe_selector(&command.name)?;
            if matches!(command.name.as_str(), HARNESS | SHELL) {
                bail!(
                    "launch command name '{}' is reserved; use '{}' or '{}' instead",
                    command.name,
                    HARNESS,
                    SHELL
                );
            }
            if !seen.insert(command.name.as_str()) {
                bail!("duplicate launch command '{}'", command.name);
            }
            if command.command.len() > 4096 {
                bail!("launch command '{}' is too long", command.name);
            }
            if command.command.chars().any(char::is_control) {
                bail!(
                    "launch command '{}' must not contain control characters or newlines",
                    command.name
                );
            }
        }
        Ok(())
    }
}

/// Validate a launch command name.
pub fn safe_selector(name: &str) -> Result<()> {
    if name.is_empty() || name.len() > 64 {
        bail!("launch command names must be 1-64 characters");
    }
    if !name
        .chars()
        .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_'))
    {
        bail!("launch command names may only contain letters, digits, '-' and '_'");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Config;

    #[test]
    fn invalid_command_names_and_newlines_are_rejected() {
        let mut config = Config::default();
        config.launch.commands.push(LaunchCommand {
            name: "bad name".into(),
            command: "true".into(),
            ..LaunchCommand::default()
        });
        assert!(config.launch.validate().is_err());

        let mut config = Config::default();
        config.launch.commands.push(LaunchCommand {
            name: "bad".into(),
            command: "echo\nrm -rf /".into(),
            ..LaunchCommand::default()
        });
        assert!(config.launch.validate().is_err());
    }

    #[test]
    fn reserved_and_duplicate_selectors_are_rejected() {
        for reserved in [HARNESS, SHELL] {
            let mut config = Config::default();
            config.launch.commands.push(LaunchCommand {
                name: reserved.into(),
                command: "true".into(),
                ..LaunchCommand::default()
            });
            let err = config.launch.validate().unwrap_err().to_string();
            assert!(err.contains("reserved"), "{err}");
        }

        let mut config = Config::default();
        for _ in 0..2 {
            config.launch.commands.push(LaunchCommand {
                name: "review".into(),
                command: "true".into(),
                ..LaunchCommand::default()
            });
        }
        let err = config.launch.validate().unwrap_err().to_string();
        assert!(err.contains("duplicate"), "{err}");
    }

    #[test]
    fn every_control_character_and_overlong_commands_are_rejected() {
        for bad in ["echo\tid", "echo\rid", "echo\u{7}id", "echo\u{1b}[2J"] {
            let mut config = Config::default();
            config.launch.commands.push(LaunchCommand {
                name: "review".into(),
                command: bad.into(),
                ..LaunchCommand::default()
            });
            assert!(config.launch.validate().is_err(), "{bad:?}");
        }

        let mut config = Config::default();
        config.launch.commands.push(LaunchCommand {
            name: "long".into(),
            command: "x".repeat(4097),
            ..LaunchCommand::default()
        });
        assert!(config.launch.validate().is_err());

        let mut config = Config::default();
        config.launch.commands.push(LaunchCommand {
            name: "ok".into(),
            command: "x".repeat(4096),
            ..LaunchCommand::default()
        });
        assert!(config.launch.validate().is_ok());
    }

    #[test]
    fn a_default_can_name_a_defined_command() {
        let mut config = Config::default();
        config.launch.default = Some("review".into());
        config.launch.commands.push(LaunchCommand {
            name: "review".into(),
            command: "opencode --model test".into(),
            ..LaunchCommand::default()
        });
        config.launch.validate().unwrap();

        config.launch.default = Some("missing".into());
        assert!(config.launch.validate().is_err());
    }
    #[test]
    fn selectors_reject_newlines_shell_metacharacters_and_overlong_names() {
        for bad in [
            "",
            "bad name",
            "bad\nname",
            "bad\rname",
            "bad;reboot",
            "bad$(id)",
            "bad`id`",
            "bad|pipe",
            "bad&background",
            "bad/path",
            "bad.name",
            "bad:name",
        ] {
            assert!(safe_selector(bad).is_err(), "{bad:?} must be rejected");
        }
        assert!(safe_selector(&"a".repeat(65)).is_err());
    }

    #[test]
    fn selectors_accept_letters_digits_dashes_and_underscores() {
        for good in ["a", "A1", "review-2", "my_command", &"a".repeat(64)] {
            assert!(safe_selector(good).is_ok(), "{good:?} must be accepted");
        }
    }

    #[test]
    fn integration_menu_lists_every_choice() {
        assert_eq!(
            Integration::ALL.map(Integration::label),
            ["auto", "embedded", "external", "tmux", "herdr"]
        );
        for integration in Integration::ALL {
            assert!(!integration.description().is_empty());
        }
    }

    #[test]
    fn explicit_integrations_do_not_resolve_to_auto() {
        for integration in Integration::ALL {
            if integration != Integration::Auto {
                assert_eq!(integration.resolve(), integration);
                assert_eq!(integration.resolve().label(), integration.label());
            }
        }
    }

    #[test]
    fn herdr_agent_bridge_defaults_on_and_parses_from_toml() {
        assert!(LaunchConfig::default().herdr_agent_bridge);
        assert!(Config::default().launch.herdr_agent_bridge);
        let empty: Config = toml::from_str("").unwrap();
        assert!(empty.launch.herdr_agent_bridge);

        let parsed: Config = toml::from_str("[launch]\nherdr_agent_bridge = false\n").unwrap();
        assert!(!parsed.launch.herdr_agent_bridge);
        assert_eq!(parsed.launch.integration, Integration::Auto);
        assert!(parsed.launch.auto_start);

        let raw = toml::to_string(&parsed).unwrap();
        assert!(raw.contains("herdr_agent_bridge = false"), "{raw}");
    }

    #[test]
    fn launch_config_rejects_unknown_bridge_keys() {
        let err = toml::from_str::<Config>("[launch]\nherdr_agent_bridg = false\n")
            .unwrap_err()
            .to_string();
        assert!(err.contains("unknown field"), "{err}");
    }
}
