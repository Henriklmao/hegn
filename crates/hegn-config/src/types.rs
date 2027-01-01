//! Configuration value types: the enums stored in `config.toml`, plus
//! [`LocalEndpoint`] and its helpers.

use serde::{Deserialize, Serialize};

/// How the VM is selected when a project is opened.
///
/// Both modes require a real Cloud Hypervisor VM. There is no local-shell
/// fallback: a missing VM is always a hard error.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum BackendKind {
    /// Boot a VM on demand. Still requires all VM assets and binaries.
    #[default]
    Auto,
    /// Boot a VM on demand. Present for explicitness; behaves like `auto`.
    CloudHypervisor,
}

impl BackendKind {
    pub const ALL: [Self; 2] = [Self::Auto, Self::CloudHypervisor];

    pub fn label(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::CloudHypervisor => "cloud-hypervisor",
        }
    }
}

/// On-disk format of the root filesystem image passed to Cloud Hypervisor.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum RootfsFormat {
    /// A raw ext4 filesystem or whole-disk image.
    #[default]
    Raw,
    /// A qcow2 image (Cloud Hypervisor's official test images use this).
    Qcow2,
}

impl RootfsFormat {
    pub const ALL: [Self; 2] = [Self::Raw, Self::Qcow2];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Raw => "raw",
            Self::Qcow2 => "qcow2",
        }
    }
}

/// Login shell installed in the VM and used for SSH and serial sessions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default, clap::ValueEnum)]
#[serde(rename_all = "lowercase")]
#[value(rename_all = "lowercase")]
pub enum Shell {
    #[default]
    Bash,
    Zsh,
    Fish,
}

impl Shell {
    pub const ALL: [Self; 3] = [Self::Bash, Self::Zsh, Self::Fish];

    /// Stable TOML/CLI spelling.
    pub fn slug(self) -> &'static str {
        match self {
            Self::Bash => "bash",
            Self::Zsh => "zsh",
            Self::Fish => "fish",
        }
    }

    /// Human-readable label for settings UIs.
    pub fn label(self) -> &'static str {
        match self {
            Self::Bash => "Bash",
            Self::Zsh => "Zsh",
            Self::Fish => "Fish",
        }
    }

    /// apt package needed for this shell, if it is not installed by default.
    pub fn package(self) -> Option<&'static str> {
        match self {
            Self::Bash => None,
            Self::Zsh => Some("zsh"),
            Self::Fish => Some("fish"),
        }
    }

    /// Absolute path of the shell binary in the guest.
    pub fn login_path(self) -> &'static str {
        match self {
            Self::Bash => "/bin/bash",
            Self::Zsh => "/usr/bin/zsh",
            Self::Fish => "/usr/bin/fish",
        }
    }

    /// File name of the shell's startup dotfile in `shell_dir`.
    pub fn dotfile(self) -> &'static str {
        match self {
            Self::Bash => "bashrc",
            Self::Zsh => "zshrc",
            Self::Fish => "config.fish",
        }
    }

    /// Destination of the dotfile relative to the guest user's home directory.
    pub fn guest_rc_path(self) -> &'static str {
        match self {
            Self::Bash => ".bashrc",
            Self::Zsh => ".zshrc",
            Self::Fish => ".config/fish/config.fish",
        }
    }
}

/// A coding harness that can be launched inside the VM.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, clap::ValueEnum)]
#[serde(rename_all = "kebab-case")]
#[value(rename_all = "kebab-case")]
pub enum Harness {
    Opencode,
    ClaudeCode,
    Codex,
    Pi,
    PrimeAgent,
    Aider,
    GeminiCli,
}

impl Harness {
    pub const ALL: [Self; 7] = [
        Self::Opencode,
        Self::ClaudeCode,
        Self::Codex,
        Self::Pi,
        Self::PrimeAgent,
        Self::Aider,
        Self::GeminiCli,
    ];

