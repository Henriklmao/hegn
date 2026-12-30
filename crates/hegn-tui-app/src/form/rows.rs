//! Fields, pages and row tables for the settings modal.
//!
//! The same field enum covers the global `config.toml` and an VM's
//! `hegn.toml`; fields that do not apply to the current kind render as `—` and
//! never appear in the row list.

use hegn_config::{Harness, LocalEndpoint};

/// Which configuration file the modal edits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConfigKind {
    Global,
    Vm,
}

/// Pages (tabs) inside the settings modal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConfigPage {
    General,
    Profiles,
    LocalLlm,
    Updates,
}

impl ConfigPage {
    pub fn label(self) -> &'static str {
        match self {
            Self::General => "General",
            Self::Profiles => "Profiles",
            Self::LocalLlm => "Local LLM",
            Self::Updates => "Updates",
        }
    }
}

/// A single editable setting. The same enum covers both file kinds; values that
/// do not apply to the current kind render as `—` and are never in the row list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConfigField {
    Harness,
    Shell,
    Vcpus,
    Memory,
    MaxRootfs,
    DiskWarn,
    AutoBranch,
    PeriodicSnapshots,
    SnapshotInterval,
    SnapshotKeep,
    AutoResume,
    /// Opt-in idle suspension.
    SuspendOnIdle,
    IdleTimeout,
    IdleCpu,
    /// TUI quit behaviour.
    QuitAction,
    RootfsFormat,
    RootDevice,
    CloudInit,
    GuestHardening,
    KernelImage,
    RootfsImage,
    SharedTag,
    GuestProjectsBase,
    ReadOnlyWorkspace,
    Network,
    Security,
    /// Guest account that receives the per-VM SSH key.
    SshUser,
    Backend,
    CloudHypervisorBin,
    VirtiofsdBin,
    ProjectsRoot,
    StateDir,
    SnapshotsDir,
    VmsDir,
    TemplatesDir,
    ProfilesDir,
    ShellDir,
    ExtraPackages,
    /// Host-loopback LLM endpoints exposed through the guarded network.
    LocalEndpoints,
    /// Host program used to open a VM's mounted filesystem.
    FileManager,
    /// How the configured file manager is launched (auto/gui/tui).
    FileManagerMode,
    /// Forward guest agent state to Herdr from `hegn attach`.
    HerdrAgentBridge,
    /// Automatic guest update policy.
    UpdateMode,
    UpdateInterval,
    UpdatePromptOnAttach,
    UpdateBackup,
    UpdateBackupKeep,
    UpdateAllowMajor,
    /// A harness profile template (`profiles/<harness>.toml`).
    Profile(Harness),
    // VM-only, read-only context.
    Project,
    Workspace,
    RootfsPath,
    NetworkIndex,
}

/// How a field responds to `Enter`, the arrow keys and a mouse click.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FieldKind {
    /// Cycles through a fixed list of variants.
    Choice,
    /// A numeric value with a step size for the arrow keys.
    Integer { min: i64, max: i64, step: i64 },
    /// An on/off switch.
    Bool,
    /// Free-form text, edited inline.
    Text,
    /// Perform an action instead of editing a value (open a profile, …).
    Action,
    /// Informational value; never changes.
    Locked,
}

