//! Shared data types and the [`App`] state container.
//!
//! These definitions are the contract between the state machine in
//! [`crate::app`] and the pure renderer in `hegn-tui-ui`. They carry
//! no behaviour beyond small pure helpers on the forms and health line.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::PathBuf;
use std::time::{Duration, Instant};

use ratatui::layout::Rect;

use super::updates::UpdateModalState;
use crate::form::{ConfigField, ConfigPage};
pub use crate::form::{ConfigForm, ConfigKind};
use hegn_agent::launch::{Integration, LaunchSpec};
use hegn_agent::update::UpdateState;
use hegn_config::{Config, Harness, Shell};
use hegn_diagnostics::doctor::DoctorReport;
use hegn_project::ForkMode;
use hegn_project::state::StateStore;
use hegn_project::{GitSummary, Project, ProjectEntry, ProjectKind, ProjectMeta, RepoReport};
use hegn_security::{Inspection, SecurityEngine};
use hegn_session::snapshot::SnapshotMeta;
use hegn_session::terminal::TerminalBuffer;
use hegn_vm::console::TerminalConsole;
use hegn_vm::registry::VmSummary;

const TOAST_TTL: Duration = Duration::from_secs(6);

/// Top-level screens. `Vm` is the reusable VM view opened with `v`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Screen {
    Dashboard,
    Project,
    Vm,
}

/// Sections shown on the project screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProjectSection {
    Vm,
    Snapshots,
    Health,
    Git,
}

impl ProjectSection {
    pub const ALL: [Self; 4] = [Self::Vm, Self::Snapshots, Self::Health, Self::Git];

    pub fn number(self) -> usize {
        match self {
            Self::Vm => 1,
            Self::Snapshots => 2,
            Self::Health => 3,
            Self::Git => 4,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Vm => "vm",
            Self::Snapshots => "snapshots",
            Self::Health => "health",
            Self::Git => "git",
        }
    }

    pub fn focus(self) -> Focus {
        match self {
            Self::Vm => Focus::Vm,
            Self::Snapshots => Focus::Snapshots,
            Self::Health => Focus::Health,
            Self::Git => Focus::Git,
        }
    }

    pub fn from_focus(focus: Focus) -> Self {
        match focus {
            Focus::Snapshots => Self::Snapshots,
            Focus::Health => Self::Health,
            Focus::Git => Self::Git,
            _ => Self::Vm,
        }
    }
}

/// Sections shown on the reusable VM screen opened with `v`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VmSection {
    Projects,
    Snapshots,
    Tools,
    Health,
}

impl VmSection {
    pub const ALL: [Self; 4] = [Self::Projects, Self::Snapshots, Self::Tools, Self::Health];

    pub fn number(self) -> usize {
        match self {
            Self::Projects => 1,
            Self::Snapshots => 2,
            Self::Tools => 3,
            Self::Health => 4,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Projects => "projects",
            Self::Snapshots => "snapshots",
            Self::Tools => "tools",
            Self::Health => "health",
        }
    }

    pub fn focus(self) -> Focus {
        match self {
            Self::Projects => Focus::Projects,
            Self::Snapshots => Focus::Snapshots,
            Self::Tools => Focus::Tools,
            Self::Health => Focus::Health,
        }
    }

    pub fn from_focus(focus: Focus) -> Self {
        match focus {
            Focus::Projects => Self::Projects,
            Focus::Snapshots => Self::Snapshots,
            Focus::Tools => Self::Tools,
            Focus::Health => Self::Health,
            _ => Self::Projects,
        }
    }
}

/// Terminal geometry on the project screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProjectView {
    /// Sections stacked on the left at 45 %, terminal on the right.
    Split,
    /// The focused section fills the body; siblings collapse to one-line
    /// headers and the terminal becomes a one-line strip.
    Focus,
}

/// Vim-style input mode for the terminal view.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TerminalMode {
    /// Navigation and hegn shortcuts. Keys are not sent to the guest.
    Normal,
    /// Command line, inspected by tirith-core before it is submitted.
    Insert,
    /// Legacy alias of [`TerminalMode::Insert`].
    ///
    /// Raw used to forward every key to the guest unchanged. That bypassed the
    /// command inspector, so the variant now follows the same buffered and
    /// inspected path as insert mode. It is kept only for the existing mode
    /// labels and tests.
    Raw,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Focus {
    /// Project picker on the dashboard or member list on the VM screen.
    Projects,
    Vm,
    Snapshots,
    Health,
    Git,
    /// Tool profile, packages and resources section of the VM screen.
    Tools,
    /// Dashboard VM list.
    Vms,
    /// Dashboard project details.
    Details,
    /// Dashboard preview.
    Preview,
}