    /// Stable file-name fragment for per-harness profile templates.
    pub fn slug(self) -> &'static str {
        match self {
            Self::Opencode => "opencode",
            Self::ClaudeCode => "claude-code",
            Self::Codex => "codex",
            Self::Pi => "pi",
            Self::PrimeAgent => "prime-agent",
            Self::Aider => "aider",
            Self::GeminiCli => "gemini-cli",
        }
    }

    /// The executable that is launched for this harness.
    pub fn command(self) -> &'static str {
        match self {
            Self::Opencode => "opencode",
            Self::ClaudeCode => "claude",
            Self::Codex => "codex",
            Self::Pi => "pi",
            Self::PrimeAgent => "prime-agent",
            Self::Aider => "aider",
            Self::GeminiCli => "gemini",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Opencode => "OpenCode",
            Self::ClaudeCode => "Claude Code",
            Self::Codex => "Codex",
            Self::Pi => "pi",
            Self::PrimeAgent => "prime-agent",
            Self::Aider => "Aider",
            Self::GeminiCli => "Gemini CLI",
        }
    }

    /// Packages installed into a freshly created VM for this harness. Every
    /// preset starts from the same base tool set and then adds the runtime the
    /// harness actually needs; `extra_packages` is unioned on top.
    pub fn packages(self) -> &'static [&'static str] {
        match self {
            Self::Opencode | Self::ClaudeCode | Self::Codex | Self::Pi | Self::GeminiCli => &[
                "git",
                "curl",
                "ca-certificates",
                "ripgrep",
                "fd-find",
                "less",
                "jq",
                "nodejs",
                "build-essential",
            ],
            Self::PrimeAgent => &[
                "git",
                "curl",
                "ca-certificates",
                "ripgrep",
                "fd-find",
                "less",
                "jq",
                "python3",
                "python3-pip",
                "python3-venv",
                "xz-utils",
            ],
            Self::Aider => &[
                "git",
                "curl",
                "ca-certificates",
                "ripgrep",
                "fd-find",
                "less",
                "jq",
                "python3",
                "python3-pip",
                "python3-venv",
                "build-essential",
            ],
        }
    }

    /// Short description used by the create form and CLI output.
    pub fn preset_summary(self) -> &'static str {
        match self {
            Self::Opencode => "Node 22 + OpenCode CLI",
            Self::ClaudeCode => "Node 22 + Claude Code CLI",
            Self::Codex => "Node 22 + Codex CLI",
            Self::Pi => "Node 22 + Pi coding agent",
            Self::PrimeAgent => "Python + Prime Agent installer",
            Self::Aider => "Python + Aider",
            Self::GeminiCli => "Node 22 + Gemini CLI",
        }
    }

    /// Whether the preset installs Node.js from NodeSource before the harness.
    pub fn needs_node(self) -> bool {
        matches!(
            self,
            Self::Opencode | Self::ClaudeCode | Self::Codex | Self::Pi | Self::GeminiCli
        )
    }

    /// Shell commands run by the first-boot provisioner after the apt packages
    /// are installed. They are static, auditable strings; user-provided package
    /// names never become shell fragments.
    pub fn install_commands(self) -> &'static [&'static str] {
        match self {
            // `--force` makes a repeat run (e.g. after `hegn vm apply`
            // re-provisions the existing rootfs) replace an already installed
            // global binary instead of failing with npm's EEXIST error.
            Self::Opencode => &[
                "npm install --global --force --no-fund --no-audit @opencode/cli",
                "npm uninstall --global --no-fund --no-audit opencode-ai",
                "npm rebuild --global @opencode/cli",
            ],
            Self::ClaudeCode => {
                &["npm install --global --force --no-fund --no-audit @anthropic-ai/claude-code"]
            }
            Self::Codex => &["npm install --global --force --no-fund --no-audit @openai/codex"],
            Self::Pi => &[
                "npm install --global --force --no-fund --no-audit --ignore-scripts @earendil-works/pi-coding-agent",
            ],
            Self::PrimeAgent => &[
                "install -d -m 0700 /var/lib/hegn",
                r#"{ status=0; { curl -fsSL --proto '=https' --proto-redir '=https' --retry 3 https://app.primeintellect.ai/prime-agent/install.sh -o /var/lib/hegn/prime-agent.sh && sh /var/lib/hegn/prime-agent.sh; } || status=$?; rm -f /var/lib/hegn/prime-agent.sh; [ "$status" -eq 0 ]; }"#,
            ],
            Self::Aider => &[
                "python3 -m pip install --upgrade pip",
                "python3 -m pip install --upgrade aider-chat",
            ],
            Self::GeminiCli => {
                &["npm install --global --force --no-fund --no-audit @google/gemini-cli"]
            }
        }
    }
}

/// Serde adapter for `Option<Harness>` fields.
///
/// Serializes `Some(harness)` as its kebab-case slug and `None` as `"none"`.
/// When deserializing, the legacy value `"shell"` (and `""`) maps to `None` so
/// existing configurations keep loading after the shell moved into its own
/// setting. Works for any self-describing serde format, including TOML and
/// JSON.
pub mod harness_serde {
    use super::Harness;
    use serde::Serializer;
    use serde::de::{self, Deserializer, Visitor};
    use std::fmt;