impl ConfigField {
    pub fn label(self) -> &'static str {
        match self {
            Self::Harness => "Harness",
            Self::Shell => "Shell",
            Self::Vcpus => "vCPUs",
            Self::Memory => "Memory (MiB)",
            Self::MaxRootfs => "Max rootfs (GiB)",
            Self::DiskWarn => "Disk warn (%)",
            Self::AutoBranch => "Session branch",
            Self::PeriodicSnapshots => "Periodic snapshots",
            Self::SnapshotInterval => "Snapshot interval (s)",
            Self::SnapshotKeep => "Snapshots kept",
            Self::AutoResume => "Auto-resume",
            Self::SuspendOnIdle => "Suspend when idle",
            Self::IdleTimeout => "Idle timeout (s)",
            Self::IdleCpu => "Idle CPU (%)",
            Self::QuitAction => "On quit",
            Self::RootfsFormat => "Rootfs format",
            Self::RootDevice => "Root device",
            Self::CloudInit => "Cloud-init seed",
            Self::GuestHardening => "Guest hardening",
            Self::KernelImage => "Kernel image",
            Self::RootfsImage => "Rootfs image",
            Self::SharedTag => "Share tag prefix",
            Self::GuestProjectsBase => "Guest projects base",
            Self::ReadOnlyWorkspace => "Read-only workspace",
            Self::Network => "Network",
            Self::Security => "Security",
            Self::SshUser => "SSH user",
            Self::Backend => "Backend",
            Self::CloudHypervisorBin => "Hypervisor bin",
            Self::VirtiofsdBin => "virtiofsd bin",
            Self::ProjectsRoot => "Projects root",
            Self::StateDir => "State dir",
            Self::SnapshotsDir => "Snapshots dir",
            Self::VmsDir => "VMs dir",
            Self::TemplatesDir => "Templates dir",
            Self::ProfilesDir => "Profiles dir",
            Self::ShellDir => "Shell dir",
            Self::ExtraPackages => "Extra packages",
            Self::LocalEndpoints => "Endpoints (name=port)",
            Self::FileManager => "File manager",
            Self::FileManagerMode => "File manager mode",
            Self::HerdrAgentBridge => "Herdr agent bridge",
            Self::UpdateMode => "Update mode",
            Self::UpdateInterval => "Update interval (h)",
            Self::UpdatePromptOnAttach => "Update prompt on attach",
            Self::UpdateBackup => "Update backup",
            Self::UpdateBackupKeep => "Backups kept",
            Self::UpdateAllowMajor => "Allow major updates",
            Self::Profile(harness) => harness.label(),
            Self::Project => "Project",
            Self::Workspace => "Workspace",
            Self::RootfsPath => "Rootfs",
            Self::NetworkIndex => "Network slot",
        }
    }

    pub fn kind(self) -> FieldKind {
        match self {
            Self::Harness
            | Self::Shell
            | Self::RootfsFormat
            | Self::Network
            | Self::Security
            | Self::SshUser
            | Self::Backend
            | Self::QuitAction
            | Self::FileManagerMode
            | Self::UpdateMode
            | Self::UpdateBackup => FieldKind::Choice,
            Self::UpdateInterval => FieldKind::Integer {
                min: 0,
                max: 720,
                step: 1,
            },
            Self::UpdateBackupKeep => FieldKind::Integer {
                min: 1,
                max: 5,
                step: 1,
            },
            Self::Vcpus => FieldKind::Integer {
                min: 1,
                max: 32,
                step: 1,
            },
            Self::Memory => FieldKind::Integer {
                min: 128,
                max: 262_144,
                step: 256,
            },
            Self::SnapshotInterval => FieldKind::Integer {
                min: 30,
                max: 86_400,
                step: 60,
            },
            Self::SnapshotKeep => FieldKind::Integer {
                min: 1,
                max: 32,
                step: 1,
            },
            Self::IdleTimeout => FieldKind::Integer {
                min: 300,
                max: 86_400,
                step: 60,
            },
            Self::IdleCpu => FieldKind::Integer {
                min: 1,
                max: 99,
                step: 1,
            },
            Self::MaxRootfs => FieldKind::Integer {
                min: 16,
                max: 1024,
                step: 8,
            },
            Self::DiskWarn => FieldKind::Integer {
                min: 1,
                max: 99,
                step: 5,
            },
            Self::AutoBranch
            | Self::CloudInit
            | Self::GuestHardening
            | Self::ReadOnlyWorkspace
            | Self::PeriodicSnapshots
            | Self::SuspendOnIdle
            | Self::AutoResume
            | Self::HerdrAgentBridge
            | Self::UpdatePromptOnAttach
            | Self::UpdateAllowMajor => FieldKind::Bool,
            Self::Profile(_) => FieldKind::Action,
            Self::Project | Self::Workspace | Self::RootfsPath | Self::NetworkIndex => {
                FieldKind::Locked
            }
            _ => FieldKind::Text,
        }
    }

    pub(super) fn is_path(self) -> bool {
        matches!(
            self,
            Self::KernelImage
                | Self::RootfsImage
                | Self::CloudHypervisorBin
                | Self::VirtiofsdBin
                | Self::ProjectsRoot
                | Self::StateDir
                | Self::SnapshotsDir
                | Self::VmsDir
                | Self::TemplatesDir
                | Self::ProfilesDir
                | Self::ShellDir
        )
    }
}