/// Side effects that need the terminal to be released (editor/lazygit), an
/// async runtime (snapshots), or the event loop (quit).
#[derive(Debug, Clone)]
pub enum Effect {
    Quit,
    OpenEditor(PathBuf),
    /// Open a harness profile template; missing templates are created first.
    OpenProfileEditor(Harness),
    OpenLazygit(PathBuf),
    /// Mount a running VM over SSHFS and open the path in the configured file
    /// manager. The optional guest path selects the directory inside the mount.
    OpenVmFileManager {
        vm: String,
        guest_path: Option<String>,
    },
    RefreshProjects,
    RestoreSnapshot(SnapshotMeta),
    DownloadImages,
    /// Create directories/config, download images and configure the guarded
    /// network as needed. Privileged steps prompt via sudo/pkexec.
    SetupEnvironment,
    /// Start a VM (when needed) and attach its console. The optional project
    /// selects the guest working directory for an agent launch.
    StartVm {
        vm: String,
        project: Option<PathBuf>,
    },
    /// Attach an existing VM, booting it first when it is stopped.
    AttachVm {
        vm: String,
    },
    /// Boot the VM when needed, wait for SSH, then attach an external SSH
    /// session. The optional project selects the guest working directory and
    /// session context. The embedded serial console is not touched.
    AttachSsh {
        vm: String,
        project: Option<PathBuf>,
        /// Generation of the one in-flight SSH attach request.
        request: u64,
    },
    /// Restart a running VM so a changed config or membership takes effect.
    ApplyVm {
        vm: String,
    },
    StopVm {
        vm: String,
    },
    /// Checkpoint the VM, stop it and record `suspended.json` so attach can
    /// restore it. Used by the quit-with-snapshot path.
    SuspendVm {
        vm: String,
    },
    DeleteVm {
        vm: String,
        delete_files: bool,
    },
    CreateVm {
        name: String,
        harness: Option<Harness>,
        shell: Shell,
        vcpus: u8,
        memory_mib: u32,
        profiles: Vec<String>,
    },
    AssignProject {
        project: String,
        path: PathBuf,
        vm: String,
        read_only: bool,
    },
    UnassignProject {
        project: String,
    },
    SetVmPrimary {
        vm: String,
        project: String,
    },
    ForkWorkspace {
        parent: String,
        name: String,
        mode: ForkMode,
    },
    /// Launch a configured command through a terminal integration.
    LaunchAgent {
        spec: LaunchSpec,
        vm: String,
        project: PathBuf,
    },
    /// Leave the TUI and attach the VM over SSH.
    AttachConsole {
        vm: String,
        project: Option<PathBuf>,
    },
    /// Remove a project from the dashboard and optionally its files.
    DeleteProject {
        project: PathBuf,
        delete_files: bool,
    },
    /// Clone and scan a repository in a background worker.
    CloneProject(hegn_project::ClonePlan),
    /// Install CLI shell completions into the user's shell directory.
    InstallCompletions(hegn_completions::CompletionShell),
    RefreshVms,
    /// Ask the runtime worker to check `vm` for guest updates.
    CheckUpdates {
        vm: String,
    },
    /// Ask the runtime worker to apply the selected updates to `vm`.
    ApplyUpdates {
        vm: String,
        selection: Vec<hegn_agent::update::UpdateCategory>,
        package_scope: hegn_agent::update::PackageScope,
        allow_major: bool,
    },
    /// Ask the runtime worker to upload the host shell dotfile to `vm` after
    /// re-verifying that it still matches `approved`, and record it as applied.
    ApplyShellDotfile {
        vm: String,
        approved: hegn_agent::shell_dotfiles::PendingShellDotfile,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToastLevel {
    Info,
    Warn,
    Error,
}

#[derive(Debug, Clone)]
pub struct Toast {
    pub text: String,
    pub level: ToastLevel,
    pub created: Instant,
}

impl Toast {
    pub(super) fn new(text: impl Into<String>, level: ToastLevel) -> Self {
        Self {
            text: text.into(),
            level,
            created: Instant::now(),
        }
    }

    pub fn expired(&self, now: Instant) -> bool {
        now.duration_since(self.created) > TOAST_TTL
    }
}

/// A mounted VM path waiting for the event loop to launch the file manager.
#[derive(Debug, Clone)]
pub struct PendingFileManager {
    pub vm: String,
    pub mountpoint: PathBuf,
    pub target_path: PathBuf,
}

/// A launch request held back until the first-boot provisioner is done.
#[derive(Debug, Clone)]
pub struct PendingLaunch {
    pub spec: LaunchSpec,
    pub vm: String,
    pub project: PathBuf,
    pub since: Instant,
    pub provision_seen: bool,
    pub ready: bool,
}

/// An SSH attach request waiting for the VM and sshd to become ready.
#[derive(Debug, Clone)]
pub struct PendingAttach {
    pub vm: String,
    pub project: Option<PathBuf>,
    /// Generation of the worker that produced this result.
    pub request: u64,
}

/// Which attach entry point was held back by the update gate.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PendingAttachKind {
    /// Embedded serial attach (`attach_vm` → `Effect::AttachVm`).
    Attach,
    /// Start/attach of a project VM (`start_project_vm` → `Effect::StartVm`).
    Start,
    /// External SSH attach (`request_ssh_attach` → `Effect::AttachSsh`).
    Ssh,
}

/// Attach request waiting for the update modal to close.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingUpdateAttach {
    pub vm: String,
    pub project: Option<PathBuf>,
    pub kind: PendingAttachKind,
}

/// Confirmation shown before attaching when the host shell dotfile for the
/// VM's selected shell has not been applied or skipped for its current hash.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShellDotfileModal {
    pub vm: String,
    pub change: hegn_agent::shell_dotfiles::PendingShellDotfile,
    pub scroll: usize,
}

/// The SSH attach request currently in flight.
///
/// Only one request may run at a time per VM. A newer request for another VM
/// bumps the generation and makes the older worker's result stale.
#[derive(Debug, Clone)]
pub struct SshAttachRequest {
    pub vm: String,
    pub project: Option<PathBuf>,
    pub request: u64,
    pub started: Instant,
}

/// One background worker job tracked while in flight.
#[derive(Debug, Clone)]
pub struct BusyJob {
    pub id: u64,
    pub label: String,
    pub started: Instant,
    /// Hidden once [`App::download`] starts streaming byte progress.
    pub is_download: bool,
}

/// One active wait or loading operation rendered in the bottom-right corner.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WaitIndicator {
    pub label: String,
    pub started: Option<Instant>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VmUiState {
    Stopped,
    Starting,
    Running,
    Paused,
    Failed,
}

impl VmUiState {
    pub fn label(self) -> &'static str {
        match self {
            Self::Stopped => "stopped",
            Self::Starting => "starting",
            Self::Running => "running",
            Self::Paused => "paused",
            Self::Failed => "failed",
        }
    }
}

/// Lifecycle state of the VM the TUI is attached to (or last attached to).
#[derive(Debug, Clone)]
pub struct VmStatus {
    pub state: VmUiState,
    pub backend: &'static str,
    pub vcpus: u8,
    pub memory_mib: u32,
    pub virtiofs: &'static str,
    pub socket: Option<PathBuf>,
    pub note: Option<String>,
    pub started_at: Option<Instant>,
    pub starting_label: Option<String>,
    pub starting_since: Option<Instant>,
}

/// Last guest-reported health line from the serial log.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct VmHealth {
    pub apt: Option<u32>,
    pub reason: String,
    pub checked: Option<chrono::DateTime<chrono::Utc>>,
}

impl VmHealth {
    pub(super) fn parse(text: &str) -> Option<Self> {
        for line in text.lines().rev() {
            let Some(rest) = line.trim().strip_prefix("hegn-health v1 ") else {
                continue;
            };
            let mut health = Self::default();
            for token in rest.split_whitespace() {
                if let Some(value) = token.strip_prefix("apt=") {
                    health.apt = value.parse().ok();
                } else if let Some(value) = token.strip_prefix("reason=") {
                    health.reason = value.to_string();
                } else if let Some(value) = token.strip_prefix("checked=")
                    && let Ok(seconds) = value.parse::<i64>()
                {
                    health.checked = chrono::DateTime::from_timestamp(seconds, 0);
                }
            }
            return Some(health);
        }
        None
    }

    pub fn label(&self) -> String {
        if self.apt.is_none() && !self.reason.is_empty() && self.reason != "ok" {
            return self.reason.clone();
        }
        let apt = match self.apt {
            Some(count) => format!("{count} upgrades"),
            None => "not checked".to_string(),
        };
        match &self.checked {
            Some(checked) => format!("{apt} · checked {}", checked.format("%Y-%m-%d %H:%M")),
            None => apt,
        }
    }
}

impl VmStatus {
    pub fn from_config(config: &Config) -> Self {
        let backend = "cloud-hypervisor";
        let virtiofs = if config.vm_assets_ready() {
            "configured"
        } else {
            "missing VM"
        };
        Self {
            state: VmUiState::Stopped,
            backend,
            vcpus: config.vcpus,
            memory_mib: config.memory_mib,
            virtiofs,
            socket: None,
            note: None,
            started_at: None,
            starting_label: None,
            starting_since: None,
        }
    }

    pub fn uptime(&self) -> Option<Duration> {
        self.started_at.map(|start| start.elapsed())
    }
}