    pub fn serialize<S>(value: &Option<Harness>, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        match value {
            Some(harness) => serializer.serialize_str(harness.slug()),
            None => serializer.serialize_str("none"),
        }
    }

    pub fn deserialize<'de, D>(deserializer: D) -> Result<Option<Harness>, D::Error>
    where
        D: Deserializer<'de>,
    {
        struct HarnessVisitor;

        impl<'de> Visitor<'de> for HarnessVisitor {
            type Value = Option<Harness>;

            fn expecting(&self, formatter: &mut fmt::Formatter) -> fmt::Result {
                formatter.write_str("a harness name or \"none\"")
            }

            fn visit_str<E>(self, value: &str) -> Result<Self::Value, E>
            where
                E: de::Error,
            {
                match value {
                    "none" | "shell" | "" => return Ok(None),
                    _ => {}
                }
                for harness in Harness::ALL {
                    if harness.slug() == value {
                        return Ok(Some(harness));
                    }
                }
                const ALLOWED: &[&str] = &[
                    "none",
                    "opencode",
                    "claude-code",
                    "codex",
                    "pi",
                    "prime-agent",
                    "aider",
                    "gemini-cli",
                ];
                Err(E::unknown_variant(value, ALLOWED))
            }
        }

        deserializer.deserialize_str(HarnessVisitor)
    }
}

/// How `hegn` treats the configured file manager command.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum FileManagerMode {
    /// `"auto"` means `xdg-open`; otherwise detect terminal file managers
    /// from the command name.
    #[default]
    Auto,
    /// Launch a graphical file manager detached.
    Gui,
    /// Run a terminal file manager with the terminal attached.
    Tui,
}

impl FileManagerMode {
    pub const ALL: [Self; 3] = [Self::Auto, Self::Gui, Self::Tui];

    /// Stable TOML/CLI spelling.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Gui => "gui",
            Self::Tui => "tui",
        }
    }

    /// Human-readable label for settings UIs.
    pub fn label(self) -> &'static str {
        match self {
            Self::Auto => "Auto",
            Self::Gui => "GUI",
            Self::Tui => "TUI",
        }
    }
}

/// Whether the guest gets a guarded network device.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum NetworkMode {
    /// No network device at all (air-gapped).
    Off,
    /// A host-guarded TAP device: public HTTP(S) and public DNS only.
    #[default]
    Guarded,
}

impl NetworkMode {
    pub const ALL: [Self; 2] = [Self::Off, Self::Guarded];

    pub fn label(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Guarded => "guarded",
        }
    }
}

/// A host-local TCP service the guest may reach through the guarded network.
///
/// The service is expected to listen on `127.0.0.1:<port>` on the host (the
/// default for Ollama, llama.cpp, LM Studio, vLLM, …). `hegn network setup`
/// installs a per-TAP DNAT rule so the guest can use the same port on its TAP
/// host address instead of the loopback address.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LocalEndpoint {
    /// Short label, also used for the guest's `HEGN_ENDPOINT_<NAME>` variable.
    pub name: String,
    /// TCP port on the host loopback that is exposed on the TAP host address.
    pub port: u16,
}

impl LocalEndpoint {
    pub fn env_name(&self) -> String {
        let mut name = String::from("HEGN_ENDPOINT_");
        for ch in self.name.chars() {
            if ch.is_ascii_alphanumeric() {
                name.push(ch.to_ascii_uppercase());
            } else {
                name.push('_');
            }
        }
        name
    }

    /// URL the guest uses. `host` is the VM's TAP host address.
    pub fn url(&self, host: std::net::Ipv4Addr) -> String {
        format!("http://{host}:{}", self.port)
    }
}

/// How strictly flagged commands are treated.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum SecurityMode {
    /// Do not inspect input.
    Off,
    /// Show findings but allow the command through.
    Warn,
    /// Block high/critical findings and prompt for medium ones.
    #[default]
    Enforce,
}

impl SecurityMode {
    pub const ALL: [Self; 3] = [Self::Off, Self::Warn, Self::Enforce];

    pub fn label(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Warn => "warn",
            Self::Enforce => "enforce",
        }
    }
}

/// What the TUI does when the user asks to quit.
///
/// `Ask` prompts with a modal, `Leave` exits and keeps the VM running, and
/// `Suspend` exits after taking a restore checkpoint.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum QuitAction {
    /// Prompt on every quit.
    #[default]
    Ask,
    /// Quit and leave the VM running.
    Leave,
    /// Quit and suspend the VM with a snapshot.
    Suspend,
}