/// One line of the modal. Group headers and notes are decorative and skipped by
/// keyboard and wheel navigation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConfigRow {
    Group(&'static str),
    Field(ConfigField),
    Note(&'static str),
}

const GENERAL_ROWS: &[ConfigRow] = &[
    ConfigRow::Group("Runtime"),
    ConfigRow::Field(ConfigField::Harness),
    ConfigRow::Field(ConfigField::Shell),
    ConfigRow::Field(ConfigField::Vcpus),
    ConfigRow::Field(ConfigField::Memory),
    ConfigRow::Field(ConfigField::AutoBranch),
    ConfigRow::Group("Storage"),
    ConfigRow::Field(ConfigField::RootfsFormat),
    ConfigRow::Field(ConfigField::RootDevice),
    ConfigRow::Field(ConfigField::MaxRootfs),
    ConfigRow::Field(ConfigField::DiskWarn),
    ConfigRow::Group("Resume"),
    ConfigRow::Field(ConfigField::PeriodicSnapshots),
    ConfigRow::Field(ConfigField::SnapshotInterval),
    ConfigRow::Field(ConfigField::SnapshotKeep),
    ConfigRow::Field(ConfigField::AutoResume),
    ConfigRow::Group("Idle & quit"),
    ConfigRow::Field(ConfigField::SuspendOnIdle),
    ConfigRow::Field(ConfigField::IdleTimeout),
    ConfigRow::Field(ConfigField::IdleCpu),
    ConfigRow::Field(ConfigField::QuitAction),
    ConfigRow::Group("Images & guest"),
    ConfigRow::Field(ConfigField::CloudInit),
    ConfigRow::Field(ConfigField::KernelImage),
    ConfigRow::Field(ConfigField::RootfsImage),
    ConfigRow::Group("Guest sharing"),
    ConfigRow::Field(ConfigField::SharedTag),
    ConfigRow::Field(ConfigField::GuestProjectsBase),
    ConfigRow::Field(ConfigField::GuestHardening),
    ConfigRow::Group("Network & security"),
    ConfigRow::Field(ConfigField::Network),
    ConfigRow::Field(ConfigField::Security),
    ConfigRow::Note("seccomp and Landlock are always enabled (required)"),
    ConfigRow::Group("Tools"),
    ConfigRow::Field(ConfigField::Backend),
    ConfigRow::Field(ConfigField::CloudHypervisorBin),
    ConfigRow::Field(ConfigField::VirtiofsdBin),
    ConfigRow::Group("Integration"),
    ConfigRow::Field(ConfigField::FileManager),
    ConfigRow::Field(ConfigField::FileManagerMode),
    ConfigRow::Field(ConfigField::HerdrAgentBridge),
    ConfigRow::Group("Directories"),
    ConfigRow::Field(ConfigField::ProjectsRoot),
    ConfigRow::Field(ConfigField::StateDir),
    ConfigRow::Field(ConfigField::SnapshotsDir),
    ConfigRow::Field(ConfigField::VmsDir),
    ConfigRow::Field(ConfigField::TemplatesDir),
    ConfigRow::Field(ConfigField::ProfilesDir),
    ConfigRow::Field(ConfigField::ShellDir),
    ConfigRow::Group("Packages"),
    ConfigRow::Field(ConfigField::ExtraPackages),
];

const LOCAL_LLM_ROWS: &[ConfigRow] = &[
    ConfigRow::Group("Host services"),
    ConfigRow::Field(ConfigField::LocalEndpoints),
    ConfigRow::Note("loopback only: host 127.0.0.1:<port>"),
    ConfigRow::Note("guest URL: http://<tap-ip>:<port>"),
    ConfigRow::Note("Ollama also exports OLLAMA_HOST in the guest"),
    ConfigRow::Note("apply with: sudo hegn network setup"),
];

const PROFILE_ROWS: &[ConfigRow] = &[
    ConfigRow::Group("Harness profiles"),
    ConfigRow::Note("Enter opens the profile TOML; missing templates are created"),
    ConfigRow::Note("host files and skills are copied into a per-VM bundle"),
    ConfigRow::Field(ConfigField::Profile(Harness::Opencode)),
    ConfigRow::Field(ConfigField::Profile(Harness::ClaudeCode)),
    ConfigRow::Field(ConfigField::Profile(Harness::Codex)),
    ConfigRow::Field(ConfigField::Profile(Harness::Pi)),
    ConfigRow::Field(ConfigField::Profile(Harness::PrimeAgent)),
    ConfigRow::Field(ConfigField::Profile(Harness::Aider)),
    ConfigRow::Field(ConfigField::Profile(Harness::GeminiCli)),
    ConfigRow::Note("CLI: hegn profile show <harness> · hegn skills sync-back <vm>"),
];

const UPDATES_ROWS: &[ConfigRow] = &[
    ConfigRow::Group("Automatic updates"),
    ConfigRow::Field(ConfigField::UpdateMode),
    ConfigRow::Field(ConfigField::UpdateInterval),
    ConfigRow::Field(ConfigField::UpdatePromptOnAttach),
    ConfigRow::Group("Pre-update backups"),
    ConfigRow::Field(ConfigField::UpdateBackup),
    ConfigRow::Field(ConfigField::UpdateBackupKeep),
    ConfigRow::Group("Upgrades"),
    ConfigRow::Field(ConfigField::UpdateAllowMajor),
];

const VM_ROWS: &[ConfigRow] = &[
    ConfigRow::Group("Runtime"),
    ConfigRow::Field(ConfigField::Harness),
    ConfigRow::Field(ConfigField::Shell),
    ConfigRow::Field(ConfigField::Vcpus),
    ConfigRow::Field(ConfigField::Memory),
    ConfigRow::Field(ConfigField::Security),
    ConfigRow::Field(ConfigField::SshUser),
    ConfigRow::Group("Guest sharing"),
    ConfigRow::Note("share tags come from the global share_tag_prefix"),
    ConfigRow::Note("membership is managed by `hegn project assign`"),
    ConfigRow::Group("Packages"),
    ConfigRow::Field(ConfigField::ExtraPackages),
    ConfigRow::Group("Idle & quit"),
    ConfigRow::Field(ConfigField::SuspendOnIdle),
    ConfigRow::Field(ConfigField::IdleTimeout),
    ConfigRow::Field(ConfigField::IdleCpu),
    ConfigRow::Field(ConfigField::QuitAction),
    ConfigRow::Group("Updates"),
    ConfigRow::Note("unset values inherit the global update policy"),
    ConfigRow::Field(ConfigField::UpdateMode),
    ConfigRow::Field(ConfigField::UpdateInterval),
    ConfigRow::Group("VM (read-only)"),
    ConfigRow::Field(ConfigField::Project),
    ConfigRow::Field(ConfigField::Workspace),
    ConfigRow::Field(ConfigField::RootfsPath),
    ConfigRow::Field(ConfigField::NetworkIndex),
];

pub fn rows(kind: ConfigKind) -> &'static [ConfigRow] {
    rows_for(kind, ConfigPage::General)
}