/// Buttons rendered in the footer. The UI records their rectangles so mouse
/// clicks can dispatch the same action as the keyboard.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActionId {
    Open,
    Create,
    Import,
    Confirm,
    Cancel,
    NextField,
    SubmitAdd,
    SubmitVm,
    SubmitAssign,
    SubmitFork,
    Edit,
    Lazygit,
    /// Open the selected VM's filesystem in the configured file manager.
    OpenFileManager,
    Refresh,
    Help,
    HelpSearch,
    HelpSearchStop,
    /// Start typing into the dashboard project filter.
    Filter,
    FilterStop,
    Quit,
    Back,
    ToggleRaw,
    InsertMode,
    NormalMode,
    ScrollUp,
    NewSnapshot,
    DeleteSnapshot,
    Restore,
    FocusVm,
    StartVm,
    StopVm,
    ApplyVm,
    Shell,
    AssignProject,
    DetachProject,
    ForkWorkspace,
    SetPrimary,
    NewVm,
    DeleteVm,
    DeleteProject,
    DeleteProjectFiles,
    VmConfig,
    GlobalConfig,
    ProjectConfig,
    ProjectConfigSave,
    ProjectConfigLaunch,
    Launch,
    KeepFiles,
    EditConfig,
    ReloadConfig,
    Doctor,
    DoctorSetup,
    DownloadImages,
    Allow,
    Checkpoint,
    Deny,
    ToggleForkMode,
    ToggleReadOnly,
    SaveConfig,
    AddTabNew,
    AddTabLink,
    AddTabClone,
    CloneDelete,
    CloneKeep,
    CompletePath,
    Zoxide,
    Close,
    /// Focus the numbered pane/section (`1`-`4`).
    Pane1,
    Pane2,
    Pane3,
    Pane4,
    /// Open the action palette.
    Palette,
    /// Create a manual git checkpoint for the active project.
    GitCheckpoint,
    /// Open the add-project modal on its clone tab.
    OpenCloneProject,
    /// Quit prompt: choose Leave running and quit.
    QuitLeave,
    /// Quit prompt: toggle "Remember for this VM".
    ToggleRemember,
    /// Check the selected VM for guest updates.
    CheckUpdates,
    /// Open the apply-updates modal for the selected VM.
    ApplyUpdates,
    /// Show the persisted update status modal.
    UpdateStatus,
    /// Move the update modal cursor up one row.
    UpdateModalUp,
    /// Move the update modal cursor down one row.
    UpdateModalDown,
    /// Toggle the update modal row under the cursor.
    UpdateModalToggle,
    /// Toggle the "allow major updates" row.
    UpdateModalToggleMajor,
    /// Apply the selected updates from the update modal.
    UpdateModalApply,
    /// Close the update modal, mark the fingerprint prompted and resume attach.
    UpdateModalClose,
    /// Re-run the update check from the update modal.
    UpdateModalRetry,
    /// Upload the pending host shell dotfile and resume the held attach.
    ShellDotfileApply,
    /// Remember the pending shell dotfile as skipped and resume the held attach.
    ShellDotfileSkip,
}

/// One entry in the action palette. `shortcut` is documentation only; the
/// palette runs the [`ActionId`] directly.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PaletteAction {
    pub label: &'static str,
    pub action: ActionId,
    pub shortcut: Option<&'static str>,
}

pub const PALETTE_ACTIONS: &[PaletteAction] = &[
    PaletteAction {
        label: "Open project + attach",
        action: ActionId::Open,
        shortcut: Some("Enter"),
    },
    PaletteAction {
        label: "New project…",
        action: ActionId::Create,
        shortcut: Some("c"),
    },
    PaletteAction {
        label: "Link existing project…",
        action: ActionId::Import,
        shortcut: Some("h"),
    },
    PaletteAction {
        label: "Clone repository…",
        action: ActionId::OpenCloneProject,
        shortcut: Some("c"),
    },
    PaletteAction {
        label: "Assign project to VM…",
        action: ActionId::AssignProject,
        shortcut: Some("a"),
    },
    PaletteAction {
        label: "Fork workspace…",
        action: ActionId::ForkWorkspace,
        shortcut: Some("f"),
    },
    PaletteAction {
        label: "Detach project…",
        action: ActionId::DetachProject,
        shortcut: Some("D"),
    },
    PaletteAction {
        label: "Delete project…",
        action: ActionId::DeleteProject,
        shortcut: Some("d"),
    },
    PaletteAction {
        label: "New VM…",
        action: ActionId::NewVm,
        shortcut: Some("n"),
    },
    PaletteAction {
        label: "Delete VM…",
        action: ActionId::DeleteVm,
        shortcut: Some("D"),
    },
    PaletteAction {
        label: "VM config…",
        action: ActionId::VmConfig,
        shortcut: Some("e"),
    },
    PaletteAction {
        label: "Project settings…",
        action: ActionId::ProjectConfig,
        shortcut: Some("P"),
    },
    PaletteAction {
        label: "Settings…",
        action: ActionId::GlobalConfig,
        shortcut: Some(","),
    },
    PaletteAction {
        label: "Run doctor",
        action: ActionId::Doctor,
        shortcut: Some("!"),
    },
    PaletteAction {
        label: "Download VM images",
        action: ActionId::DownloadImages,
        shortcut: None,
    },
    PaletteAction {
        label: "Refresh projects and VMs",
        action: ActionId::Refresh,
        shortcut: Some("r"),
    },
    PaletteAction {
        label: "Check for updates",
        action: ActionId::CheckUpdates,
        shortcut: Some("u"),
    },
    PaletteAction {
        label: "Apply updates…",
        action: ActionId::ApplyUpdates,
        shortcut: None,
    },
    PaletteAction {
        label: "Update status",
        action: ActionId::UpdateStatus,
        shortcut: None,
    },
    PaletteAction {
        label: "New snapshot",
        action: ActionId::NewSnapshot,
        shortcut: Some("n"),
    },
    PaletteAction {
        label: "Restore snapshot…",
        action: ActionId::Restore,
        shortcut: Some("Enter"),
    },
    PaletteAction {
        label: "Delete snapshot…",
        action: ActionId::DeleteSnapshot,
        shortcut: Some("d"),
    },
    PaletteAction {
        label: "Start / attach VM",
        action: ActionId::StartVm,
        shortcut: Some("s"),
    },
    PaletteAction {
        label: "Stop VM…",
        action: ActionId::StopVm,
        shortcut: Some("S"),
    },
    PaletteAction {
        label: "Apply VM (restart)",
        action: ActionId::ApplyVm,
        shortcut: Some("A"),
    },
    PaletteAction {
        label: "Attach external console",
        action: ActionId::ToggleRaw,
        shortcut: Some("Enter"),
    },
    PaletteAction {
        label: "Launch agent / command",
        action: ActionId::Launch,
        shortcut: Some("L"),
    },
    PaletteAction {
        label: "Open editor",
        action: ActionId::Edit,
        shortcut: Some("e"),
    },
    PaletteAction {
        label: "Open lazygit",
        action: ActionId::Lazygit,
        shortcut: Some("g"),
    },
    PaletteAction {
        label: "Open VM in file manager",
        action: ActionId::OpenFileManager,
        shortcut: Some("F"),
    },
    PaletteAction {
        label: "Git checkpoint",
        action: ActionId::GitCheckpoint,
        shortcut: Some("c"),
    },
    PaletteAction {
        label: "Key bindings",
        action: ActionId::Help,
        shortcut: Some("?"),
    },
    PaletteAction {
        label: "Back to dashboard",
        action: ActionId::Back,
        shortcut: Some("Esc"),
    },
    PaletteAction {
        label: "Quit hegn",
        action: ActionId::Quit,
        shortcut: Some("q"),
    },
];