impl QuitAction {
    pub const ALL: [Self; 3] = [Self::Ask, Self::Leave, Self::Suspend];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Ask => "ask",
            Self::Leave => "leave",
            Self::Suspend => "suspend",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Ask => "Ask",
            Self::Leave => "Leave running",
            Self::Suspend => "Stop with snapshot",
        }
    }

    /// Cycle `Ask -> Leave -> Suspend -> Ask`.
    pub fn next(self) -> Self {
        match self {
            Self::Ask => Self::Leave,
            Self::Leave => Self::Suspend,
            Self::Suspend => Self::Ask,
        }
    }
}

/// Sandbox mode passed to virtiofsd.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum VirtiofsSandbox {
    /// Run in separate namespaces (recommended on modern kernels).
    #[default]
    Namespace,
    /// Chroot into the shared directory.
    Chroot,
}

impl VirtiofsSandbox {
    pub fn as_flag(self) -> &'static str {
        match self {
            Self::Namespace => "namespace",
            Self::Chroot => "chroot",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn harness_commands_are_non_empty() {
        for harness in Harness::ALL {
            assert!(!harness.command().is_empty());
            assert!(!harness.label().is_empty());
            assert!(!harness.packages().is_empty());
        }
    }

    #[test]
    fn npm_harness_installs_overwrite_an_existing_binary() {
        // `hegn vm apply` bumps the seed generation and re-runs the harness
        // installer on the existing rootfs. Without `--force`, npm aborts with
        // EEXIST on the already installed /usr/bin/<harness> symlink.
        for harness in Harness::ALL {
            for command in harness.install_commands() {
                if command.starts_with("npm install") {
                    assert!(
                        command.contains("--force"),
                        "{harness:?} reinstall must be idempotent: {command}"
                    );
                }
            }
        }
    }

    #[test]
    fn prime_agent_installer_uses_a_private_directory_and_cleans_up() {
        let commands = Harness::PrimeAgent.install_commands();
        let joined = commands.join("\n");
        assert!(
            !joined.contains("/tmp/"),
            "the installer must not download into the shared /tmp: {joined}"
        );
        assert!(
            joined.contains("install -d -m 0700 /var/lib/hegn"),
            "{joined}"
        );
        assert!(joined.contains("/var/lib/hegn/prime-agent.sh"), "{joined}");
        assert!(
            joined.contains("rm -f /var/lib/hegn/prime-agent.sh"),
            "{joined}"
        );
    }

    #[test]
    fn shell_defaults_to_bash_and_exposes_paths() {
        assert_eq!(Shell::default(), Shell::Bash);
        assert_eq!(Shell::ALL.len(), 3);

        let cases = [
            (
                Shell::Bash,
                "bash",
                "Bash",
                None,
                "/bin/bash",
                "bashrc",
                ".bashrc",
            ),
            (
                Shell::Zsh,
                "zsh",
                "Zsh",
                Some("zsh"),
                "/usr/bin/zsh",
                "zshrc",
                ".zshrc",
            ),
            (
                Shell::Fish,
                "fish",
                "Fish",
                Some("fish"),
                "/usr/bin/fish",
                "config.fish",
                ".config/fish/config.fish",
            ),
        ];
        for (shell, slug, label, package, login_path, dotfile, guest_rc) in cases {
            assert_eq!(shell.slug(), slug);
            assert_eq!(shell.label(), label);
            assert_eq!(shell.package(), package);
            assert_eq!(shell.login_path(), login_path);
            assert_eq!(shell.dotfile(), dotfile);
            assert_eq!(shell.guest_rc_path(), guest_rc);
        }
    }

    /// TOML documents are tables, so a bare enum value needs a wrapper key.
    #[derive(Debug, Deserialize, Serialize)]
    struct ShellWrapper {
        #[serde(default)]
        shell: Shell,
    }

    #[test]
    fn shell_serde_defaults_to_bash_and_roundtrips_lowercase() {
        let parsed: ShellWrapper = toml::from_str("").unwrap();
        assert_eq!(parsed.shell, Shell::Bash);

        for shell in Shell::ALL {
            let raw = format!("shell = \"{}\"", shell.slug());
            let parsed: ShellWrapper = toml::from_str(&raw).unwrap();
            assert_eq!(parsed.shell, shell);
            assert_eq!(
                toml::to_string(&ShellWrapper { shell }).unwrap().trim(),
                raw
            );
        }
        let err = toml::from_str::<ShellWrapper>("shell = \"tcsh\"")
            .unwrap_err()
            .to_string();
        assert!(err.contains("unknown variant"), "{err}");
    }

    /// Wrapper mirroring the `Option<Harness>` fields in the configuration.
    #[derive(Debug, PartialEq, Eq, Deserialize, Serialize)]
    struct HarnessWrapper {
        #[serde(default, with = "harness_serde")]
        harness: Option<Harness>,
    }

    #[test]
    fn harness_serde_roundtrips_agents_and_none() {
        let empty: HarnessWrapper = toml::from_str("").unwrap();
        assert_eq!(empty.harness, None);

        let none: HarnessWrapper = toml::from_str("harness = \"none\"").unwrap();
        assert_eq!(none.harness, None);
        assert_eq!(
            toml::to_string(&HarnessWrapper { harness: None })
                .unwrap()
                .trim(),
            "harness = \"none\""
        );

        for harness in Harness::ALL {
            let raw = format!("harness = \"{}\"", harness.slug());
            let parsed: HarnessWrapper = toml::from_str(&raw).unwrap();
            assert_eq!(parsed.harness, Some(harness));
            assert_eq!(
                toml::to_string(&HarnessWrapper {
                    harness: Some(harness)
                })
                .unwrap()
                .trim(),
                raw
            );
        }
    }

    #[test]
    fn harness_serde_maps_legacy_shell_and_empty_to_none() {
        for legacy in ["shell", ""] {
            let parsed: HarnessWrapper =
                toml::from_str(&format!("harness = \"{legacy}\"")).unwrap();
            assert_eq!(parsed.harness, None, "{legacy:?}");
        }

        let err = toml::from_str::<HarnessWrapper>("harness = \"bogus\"")
            .unwrap_err()
            .to_string();
        assert!(err.contains("unknown variant"), "{err}");
        for allowed in ["none", "opencode", "claude-code", "gemini-cli"] {
            assert!(err.contains(allowed), "{err}");
        }
    }

    /// TOML documents are tables, so a bare enum value needs a wrapper key.
    #[derive(Debug, Deserialize, Serialize)]
    struct QuitWrapper {
        quit_action: QuitAction,
    }

    #[test]
    fn quit_action_cycles_labels_and_serializes_lowercase() {
        assert_eq!(QuitAction::default(), QuitAction::Ask);
        let mut action = QuitAction::default();
        for expected in [QuitAction::Leave, QuitAction::Suspend, QuitAction::Ask] {
            action = action.next();
            assert_eq!(action, expected);
        }
        for action in QuitAction::ALL {
            let raw = format!("quit_action = \"{}\"", action.as_str());
            let parsed: QuitWrapper = toml::from_str(&raw).unwrap();
            assert_eq!(parsed.quit_action, action);
            assert_eq!(
                toml::to_string(&QuitWrapper {
                    quit_action: action
                })
                .unwrap()
                .trim(),
                format!("quit_action = \"{}\"", action.as_str())
            );
            assert!(!action.label().is_empty());
        }
        assert_eq!(QuitAction::Ask.label(), "Ask");
        assert_eq!(QuitAction::Leave.label(), "Leave running");
        assert_eq!(QuitAction::Suspend.label(), "Stop with snapshot");
    }

    #[test]
    fn quit_action_rejects_unknown_values() {
        let err = toml::from_str::<QuitWrapper>("quit_action = \"reboot\"")
            .unwrap_err()
            .to_string();
        assert!(err.contains("unknown variant"), "{err}");
    }

    /// TOML documents are tables, so a bare enum value needs a wrapper key.
    #[derive(Debug, Deserialize, Serialize)]
    struct FileManagerModeWrapper {
        file_manager_mode: FileManagerMode,
    }

    #[test]
    fn file_manager_mode_defaults_to_auto_and_serializes_lowercase() {
        assert_eq!(FileManagerMode::default(), FileManagerMode::Auto);
        for mode in FileManagerMode::ALL {
            let raw = format!("file_manager_mode = \"{}\"", mode.as_str());
            let parsed: FileManagerModeWrapper = toml::from_str(&raw).unwrap();
            assert_eq!(parsed.file_manager_mode, mode);
            assert_eq!(
                toml::to_string(&FileManagerModeWrapper {
                    file_manager_mode: mode
                })
                .unwrap()
                .trim(),
                raw
            );
            assert!(!mode.label().is_empty());
        }
    }

    #[test]
    fn file_manager_mode_rejects_unknown_values() {
        let err = toml::from_str::<FileManagerModeWrapper>("file_manager_mode = \"terminal\"")
            .unwrap_err()
            .to_string();
        assert!(err.contains("unknown variant"), "{err}");
    }
}