/// Pages available for a file kind. Endpoints are host-wide, so an VM's
/// config has only the general page.
pub fn pages(kind: ConfigKind) -> &'static [ConfigPage] {
    match kind {
        ConfigKind::Global => &[
            ConfigPage::General,
            ConfigPage::Profiles,
            ConfigPage::LocalLlm,
            ConfigPage::Updates,
        ],
        ConfigKind::Vm => &[ConfigPage::General],
    }
}

pub fn rows_for(kind: ConfigKind, page: ConfigPage) -> &'static [ConfigRow] {
    match (kind, page) {
        (ConfigKind::Global, ConfigPage::General) => GENERAL_ROWS,
        (ConfigKind::Global, ConfigPage::Profiles) => PROFILE_ROWS,
        (ConfigKind::Global, ConfigPage::LocalLlm) => LOCAL_LLM_ROWS,
        (ConfigKind::Global, ConfigPage::Updates) => UPDATES_ROWS,
        (ConfigKind::Vm, _) => VM_ROWS,
    }
}

/// Find the display row for a field. Used by tests and by callers that only
/// know the semantic setting they want to focus.
pub fn row_of(kind: ConfigKind, field: ConfigField) -> Option<usize> {
    rows(kind)
        .iter()
        .position(|row| matches!(row, ConfigRow::Field(candidate) if *candidate == field))
}