/// Filtered palette entries for the current query.
pub fn filter_palette(query: &str) -> Vec<PaletteAction> {
    let query = query.trim().to_lowercase();
    PALETTE_ACTIONS
        .iter()
        .copied()
        .filter(|action| {
            query.is_empty()
                || action.label.to_lowercase().contains(&query)
                || action
                    .shortcut
                    .is_some_and(|shortcut| shortcut.to_lowercase().contains(&query))
        })
        .collect()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FooterHit {
    pub rect: Rect,
    pub action: ActionId,
}

/// Placeholder row rectangles for mouse selection, filled by the renderer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RowHit {
    pub rect: Rect,
    pub index: usize,
}

/// Clickable project section header or tab.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SectionHit {
    pub rect: Rect,
    pub section: ProjectSection,
}

/// Clickable VM section header or tab.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VmSectionHit {
    pub rect: Rect,
    pub section: VmSection,
}

/// Clickable dashboard pane (title, border or body).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PaneHit {
    pub rect: Rect,
    pub pane: Focus,
}

/// Scrollbar geometry and bounds recorded by the renderer for the open modal.
/// The rectangle is the full track, so clicks and drags map to offsets.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ScrollHit {
    pub rect: Rect,
    /// Largest valid scroll offset in lines.
    pub max: usize,
    /// Visible rows, used for page-wise keyboard scrolling.
    pub page: usize,
    /// Offset that was actually rendered (already clamped).
    pub offset: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigOption {
    pub slug: String,
    pub label: String,
    pub description: String,
    pub selected: bool,
}