/// Index of the first selectable field on a page.
pub(super) fn first_field(kind: ConfigKind, page: ConfigPage) -> usize {
    rows_for(kind, page)
        .iter()
        .position(|row| matches!(row, ConfigRow::Field(_)))
        .unwrap_or(0)
}

/// How a boolean field is displayed in the modal.
pub(super) fn on_off(value: bool) -> String {
    if value { "on" } else { "off" }.to_string()
}

/// How a package list is displayed in the modal.
pub(super) fn list_value(items: &[String]) -> String {
    if items.is_empty() {
        "—".to_string()
    } else {
        items.join(", ")
    }
}

/// How a local-endpoint list is displayed in the modal.
pub(super) fn endpoints_value(endpoints: &[LocalEndpoint]) -> String {
    if endpoints.is_empty() {
        "—".to_string()
    } else {
        endpoints
            .iter()
            .map(|endpoint| format!("{}={}", endpoint.name, endpoint.port))
            .collect::<Vec<_>>()
            .join(", ")
    }
}

#[cfg(test)]
mod tests {
    use crate::form::ConfigForm;
    use crate::form::test_support::global_config;
    use hegn_config::vm::{VmConfig, VmStore};

    #[test]
    fn vm_form_has_no_endpoint_page() {
        let dir = tempfile::tempdir().unwrap();
        let config = global_config(dir.path());
        let store = VmStore::new(&config);
        let vm = VmConfig::from_config(&config, "demo", None);
        store.save(&vm).unwrap();
        let form = ConfigForm::vm(vm, config);
        assert_eq!(form.pages(), &[super::ConfigPage::General]);
        assert_eq!(form.value(super::ConfigField::LocalEndpoints), "—");
    }

    #[test]
    fn shell_fields_are_listed_on_the_expected_forms() {
        assert_eq!(
            super::row_of(super::ConfigKind::Global, super::ConfigField::Shell),
            Some(2)
        );
        assert!(
            super::row_of(super::ConfigKind::Global, super::ConfigField::ShellDir).is_some(),
            "the global form edits shell_dir"
        );
        assert!(
            super::row_of(super::ConfigKind::Vm, super::ConfigField::Shell).is_some(),
            "the VM form selects its own shell"
        );
        assert!(
            super::row_of(super::ConfigKind::Vm, super::ConfigField::ShellDir).is_none(),
            "shell_dir is host-wide"
        );
    }

    #[test]
    fn global_only_integration_fields_stay_off_the_vm_form() {
        let dir = tempfile::tempdir().unwrap();
        let config = global_config(dir.path());
        let store = VmStore::new(&config);
        let vm = VmConfig::from_config(&config, "demo", None);
        store.save(&vm).unwrap();
        let form = ConfigForm::vm(vm, config);
        for field in [
            super::ConfigField::FileManager,
            super::ConfigField::FileManagerMode,
            super::ConfigField::HerdrAgentBridge,
        ] {
            assert!(
                super::row_of(super::ConfigKind::Vm, field).is_none(),
                "{field:?} must not be listed on the VM form"
            );
            assert!(
                super::row_of(super::ConfigKind::Global, field).is_some(),
                "{field:?} must be listed on the global form"
            );
            assert_eq!(form.value(field), "—");
        }
    }
}