impl ConfigOption {
    pub fn from_entry(entry: &hegn_agent::profile::ConfigEntry, selected: bool) -> Self {
        Self {
            slug: entry.slug.clone(),
            label: entry.label.clone(),
            description: entry.description.clone(),
            selected,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AddTab {
    New,
    Link,
    Clone,
}

impl AddTab {
    pub const ALL: [Self; 3] = [Self::New, Self::Link, Self::Clone];

    pub fn number(self) -> u8 {
        match self {
            Self::New => 1,
            Self::Link => 2,
            Self::Clone => 3,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::New => "New",
            Self::Link => "Link",
            Self::Clone => "Clone",
        }
    }

    pub fn next(self) -> Self {
        match self {
            Self::New => Self::Link,
            Self::Link => Self::Clone,
            Self::Clone => Self::New,
        }
    }

    pub fn previous(self) -> Self {
        match self {
            Self::New => Self::Clone,
            Self::Link => Self::New,
            Self::Clone => Self::Link,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AddFocus {
    Name,
    Path,
    Url,
    Vm,
    Submit,
}

#[derive(Debug, Clone)]
pub struct AddProjectForm {
    pub tab: AddTab,
    pub focus: AddFocus,
    pub name: String,
    /// Auto-derived names stop updating as soon as the user edits the name.
    pub name_touched: bool,
    pub path: String,
    pub url: String,
    pub vm: Option<String>,
    pub suggestions: Vec<PathBuf>,
    pub suggestion_cursor: Option<usize>,
    pub zoxide_mode: bool,
    /// `Some("clone")` or `Some("scan")` while a worker runs.
    pub busy: Option<String>,
    pub report: Option<RepoReport>,
    pub error: Option<String>,
}

impl AddProjectForm {
    pub fn new(tab: AddTab) -> Self {
        let focus = match tab {
            AddTab::New => AddFocus::Name,
            AddTab::Link => AddFocus::Path,
            AddTab::Clone => AddFocus::Url,
        };
        Self {
            tab,
            focus,
            name: String::new(),
            name_touched: false,
            path: String::new(),
            url: String::new(),
            vm: None,
            suggestions: Vec::new(),
            suggestion_cursor: None,
            zoxide_mode: false,
            busy: None,
            report: None,
            error: None,
        }
    }

    pub fn fields(&self) -> &'static [AddFocus] {
        match self.tab {
            AddTab::New => &[AddFocus::Name, AddFocus::Vm, AddFocus::Submit],
            AddTab::Link => &[
                AddFocus::Path,
                AddFocus::Name,
                AddFocus::Vm,
                AddFocus::Submit,
            ],
            AddTab::Clone => &[
                AddFocus::Url,
                AddFocus::Name,
                AddFocus::Vm,
                AddFocus::Submit,
            ],
        }
    }

    pub fn set_tab(&mut self, tab: AddTab) {
        if self.tab == tab {
            return;
        }
        self.tab = tab;
        self.focus = self.fields()[0];
        self.suggestions.clear();
        self.suggestion_cursor = None;
        self.zoxide_mode = false;
        self.error = None;
    }

    pub fn cycle_tab(&mut self, backwards: bool) {
        self.set_tab(if backwards {
            self.tab.previous()
        } else {
            self.tab.next()
        });
    }

    pub fn cycle_focus(&mut self, backwards: bool) {
        let fields = self.fields();
        let current = fields
            .iter()
            .position(|field| *field == self.focus)
            .unwrap_or(0);
        let next = if backwards {
            (current + fields.len() - 1) % fields.len()
        } else {
            (current + 1) % fields.len()
        };
        self.focus = fields[next];
        if self.focus != AddFocus::Vm {
            self.suggestions.clear();
            self.suggestion_cursor = None;
        }
    }

    pub fn suggestions_open(&self) -> bool {
        !self.suggestions.is_empty() && self.suggestion_cursor.is_some()
    }

    pub fn move_suggestion(&mut self, delta: isize) {
        if self.suggestions.is_empty() {
            return;
        }
        let current = self.suggestion_cursor.unwrap_or(0);
        let len = self.suggestions.len() as isize;
        self.suggestion_cursor = Some((current as isize + delta).rem_euclid(len) as usize);
    }

    pub fn selected_suggestion(&self) -> Option<PathBuf> {
        let index = self.suggestion_cursor?;
        self.suggestions.get(index).cloned()
    }

    pub fn clear_suggestions(&mut self) {
        self.suggestions.clear();
        self.suggestion_cursor = None;
    }
}

#[derive(Debug, Clone)]
pub struct CloneReportModal {
    pub name: String,
    pub path: PathBuf,
    pub vm: Option<String>,
    pub report: RepoReport,
    pub scroll: usize,
}

#[derive(Debug, Clone)]
pub struct SecurityPrompt {
    pub command: String,
    pub project: PathBuf,
    pub inspection: Inspection,
    pub error: Option<String>,
    pub scroll: usize,
}

#[derive(Debug, Clone)]
pub enum ConfirmAction {
    DeleteSnapshot(String),
    RestoreSnapshot(Box<SnapshotMeta>),
    SetupEnvironment,
    /// Restart a VM so a changed config or membership takes effect.
    ApplyVm(String),
    /// Install CLI completions for the detected shell on first TUI launch.
    InstallCompletions(hegn_completions::CompletionShell),
}

#[derive(Debug, Clone)]
pub struct ConfirmPrompt {
    pub title: String,
    pub message: String,
    pub confirm_label: String,
    pub action: ConfirmAction,
    pub scroll: usize,
}

/// Action chosen in the quit prompt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QuitChoice {
    /// Quit and leave the target VM running.
    LeaveRunning,
    /// Stop the target VM with a snapshot, then quit.
    StopWithSnapshot,
}

/// Prompt shown when the selected running VM's `quit_action` is `ask`.
///
/// Every field is owned by the prompt so the modal keeps naming the same VM
/// even if the dashboard selection moves behind it.
#[derive(Debug, Clone)]
pub struct QuitPrompt {
    pub vm: String,
    pub choice: QuitChoice,
    pub remember: bool,
}

impl QuitPrompt {
    pub fn new(vm: impl Into<String>) -> Self {
        Self {
            vm: vm.into(),
            choice: QuitChoice::LeaveRunning,
            remember: false,
        }
    }

    pub fn toggle_remember(&mut self) {
        self.remember = !self.remember;
    }
}

#[derive(Debug, Clone)]
pub struct DoctorModal {
    pub report: DoctorReport,
    pub downloading: bool,
    pub setting_up: bool,
    /// The failure that opened the modal, if any.
    pub error: Option<String>,
    pub scroll: usize,
}

impl DoctorModal {
    pub fn new(report: DoctorReport) -> Self {
        Self {
            report,
            downloading: false,
            setting_up: false,
            error: None,
            scroll: 0,
        }
    }

    pub fn with_error(report: DoctorReport, error: impl Into<String>) -> Self {
        Self {
            report,
            downloading: false,
            setting_up: false,
            error: Some(error.into()),
            scroll: 0,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ConfigStepHit {
    pub rect: Rect,
    pub field: ConfigField,
    pub step: i8,
}

/// Clickable tab in the settings modal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ConfigTabHit {
    pub rect: Rect,
    pub page: ConfigPage,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CreateVmFocus {
    Name,
    Harness,
    Shell,
    Vcpus,
    Memory,
    Configs,
    Create,
}

/// Display label for an optional harness (`none` when unset).
pub fn harness_label(harness: Option<Harness>) -> &'static str {
    harness.map(Harness::label).unwrap_or("none")
}

/// Choices for the optional harness dropdown: `none` followed by the agents.
pub fn harness_options() -> [Option<Harness>; 8] {
    let mut options = [None; 8];
    for (index, harness) in Harness::ALL.into_iter().enumerate() {
        options[index + 1] = Some(harness);
    }
    options
}

/// Cycle the optional harness by `dir` steps, wrapping through `none`.
pub fn cycle_optional_harness(current: Option<Harness>, dir: i8) -> Option<Harness> {
    hegn_shared::math::cycle_value(&harness_options(), &current, dir as isize)
}

/// Cycle the VM shell by `dir` steps, wrapping through all shells.
pub fn cycle_shell(current: Shell, dir: i8) -> Shell {
    hegn_shared::math::cycle_value(&Shell::ALL, &current, dir as isize)
}

/// Form for `hegn vm create` (the `v`/`n` path on the VM screen).
#[derive(Debug, Clone)]
pub struct CreateVmForm {
    pub name: String,
    pub harness: Option<Harness>,
    pub shell: Shell,
    pub vcpus: u8,
    pub memory_mib: u32,
    pub focus: CreateVmFocus,
    pub configs: Vec<ConfigOption>,
    pub config_cursor: usize,
    pub error: Option<String>,
}

impl CreateVmForm {
    pub fn new(
        default_harness: Option<Harness>,
        default_shell: Shell,
        vcpus: u8,
        memory_mib: u32,
    ) -> Self {
        Self {
            name: String::new(),
            harness: default_harness,
            shell: default_shell,
            vcpus,
            memory_mib,
            focus: CreateVmFocus::Name,
            configs: hegn_config::PRESETS
                .iter()
                .map(|preset| ConfigOption {
                    slug: preset.slug.to_string(),
                    label: preset.label.to_string(),
                    description: preset.description.to_string(),
                    selected: false,
                })
                .collect(),
            config_cursor: 0,
            error: None,
        }
    }

    /// Replace the list with the store's built-in and user configs while
    /// keeping the current selection.
    pub fn load_configs(&mut self, entries: &[hegn_agent::profile::ConfigEntry]) {
        let selected: Vec<String> = self
            .configs
            .iter()
            .filter(|config| config.selected)
            .map(|config| config.slug.clone())
            .collect();
        self.configs = entries
            .iter()
            .map(|entry| ConfigOption::from_entry(entry, selected.contains(&entry.slug)))
            .collect();
        self.config_cursor = self.config_cursor.min(self.configs.len().saturating_sub(1));
    }

    pub fn selected_configs(&self) -> Vec<String> {
        self.configs
            .iter()
            .filter(|config| config.selected)
            .map(|config| config.slug.clone())
            .collect()
    }

    pub(super) fn cycle_focus(&mut self, backwards: bool) {
        let order = [
            CreateVmFocus::Name,
            CreateVmFocus::Harness,
            CreateVmFocus::Shell,
            CreateVmFocus::Vcpus,
            CreateVmFocus::Memory,
            CreateVmFocus::Configs,
            CreateVmFocus::Create,
        ];
        let current = order.iter().position(|f| *f == self.focus).unwrap_or(0);
        let next = if backwards {
            (current + order.len() - 1) % order.len()
        } else {
            (current + 1) % order.len()
        };
        self.focus = order[next];
    }
}

/// Choose an existing VM for a project, or an unassigned project for a VM.
#[derive(Debug, Clone)]
pub struct AssignProjectForm {
    /// Project being assigned; empty when the user still picks one.
    pub project: Option<String>,
    /// Fixed target VM; empty when the user still picks one.
    pub vm: Option<String>,
    pub candidates: Vec<String>,
    pub cursor: usize,
    pub read_only: bool,
    pub error: Option<String>,
}

impl AssignProjectForm {
    /// Pick the VM that receives `project`.
    pub fn for_project(project: impl Into<String>, vms: Vec<String>) -> Self {
        Self {
            project: Some(project.into()),
            vm: None,
            candidates: vms,
            cursor: 0,
            read_only: false,
            error: None,
        }
    }

    /// Pick the project that joins `vm`.
    pub fn for_vm(vm: impl Into<String>, projects: Vec<String>) -> Self {
        Self {
            project: None,
            vm: Some(vm.into()),
            candidates: projects,
            cursor: 0,
            read_only: false,
            error: None,
        }
    }

    pub fn selected(&self) -> Option<&str> {
        self.candidates.get(self.cursor).map(String::as_str)
    }

    pub(super) fn cycle(&mut self, delta: isize) {
        if self.candidates.is_empty() {
            return;
        }
        let len = self.candidates.len() as isize;
        self.cursor = (self.cursor as isize + delta).rem_euclid(len) as usize;
    }
}

/// Fork a project into an isolated clone or a nested git worktree.
#[derive(Debug, Clone)]
pub struct ForkWorkspaceForm {
    pub parent: String,
    pub vm: String,
    pub name: String,
    pub mode: ForkMode,
    pub error: Option<String>,
}

impl ForkWorkspaceForm {
    pub fn new(parent: impl Into<String>, vm: impl Into<String>) -> Self {
        let parent = parent.into();
        let vm = vm.into();
        let name = format!("{parent}-fork");
        Self {
            parent,
            vm,
            name,
            mode: ForkMode::Clone,
            error: None,
        }
    }

    pub fn toggle_mode(&mut self) {
        self.mode = match self.mode {
            ForkMode::Clone => ForkMode::Worktree,
            ForkMode::Worktree => ForkMode::Clone,
        };
    }

    pub fn mode_label(&self) -> &'static str {
        match self.mode {
            ForkMode::Clone => "clone",
            ForkMode::Worktree => "worktree",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeleteVmStage {
    Confirm,
    Files,
}

#[derive(Debug, Clone)]
pub struct DeleteVmModal {
    pub vm: VmSummary,
    /// Exported members that will be unassigned, never deleted.
    pub members: usize,
    pub stage: DeleteVmStage,
    pub error: Option<String>,
    pub scroll: usize,
}

#[derive(Debug, Clone)]
pub struct DetachProjectModal {
    pub project: String,
    pub vm: String,
    pub scroll: usize,
}

#[derive(Debug, Clone)]
pub struct DeleteProjectModal {
    pub project: Project,
    /// Git state shown before deletion so the user can decide about files.
    pub git: GitSummary,
    /// VMs referenced by the project (unassigned, never deleted).
    pub vms: Vec<String>,
    pub scroll: usize,
}

/// Editable per-project settings: presentation keys from `hegn.toml` and the
/// registry's read-only export flag.
///
/// V2 keeps only presentation keys in `hegn.toml`; the VM tool profile,
/// packages and harness live in the VM config, and membership lives in the
/// registry. Read-only is shown here for convenience but still persisted to the
/// registry, never to `hegn.toml`.
#[derive(Debug, Clone)]
pub struct ProjectConfigForm {
    pub project: PathBuf,
    pub launch: Option<String>,
    pub integration: Option<Integration>,
    pub auto_start: Option<bool>,
    /// VM the project is assigned to; `None` when unassigned.
    pub vm: Option<String>,
    /// Current registry read-only export flag.
    pub read_only: bool,
    /// False for unassigned projects and worktrees (which inherit their parent).
    pub read_only_editable: bool,
    pub row: usize,
    pub error: Option<String>,
}

impl ProjectConfigForm {
    pub const ROWS: usize = 4;

    pub fn new(project: PathBuf, meta: &ProjectMeta, entry: Option<&ProjectEntry>) -> Self {
        let vm = entry.and_then(|entry| entry.vm.clone());
        let read_only_editable =
            vm.is_some() && entry.is_none_or(|entry| entry.kind != ProjectKind::Worktree);
        Self {
            project,
            launch: meta.launch.clone(),
            integration: meta.integration,
            auto_start: meta.auto_start,
            vm,
            read_only: entry.is_some_and(|entry| entry.read_only),
            read_only_editable,
            row: 0,
            error: None,
        }
    }

    /// Move the row cursor with wrap-around.
    pub fn select(&mut self, delta: isize) {
        self.row = (self.row as isize + delta).rem_euclid(Self::ROWS as isize) as usize;
    }
}

/// Search state for the help modal. `/` starts editing the query, so typed
/// characters filter the keybinding list instead of triggering shortcuts.
#[derive(Debug, Clone, Default)]
pub struct HelpState {
    pub query: String,
    pub searching: bool,
    pub scroll: usize,
}

impl HelpState {
    /// Case-insensitive search across the section title, keybinding and
    /// description. Every whitespace-separated term must match somewhere.
    pub fn matches(&self, section: &str, key: &str, description: &str) -> bool {
        self.matches_fields(&[section, key, description])
    }

    /// Case-insensitive search across every visible help column. Every
    /// whitespace-separated term must match somewhere.
    pub fn matches_fields(&self, fields: &[&str]) -> bool {
        let query = self.query.trim().to_lowercase();
        if query.is_empty() {
            return true;
        }
        let haystack = fields.join(" ").to_lowercase();
        query.split_whitespace().all(|term| haystack.contains(term))
    }
}

/// Action palette: a typed substring filter over [`PALETTE_ACTIONS`] labels and
/// shortcuts.
#[derive(Debug, Clone, Default)]
pub struct PaletteState {
    pub query: String,
    pub cursor: usize,
    pub scroll: usize,
}

impl PaletteState {
    pub fn actions(&self) -> Vec<PaletteAction> {
        filter_palette(&self.query)
    }

    pub fn clamp(&mut self) {
        let len = self.actions().len();
        if len == 0 {
            self.cursor = 0;
            self.scroll = 0;
        } else if self.cursor >= len {
            self.cursor = len - 1;
        }
    }
}

#[derive(Debug, Clone)]
pub enum Modal {
    Palette(PaletteState),
    AddProject(AddProjectForm),
    CloneReport(CloneReportModal),
    Doctor(DoctorModal),
    Security(SecurityPrompt),
    Confirm(ConfirmPrompt),
    Quit(QuitPrompt),
    Config(ConfigForm),
    CreateVm(CreateVmForm),
    AssignProject(AssignProjectForm),
    ForkWorkspace(ForkWorkspaceForm),
    DeleteVm(DeleteVmModal),
    DetachProject(DetachProjectModal),
    DeleteProject(DeleteProjectModal),
    ProjectConfig(ProjectConfigForm),
    Help(HelpState),
    Updates(UpdateModalState),
    ShellDotfile(ShellDotfileModal),
    Error {
        title: String,
        message: String,
        scroll: usize,
    },
}

/// Main TUI state.
pub struct App {
    pub config: Config,
    pub store: StateStore,
    pub projects: Vec<Project>,
    pub visible: Vec<usize>,
    pub selected: usize,
    pub query: String,
    pub searching: bool,
    pub focus: Focus,
    pub screen: Screen,
    /// Project whose dedicated screen is open, frozen while the user browses.
    pub open_project: Option<PathBuf>,
    /// VM whose reusable screen is open.
    pub vm_open: Option<String>,
    pub project_view: ProjectView,
    /// True while the terminal pane has keyboard focus in [`ProjectView::Split`].
    pub terminal_focus: bool,
    /// Clickable section headers recorded by the renderer.
    pub section_hits: Vec<SectionHit>,
    /// Clickable VM section headers.
    pub vm_section_hits: Vec<VmSectionHit>,
    /// Clickable terminal pane and collapsed strip for mouse focus.
    pub terminal_hit: Option<Rect>,
    pub terminal_strip_hit: Option<Rect>,
    pub modal: Option<Modal>,
    /// Lifecycle of the VM the embedded console is attached to.
    pub vm: VmStatus,
    /// VM name the embedded console is attached to, when any.
    pub attached_vm: Option<String>,
    /// Health line parsed from the selected VM's serial log.
    pub health: Option<VmHealth>,
    pub snapshots: Vec<SnapshotMeta>,
    pub selected_snapshot: usize,
    /// Indices into [`App::snapshots`] for the open project's VM.
    pub project_snapshots: Vec<usize>,
    pub project_snapshot_selected: usize,
    /// Indices into [`App::snapshots`] for the open VM screen's VM.
    pub vm_snapshots: Vec<usize>,
    pub vm_snapshot_selected: usize,
    pub snapshot_rows: Vec<RowHit>,
    /// Private project registry entries, refreshed with the project scan.
    pub project_entries: Vec<ProjectEntry>,
    pub vms: Vec<VmSummary>,
    /// Indices into [`App::vms`] for the selected project.
    pub vm_visible: Vec<usize>,
    pub vm_selected: usize,
    /// Selected row in the dashboard's all-VM pane.
    pub dashboard_vm_selected: usize,
    /// Clickable rows in the dashboard's all-VM pane.
    pub dashboard_vm_rows: Vec<RowHit>,
    /// Clickable dashboard panes for focus and wheel routing.
    pub dashboard_panes: Vec<PaneHit>,
    pub(super) vm_project: Option<PathBuf>,
    pub vm_rows: Vec<RowHit>,
    /// Projects assigned to [`App::vm_open`].
    pub vm_members: Vec<ProjectEntry>,
    pub vm_member_selected: usize,
    pub vm_member_rows: Vec<RowHit>,
    pub project_rows: Vec<RowHit>,
    /// Settings read from the open project's `hegn.toml`.
    pub project_meta: ProjectMeta,
    pub session: Option<Box<dyn TerminalConsole>>,
    pub terminal: TerminalBuffer,
    pub input: String,
    pub terminal_mode: TerminalMode,
    pub scroll: usize,
    pub toast: Option<Toast>,
    /// VMs whose pending config/membership change has not been applied yet.
    ///
    /// This is a TUI-session hint only and is never persisted.
    pub pending_apply: BTreeSet<String>,
    /// Last persisted guest update state per VM, refreshed with the VM list.
    pub update_states: BTreeMap<String, UpdateState>,
    /// VMs with an update apply in flight (`↻` badge).
    pub update_busy: BTreeSet<String>,
    /// Attach held back while the update modal is open; resumed on close.
    pub pending_update_attach: Option<PendingUpdateAttach>,
    /// Attach held back while the shell dotfile modal is open or its upload
    /// is running; resumed when the decision completes.
    pub pending_shell_dotfile_attach: Option<PendingUpdateAttach>,
    /// In-flight VM image download, rendered as a progress notification.
    pub download: Option<hegn_images::DownloadProgress>,
    /// First-boot harness provisioning, rendered above the download/toast.
    pub provision: Option<hegn_agent::provision::ProvisionProgress>,
    /// Command waiting for the VM (and its preset) to become ready.
    pub pending_launch: Option<PendingLaunch>,
    /// VM whose SSH handshake finished; the event loop attaches it next.
    pub pending_attach: Option<PendingAttach>,
    /// SSH attach worker that is still waiting for sshd.
    pub(super) ssh_attach_in_flight: Option<SshAttachRequest>,
    /// Mounted VM path waiting for the event loop to start the file manager.
    pub(super) pending_file_manager: Option<PendingFileManager>,
    /// Monotonic generation for [`App::ssh_attach_in_flight`].
    pub(super) ssh_attach_sequence: u64,
    /// Provisioning progress arrived before the console was attached.
    pub(super) provision_running: bool,
    /// The "preset ready" marker arrived before the console was attached.
    pub(super) provision_ready_seen: bool,
    pub footer_hits: Vec<FooterHit>,
    /// Settings rows and `‹ ›` steppers recorded by the renderer.
    pub config_rows: Vec<RowHit>,
    pub config_steppers: Vec<ConfigStepHit>,
    pub config_tabs: Vec<ConfigTabHit>,
    /// Clickable input rows inside the open modal.
    pub modal_fields: Vec<RowHit>,
    /// Clickable suggestion/choice rows inside the open modal.
    pub modal_rows: Vec<RowHit>,
    /// Settings row under the mouse pointer.
    pub config_hover: Option<usize>,
    /// Footer button under the mouse pointer, for the inverted hover style.
    pub hovered: Option<ActionId>,
    /// VM whose snapshot stop must finish before the TUI exits.
    pub pending_quit: Option<String>,
    /// Scrollbar geometry of the open modal, recorded by the renderer.
    pub modal_scroll: Option<ScrollHit>,
    /// Pointer is over the modal scrollbar track.
    pub scroll_hover: bool,
    /// Left mouse button is dragging the modal scrollbar.
    pub scroll_dragging: bool,
    pub should_quit: bool,
    pub loading: bool,
    pub(super) loading_since: Option<Instant>,
    pub session_closed_reported: bool,
    pub viewport: (u16, u16),
    pub tick: u64,
    pub(super) security_engine: SecurityEngine,
    /// Plan and form waiting for the security prompt to allow a clone.
    pub(super) pending_clone: Option<(hegn_project::ClonePlan, AddProjectForm)>,
    /// The add-project form that owns the running clone worker.
    ///
    /// Completion only updates that modal; replacing an unrelated modal would
    /// steal focus from whatever the user opened while the clone ran.
    pub(super) clone_modal: Option<AddProjectForm>,
    pub(super) clone_started: Option<Instant>,
    /// In-flight background jobs that are not represented by a dedicated field.
    pub(super) busy_jobs: Vec<BusyJob>,
    pub(super) busy_sequence: u64,
    /// Resolved guest mount paths per VM, refreshed outside the render path.
    pub(super) guest_paths: HashMap<String, HashMap<String, String>>,
    /// Cached per-VM profile lists so `draw()` never parses `vm.toml` on disk.
    pub vm_profiles: HashMap<String, Vec<String>>,
    /// Cached `config.vm_assets_ready()` so `draw()` never stats images per frame.
    pub assets_ready: bool,
    /// O(1) lookup indexes from raw and canonical project paths into
    /// `project_entries` and `projects`, avoiding per-frame `canonicalize()` storms.
    pub(super) project_entry_index: HashMap<PathBuf, usize>,
    pub(super) project_alias_index: HashMap<PathBuf, usize>,
    /// Cached zoxide database: outer `None` means not queried yet.
    pub(super) zoxide_cache: Option<Option<Vec<PathBuf>>>,
    /// First-launch shell completions prompt waiting for a startup modal (such
    /// as the doctor) to close first.
    pub(super) pending_completions_prompt: Option<hegn_completions::CompletionShell>,
    pub(super) last_click: Option<(Instant, String)>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn help_search_matches_all_terms_case_insensitively() {
        let mut help = HelpState::default();
        assert!(help.matches("Projects", "c", "create project"));

        help.query = "CHECKPOINT".into();
        assert!(help.matches("Security", "c", "create git checkpoint, then allow"));
        assert!(!help.matches("Snapshots", "Enter", "restore selected snapshot"));

        help.query = "stop snapshot".into();
        assert!(
            !help.matches("Vm", "S", "stop selected VM"),
            "every query term must match"
        );

        help.query = "terminal".into();
        assert!(
            help.matches("Terminal", "Enter", "attach the VM"),
            "the section title is searchable too"
        );
    }

    #[test]
    fn add_project_tabs_and_focus_follow_the_selected_variant() {
        let mut form = AddProjectForm::new(AddTab::New);
        assert_eq!(
            form.fields(),
            [AddFocus::Name, AddFocus::Vm, AddFocus::Submit]
        );
        form.cycle_focus(false);
        assert_eq!(form.focus, AddFocus::Vm);
        form.cycle_focus(false);
        assert_eq!(form.focus, AddFocus::Submit);
        form.cycle_focus(false);
        assert_eq!(form.focus, AddFocus::Name, "forward cycles wrap");
        form.set_tab(AddTab::Link);
        assert_eq!(
            form.fields(),
            [
                AddFocus::Path,
                AddFocus::Name,
                AddFocus::Vm,
                AddFocus::Submit
            ]
        );
        form.set_tab(AddTab::Clone);
        assert_eq!(form.focus, AddFocus::Url);
        form.cycle_tab(false);
        assert_eq!(form.tab, AddTab::New);
        form.cycle_tab(true);
        assert_eq!(form.tab, AddTab::Clone);
    }

    #[test]
    fn harness_dropdown_includes_none_and_all_agents() {
        let options = harness_options();
        assert_eq!(options.len(), 8);
        assert_eq!(options[0], None);
        for (option, harness) in options[1..].iter().zip(Harness::ALL) {
            assert_eq!(*option, Some(harness));
        }
        assert_eq!(cycle_optional_harness(None, 1), Some(Harness::Opencode));
        assert_eq!(cycle_optional_harness(None, -1), Some(Harness::GeminiCli));
        assert_eq!(cycle_optional_harness(Some(Harness::GeminiCli), 1), None);
        assert_eq!(harness_label(None), "none");
        assert_eq!(harness_label(Some(Harness::Opencode)), "OpenCode");
        assert_eq!(cycle_shell(Shell::Bash, 1), Shell::Zsh);
        assert_eq!(cycle_shell(Shell::Bash, -1), Shell::Fish);
    }

    #[test]
    fn create_vm_form_cycles_and_toggles_configs() {
        let mut form = CreateVmForm::new(None, Shell::Bash, 2, 2048);
        assert_eq!(form.focus, CreateVmFocus::Name);
        for expected in [
            CreateVmFocus::Harness,
            CreateVmFocus::Shell,
            CreateVmFocus::Vcpus,
            CreateVmFocus::Memory,
            CreateVmFocus::Configs,
            CreateVmFocus::Create,
            CreateVmFocus::Name,
        ] {
            form.cycle_focus(false);
            assert_eq!(form.focus, expected);
        }
        assert!(form.selected_configs().is_empty());
        form.configs[0].selected = true;
        form.configs[2].selected = true;
        assert_eq!(
            form.selected_configs(),
            vec!["rust".to_string(), "node".to_string()]
        );
    }

    #[test]
    fn project_config_form_cycles_its_focus() {
        let mut config = ProjectConfigForm::new(
            PathBuf::from("/projects/demo"),
            &ProjectMeta::default(),
            None,
        );
        assert_eq!(config.row, 0);
        config.select(-1);
        assert_eq!(config.row, ProjectConfigForm::ROWS - 1);
        config.select(1);
        assert_eq!(config.row, 0);
        config.select(1);
        assert_eq!(config.row, 1);
    }

    #[test]
    fn assign_and_fork_forms_cycle_choices() {
        let mut assign = AssignProjectForm::for_project("demo", vec!["one".into(), "two".into()]);
        assert_eq!(assign.project.as_deref(), Some("demo"));
        assert_eq!(assign.selected(), Some("one"));
        assign.cycle(-1);
        assert_eq!(assign.selected(), Some("two"));
        assign.cycle(1);
        assert_eq!(assign.selected(), Some("one"));
        let assign = AssignProjectForm::for_vm("rust", vec!["demo".into()]);
        assert_eq!(assign.vm.as_deref(), Some("rust"));
        assert_eq!(assign.project, None);

        let mut fork = ForkWorkspaceForm::new("demo", "rust");
        assert_eq!(fork.mode, ForkMode::Clone);
        assert_eq!(fork.name, "demo-fork");
        fork.toggle_mode();
        assert_eq!(fork.mode_label(), "worktree");
        fork.toggle_mode();
        assert_eq!(fork.mode_label(), "clone");
    }

    #[test]
    fn health_parser_takes_the_last_guest_line() {
        let parsed = VmHealth::parse(
            "boot\nhegn-health v1 apt=2 checked=1700000000 reason=ok\n\
             hegn-health v1 apt=5 checked=1700003600 reason=ok\n",
        )
        .unwrap();
        assert_eq!(parsed.apt, Some(5));
        assert_eq!(parsed.reason, "ok");
        assert!(parsed.checked.is_some());
        assert!(VmHealth::parse("no health line").is_none());
    }

    #[test]
    fn section_lookup_maps_focus_round_trip() {
        for section in ProjectSection::ALL {
            assert_eq!(ProjectSection::from_focus(section.focus()), section);
        }
        for section in VmSection::ALL {
            assert_eq!(VmSection::from_focus(section.focus()), section);
        }
    }

    #[test]
    fn palette_filters_labels_and_shortcuts() {
        assert!(
            filter_palette("P")
                .iter()
                .any(|entry| entry.action == ActionId::ProjectConfig)
        );
        assert!(
            filter_palette(",")
                .iter()
                .any(|entry| entry.action == ActionId::GlobalConfig)
        );
        assert!(
            filter_palette("!")
                .iter()
                .any(|entry| entry.action == ActionId::Doctor)
        );
        assert!(
            filter_palette("doctor")
                .iter()
                .any(|entry| entry.action == ActionId::Doctor)
        );
        assert!(!filter_palette("space").iter().any(|entry| matches!(
            entry.action,
            ActionId::ProjectConfig | ActionId::GlobalConfig | ActionId::Doctor
        )));
    }

    #[test]
    fn palette_lists_the_open_file_manager_action() {
        let entry = PALETTE_ACTIONS
            .iter()
            .find(|entry| entry.action == ActionId::OpenFileManager)
            .expect("missing palette entry for OpenFileManager");
        assert_eq!(entry.label, "Open VM in file manager");
        assert_eq!(entry.shortcut, Some("F"));
        assert!(
            filter_palette("file manager")
                .iter()
                .any(|entry| entry.action == ActionId::OpenFileManager)
        );
    }

    #[test]
    fn palette_lists_update_actions() {
        for (action, label, shortcut) in [
            (ActionId::CheckUpdates, "Check for updates", Some("u")),
            (ActionId::ApplyUpdates, "Apply updates…", None),
            (ActionId::UpdateStatus, "Update status", None),
        ] {
            assert!(
                PALETTE_ACTIONS.iter().any(|entry| entry.action == action
                    && entry.label == label
                    && entry.shortcut == shortcut),
                "missing palette entry for {action:?}"
            );
        }
        assert!(
            filter_palette("for updates")
                .iter()
                .any(|entry| entry.action == ActionId::CheckUpdates)
        );
        assert!(
            filter_palette("apply updates")
                .iter()
                .any(|entry| entry.action == ActionId::ApplyUpdates)
        );
        assert!(
            filter_palette("update status")
                .iter()
                .any(|entry| entry.action == ActionId::UpdateStatus)
        );
    }
}
