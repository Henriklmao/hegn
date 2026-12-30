//! VM lifecycle from the UI side: starting and attaching consoles, failures and
//! the confirmations that precede destructive VM operations.

use std::path::PathBuf;
use std::time::Instant;

use chrono::Utc;
use hegn_config::updates::UpdateMode;
use hegn_config::vm::VmStore;
use hegn_project as project;
use hegn_vm::console::TerminalConsole;
use hegn_vm::manager::update_state;

use super::*;

impl App {
    pub(super) fn open_terminal(&mut self) -> Vec<Effect> {
        if self.screen == Screen::Vm {
            return self.attach_active_vm();
        }
        if self.open_project.is_none() && self.session.is_none() {
            self.project_view = ProjectView::Split;
            self.terminal_focus = true;
            self.terminal_mode = TerminalMode::Insert;
            return Vec::new();
        }
        let vm = self
            .active_vm_name()
            .or_else(|| self.session.as_ref().map(|s| s.vm_name().to_string()));
        if let Some(name) = vm.clone() {
            let attached = self
                .session
                .as_ref()
                .is_some_and(|session| session.vm_name() == name);
            if attached && self.session_active() {
                self.project_view = ProjectView::Split;
                self.terminal_focus = true;
                self.terminal_mode = TerminalMode::Insert;
                return Vec::new();
            }
            self.attach_vm(&name)
        } else {
            self.start_project_vm()
        }
    }

    pub(super) fn effect_for_open_project(
        &self,
        effect: impl FnOnce(PathBuf) -> Effect,
    ) -> Vec<Effect> {
        self.open_project
            .clone()
            .map(|path| vec![effect(path)])
            .unwrap_or_default()
    }

    /// Attach the VM of the open project or the VM screen.
    pub(super) fn attach_active_vm(&mut self) -> Vec<Effect> {
        if self.screen == Screen::Vm {
            let Some(vm) = self.vm_open.clone() else {
                self.toast("no VM selected", ToastLevel::Warn);
                return Vec::new();
            };
            let attached = self
                .session
                .as_ref()
                .is_some_and(|session| session.vm_name() == vm);
            if attached && self.session_active() {
                self.project_view = ProjectView::Split;
                self.terminal_focus = true;
                self.terminal_mode = TerminalMode::Insert;
                return Vec::new();
            }
            return self.attach_vm(&vm);
        }
        self.attach_project_vm()
    }

    /// Attach the active VM over SSH, booting it first when needed.
    pub(super) fn attach_active_vm_ssh(&mut self) -> Vec<Effect> {
        let vm = self.active_vm_name().or_else(|| {
            self.session
                .as_ref()
                .map(|session| session.vm_name().to_string())
        });
        let Some(vm) = vm else {
            self.toast("no VM selected", ToastLevel::Warn);
            return Vec::new();
        };
        self.request_ssh_attach(vm)
    }

    /// Queue the external SSH attach; the worker starts the VM and waits for
    /// sshd before the event loop suspends the TUI.
    ///
    /// A repeated request for the same VM is ignored until the worker reports
    /// Ready or Failed, so a double Enter cannot spawn two SSH workers.
    pub(super) fn request_ssh_attach(&mut self, vm: String) -> Vec<Effect> {
        if let Some(in_flight) = &self.ssh_attach_in_flight
            && in_flight.vm == vm
        {
            self.toast(
                format!("SSH attach to {vm} is already in progress…"),
                ToastLevel::Info,
            );
            return Vec::new();
        }
        let project = self.attach_project_path();
        if let Some(effects) = self.update_gate_attach(&vm, project.clone(), PendingAttachKind::Ssh)
        {
            return effects;
        }
        if let Some(effects) =
            self.shell_dotfile_gate_attach(&vm, project.clone(), PendingAttachKind::Ssh)
        {
            return effects;
        }
        self.request_ssh_attach_inner(vm, project)
    }

    fn request_ssh_attach_inner(&mut self, vm: String, project: Option<PathBuf>) -> Vec<Effect> {
        if let Some(in_flight) = &self.ssh_attach_in_flight
            && in_flight.vm == vm
        {
            self.toast(
                format!("SSH attach to {vm} is already in progress…"),
                ToastLevel::Info,
            );
            return Vec::new();
        }
        if self.session.is_some() && !self.session_active() {
            self.detach_console();
            self.attached_vm = None;
        }
        self.pending_launch = None;
        self.pending_attach = None;
        self.ssh_attach_sequence = self.ssh_attach_sequence.wrapping_add(1);
        let request = self.ssh_attach_sequence;
        self.ssh_attach_in_flight = Some(SshAttachRequest {
            vm: vm.clone(),
            project: project.clone(),
            request,
            started: Instant::now(),
        });
        self.vm.note = Some(format!("preparing SSH attach to {vm}"));
        vec![Effect::AttachSsh {
            vm,
            project,
            request,
        }]
    }

    /// VM and project an attach started right now would target.
    fn ssh_attach_target(&self) -> Option<(String, Option<PathBuf>)> {
        let vm = self
            .active_vm_name()
            .or_else(|| self.session.as_ref().map(|s| s.vm_name().to_string()))?;
        Some((vm, self.attach_project_path()))
    }

    /// Accept the matching SSH-ready result and queue the attach.
    ///
    /// Returns false for a stale worker: a superseded request must not
    /// overwrite a newer one.
    pub fn handle_ssh_ready(&mut self, request: u64, vm: String, project: Option<PathBuf>) -> bool {
        let matches = self
            .ssh_attach_in_flight
            .as_ref()
            .is_some_and(|in_flight| in_flight.request == request && in_flight.vm == vm);
        if !matches {
            return false;
        }
        self.ssh_attach_in_flight = None;
        self.vm.note = None;
        self.pending_attach = Some(PendingAttach {
            vm,
            project,
            request,
        });
        true
    }

    /// Accept the matching SSH failure and drop every pending attach.
    pub fn handle_ssh_failed(&mut self, request: u64, vm: &str) -> bool {
        let matches = self
            .ssh_attach_in_flight
            .as_ref()
            .is_some_and(|in_flight| in_flight.request == request && in_flight.vm == vm);
        if !matches {
            return false;
        }
        self.ssh_attach_in_flight = None;
        self.pending_attach = None;
        self.vm.note = None;
        true
    }

    /// Take a ready attach only while it still matches the current target.
    ///
    /// The user can switch screens or VMs while sshd is starting. Attaching a
    /// stale VM/project would surprise them, so the queued request is dropped
    /// with a short note instead.
    pub fn take_pending_attach(&mut self) -> Option<PendingAttach> {
        let attach = self.pending_attach.take()?;
        let matches = self
            .ssh_attach_target()
            .is_some_and(|(vm, project)| vm == attach.vm && project == attach.project);
        if matches {
            return Some(attach);
        }
        self.vm.note =
            Some("SSH attach target changed; press s to attach the current VM".to_string());
        self.toast(
            "attach target changed — not attaching the selected VM",
            ToastLevel::Warn,
        );
        None
    }

    /// Project that an attach should start in.
    ///
    /// On the VM screen the selected member wins; elsewhere the open project
    /// wins over the dashboard selection.
    pub(super) fn attach_project_path(&self) -> Option<PathBuf> {
        if self.screen == Screen::Vm
            && let Some(member) = self.vm_members.get(self.vm_member_selected)
        {
            return Some(member.path.clone());
        }
        self.active_project()
            .map(|project| project.path.clone())
            .or_else(|| self.open_project.clone())
    }

    /// Open the update modal instead of attaching when a new update
    /// fingerprint is pending for `vm`.
    ///
    /// Fresh persisted status opens the modal immediately; stale or missing
    /// status opens it in checking state and asks the worker for a check. A
    /// clean fingerprint, disabled policy or unreadable state returns `None`
    /// so the caller attaches normally.
    fn update_gate_attach(
        &mut self,
        vm: &str,
        project: Option<PathBuf>,
        kind: PendingAttachKind,
    ) -> Option<Vec<Effect>> {
        let vm_cfg = VmStore::new(&self.config).load(vm).ok()?;
        let effective = self.config.updates.resolve(vm_cfg.updates.as_ref());
        if effective.mode == UpdateMode::Off || !effective.prompt_on_attach {
            return None;
        }
        let state = update_state::load(&self.config, &vm_cfg).ok()?;
        let fingerprint = state.fingerprint.as_deref()?;
        if state.prompted_fingerprint.as_deref() == Some(fingerprint) {
            return None;
        }
        self.update_states.insert(vm.to_string(), state.clone());
        let fresh = state.checked_at.is_some_and(|checked| {
            Utc::now().signed_duration_since(checked)
                < chrono::Duration::hours(i64::from(effective.check_interval_hours))
        });
        let mut modal = UpdateModalState::from_state(vm, &state, effective.allow_major);
        self.pending_update_attach = Some(PendingUpdateAttach {
            vm: vm.to_string(),
            project,
            kind,
        });
        if fresh {
            modal.checking = false;
            modal.loaded = true;
            self.modal = Some(Modal::Updates(modal));
            Some(Vec::new())
        } else {
            modal.checking = true;
            modal.loaded = false;
            self.modal = Some(Modal::Updates(modal));
            Some(vec![Effect::CheckUpdates { vm: vm.to_string() }])
        }
    }

    /// Start/attach one VM by name and prepare the embedded terminal.
    pub(super) fn attach_vm(&mut self, name: &str) -> Vec<Effect> {
        if let Some(effects) = self.update_gate_attach(name, None, PendingAttachKind::Attach) {
            return effects;
        }
        if let Some(effects) = self.shell_dotfile_gate_attach(name, None, PendingAttachKind::Attach)
        {
            return effects;
        }
        self.attach_vm_inner(name)
    }

    fn attach_vm_inner(&mut self, name: &str) -> Vec<Effect> {
        if self.vm.state == VmUiState::Starting {
            self.toast("a VM is already starting…", ToastLevel::Warn);
            return Vec::new();
        }
        self.session = None;
        self.attached_vm = None;
        self.pending_launch = None;
        self.clear_provision();
        self.terminal.clear();
        self.scroll = 0;
        self.input.clear();
        self.terminal_mode = TerminalMode::Normal;
        self.session_closed_reported = false;
        self.vm.state = VmUiState::Starting;
        self.vm.started_at = None;
        self.vm.starting_label = Some(format!("attaching to VM {name}"));
        self.vm.starting_since = Some(Instant::now());
        self.vm.note = Some(format!("attaching to VM {name}"));
        vec![Effect::AttachVm {
            vm: name.to_string(),
        }]
    }

    /// Resume the attach held back by the update gate.
    ///
    /// The shell dotfile gate runs next for the same attach so both
    /// confirmations compose in order. Only when no gate triggers does the
    /// attach resume through the inner paths, never the gated wrappers, so a
    /// resumed attach cannot open either modal a second time.
    pub fn finish_pending_update_attach(&mut self) -> Vec<Effect> {
        let Some(pending) = self.pending_update_attach.take() else {
            return Vec::new();
        };
        if let Some(effects) =
            self.shell_dotfile_gate_attach(&pending.vm, pending.project.clone(), pending.kind)
        {
            return effects;
        }
        self.resume_pending_attach(pending)
    }

    /// Resume one held attach through the inner paths only.
    pub(super) fn resume_pending_attach(&mut self, pending: PendingUpdateAttach) -> Vec<Effect> {
        match pending.kind {
            PendingAttachKind::Attach => self.attach_vm_inner(&pending.vm),
            PendingAttachKind::Start => match pending.project {
                Some(project) => self.start_project_vm_inner(project, pending.vm),
                None => Vec::new(),
            },
            PendingAttachKind::Ssh => self.request_ssh_attach_inner(pending.vm, pending.project),
        }
    }

    pub(super) fn stop_selected_vm(&mut self) -> Vec<Effect> {
        let Some(vm) = self
            .active_vm_name()
            .or_else(|| self.selected_vm().map(|vm| vm.name.clone()))
        else {
            self.toast("no VM selected", ToastLevel::Warn);
            return Vec::new();
        };
        vec![Effect::StopVm { vm }]
    }

    pub(super) fn apply_selected_vm(&mut self) -> Vec<Effect> {
        let Some(vm) = self
            .active_vm_name()
            .or_else(|| self.selected_vm().map(|vm| vm.name.clone()))
        else {
            self.toast("no VM selected", ToastLevel::Warn);
            return Vec::new();
        };
        vec![Effect::ApplyVm { vm }]
    }

    /// Ask before removing a project from the dashboard.
    ///
    /// The modal shows git state (so uncommitted work is visible) and the VM
    /// that will lose the project (unassigned, never deleted). `y` unregisters
    /// the project and keeps its files; `f` also deletes the project directory.
    pub(super) fn confirm_delete_project(&mut self) -> Vec<Effect> {
        let Some(project) = self.selected_project().cloned() else {
            self.toast("no project selected", ToastLevel::Warn);
            return Vec::new();
        };
        let git = project::read_git_summary(&project.path);
        let vms = self
            .project_vm_name(&project.path)
            .map(|vm| vec![vm.to_string()])
            .unwrap_or_default();
        self.modal = Some(Modal::DeleteProject(DeleteProjectModal {
            project,
            git,
            vms,
            scroll: 0,
        }));
        Vec::new()
    }

    pub(super) fn delete_project_effect(
        &mut self,
        modal: DeleteProjectModal,
        delete_files: bool,
    ) -> Vec<Effect> {
        let path = modal.project.path.clone();
        self.toast(
            format!("deleting project {}…", modal.project.name),
            ToastLevel::Info,
        );
        vec![Effect::DeleteProject {
            project: path,
            delete_files,
        }]
    }

    /// Boot the selected project's VM.
    ///
    /// This only *requests* the VM start; the terminal loop owns the runtime and
    /// performs the boot. A missing VM assignment is a hard prompt, never a
    /// local shell.
    pub(super) fn start_project_vm(&mut self) -> Vec<Effect> {
        if self.vm.state == VmUiState::Starting {
            self.toast("a VM is already starting…", ToastLevel::Warn);
            return Vec::new();
        }
        if self.screen == Screen::Vm {
            return self.attach_active_vm();
        }
        let Some(project) = self
            .active_project()
            .cloned()
            .or_else(|| self.selected_project().cloned())
        else {
            self.toast("no project selected", ToastLevel::Warn);
            return Vec::new();
        };
        let Some(vm) = self.project_vm_name(&project.path).map(str::to_string) else {
            return self.open_assign_form(project.path, None);
        };

        let attached_to_vm = self
            .session
            .as_ref()
            .is_some_and(|session| session.vm_name() == vm);
        if attached_to_vm && self.session_active() {
            self.enter_project(project.path);
            self.project_view = ProjectView::Split;
            self.terminal_focus = true;
            return Vec::new();
        }

        if let Some(effects) =
            self.update_gate_attach(&vm, Some(project.path.clone()), PendingAttachKind::Start)
        {
            return effects;
        }
        if let Some(effects) = self.shell_dotfile_gate_attach(
            &vm,
            Some(project.path.clone()),
            PendingAttachKind::Start,
        ) {
            return effects;
        }

        self.start_project_vm_inner(project.path, vm)
    }

    fn start_project_vm_inner(&mut self, project: PathBuf, vm: String) -> Vec<Effect> {
        if let Err(err) = self.store.touch(&project) {
            self.toast(
                format!("could not save recent projects: {err}"),
                ToastLevel::Warn,
            );
        }

        self.session = None;
        self.attached_vm = None;
        self.pending_launch = None;
        self.clear_provision();
        self.terminal.clear();
        self.scroll = 0;
        self.input.clear();
        self.terminal_mode = TerminalMode::Normal;
        self.session_closed_reported = false;
        self.vm.state = VmUiState::Starting;
        self.vm.started_at = None;
        self.vm.starting_label = Some(format!("starting VM {vm}"));
        self.vm.starting_since = Some(Instant::now());
        self.vm.note = Some(format!(
            "booting Cloud Hypervisor VM {vm} for {}",
            project.display()
        ));
        self.enter_project(project.clone());
        self.project_view = ProjectView::Split;
        self.terminal_focus = true;
        vec![Effect::StartVm {
            vm,
            project: Some(project),
        }]
    }

    /// Drop the embedded console before another client attaches.
    ///
    /// The relay accepts one frontend at a time: a second `hegn attach` kicks
    /// the TUI's socket, which used to leave the terminal in a half-dead state.
    pub fn detach_console(&mut self) {
        self.session = None;
        self.terminal_mode = TerminalMode::Normal;
    }

    /// Install a console for a successfully started/attached VM.
    pub fn attach_console(&mut self, console: Box<dyn TerminalConsole>) {
        let vm_name = console.vm_name().to_string();
        self.vm.state = VmUiState::Running;
        self.vm.starting_label = None;
        self.vm.starting_since = None;
        self.vm.backend = "cloud-hypervisor";
        self.vm.note = Some(format!(
            "{} in {}",
            console.label(),
            console.project().display()
        ));
        self.vm.started_at = Some(Instant::now());
        self.vm.socket = Some(
            self.config
                .vms_dir
                .join(&vm_name)
                .join("run/cloud-hypervisor.sock"),
        );
        self.attached_vm = Some(vm_name.clone());
        if let Some(index) = self.vms.iter().position(|vm| vm.name == vm_name) {
            self.vm_selected = index;
        }
        let project = console.project().to_path_buf();
        self.session = Some(console);
        self.enter_project(project);
        self.project_view = ProjectView::Split;
        self.terminal_focus = true;
        self.terminal_mode = TerminalMode::Normal;
        self.input.clear();
        self.scroll = 0;
        self.terminal.clear();
        self.session_closed_reported = false;
        self.toast(
            "attached — normal mode, press i or a to type",
            ToastLevel::Info,
        );
        self.refresh_vms();
    }

    /// Report a hard VM start/attach failure. No host fallback is attempted.
    ///
    /// The doctor modal opens automatically so the missing prerequisite and the
    /// image download hint are visible without leaving the TUI.
    pub fn fail_start(&mut self, error: impl Into<String>) {
        let error = error.into();
        self.session = None;
        self.attached_vm = None;
        self.pending_launch = None;
        self.clear_provision();
        self.vm.state = VmUiState::Failed;
        self.vm.started_at = None;
        self.vm.starting_label = None;
        self.vm.starting_since = None;
        self.vm.note = Some(error.clone());
        self.toast(format!("VM start failed: {error}"), ToastLevel::Error);
        self.modal = Some(Modal::Doctor(DoctorModal::with_error(
            hegn_diagnostics::doctor::run(&self.config),
            error,
        )));
    }

    pub fn session_active(&mut self) -> bool {
        self.session
            .as_mut()
            .map(|session| !session.is_exited())
            .unwrap_or(false)
    }
}

impl App {
    /// Delete the selected VM after its two-stage confirmation.
    pub(super) fn delete_vm_effect(
        &mut self,
        modal: DeleteVmModal,
        delete_files: bool,
    ) -> Vec<Effect> {
        let name = modal.vm.name.clone();
        vec![Effect::DeleteVm {
            vm: name,
            delete_files,
        }]
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::test_support::*;
    use chrono::Utc;
    use hegn_agent::update::UpdateState;
    use hegn_config::updates::UpdateMode;
    use hegn_config::vm::VmConfig;
    use hegn_vm::manager::update::UpdateCheckOutcome;

    #[test]
    fn attaching_after_a_guest_shutdown_starts_a_fresh_session() {
        let (_dir, mut app) = test_app();
        let project = setup_demo_project(&mut app);
        let log = ConsoleLog::default();
        app.attach_console(log.console_named(project.clone(), "demo"));
        log.set_exited(true);

        let effects = app.attach_active_vm();
        assert!(
            matches!(effects.as_slice(), [Effect::AttachSsh { vm, .. }] if vm == "demo"),
            "a dead console must not block a fresh attach: {effects:?}"
        );
        assert!(app.session.is_none());
        assert!(app.attached_vm.is_none());
    }

    #[test]
    fn f2_requests_the_real_attach_client() {
        let (_dir, mut app) = test_app();
        let project = app.config.projects_root.join("demo");
        std::fs::create_dir_all(&project).unwrap();
        app.vms = vec![fake_vm(&app, "demo", project.clone())];
        assign_fake_project(&mut app, &project, "demo");
        app.projects = vec![Project {
            name: "demo".into(),
            path: project.clone(),
            git: GitSummary::default(),
            last_opened: None,
        }];
        app.visible = vec![0];
        app.selected = 0;
        app.open_project = Some(project);
        app.screen = Screen::Project;
        let effects = app.handle_action(ActionId::ToggleRaw);
        assert!(matches!(
            effects.as_slice(),
            [Effect::AttachSsh { vm, .. }] if vm == "demo"
        ));
    }

    #[test]
    fn repeated_ssh_attach_requests_are_suppressed_until_the_worker_reports() {
        let (_dir, mut app) = test_app();

        let first = app.request_ssh_attach("demo".into());
        let request = match first.as_slice() {
            [Effect::AttachSsh { vm, request, .. }] if vm == "demo" => *request,
            other => panic!("expected AttachSsh, got {other:?}"),
        };

        let second = app.request_ssh_attach("demo".into());
        assert!(
            second.is_empty(),
            "a double Enter must not spawn a second worker"
        );
        assert!(
            app.toast
                .as_ref()
                .is_some_and(|toast| toast.text.contains("already in progress"))
        );

        assert!(app.handle_ssh_ready(request, "demo".into(), None));
        assert!(
            app.vm.note.is_none(),
            "a Ready result clears the preparing note"
        );
        assert!(
            !app.request_ssh_attach("demo".into()).is_empty(),
            "a Ready result releases the guard"
        );
    }

    #[test]
    fn detaching_drops_the_embedded_console_before_an_external_attach() {
        let (_dir, mut app) = test_app();
        app.attach_console(Box::new(FakeConsole::new("/projects/demo")));
        app.terminal_mode = TerminalMode::Insert;
        app.detach_console();
        assert!(app.session.is_none());
        assert_eq!(app.terminal_mode, TerminalMode::Normal);
        assert_eq!(app.vm.state, VmUiState::Running);
    }

    #[test]
    fn missing_vm_never_falls_back_to_host_work() {
        let (_dir, mut app) = test_app();
        app.fail_start("missing VM assets");
        assert!(app.session.is_none());
        assert_eq!(app.vm.state, VmUiState::Failed);
        assert!(!app.session_active());
        assert!(app.toast.as_ref().unwrap().text.contains("VM start failed"));
    }

    #[test]
    fn starting_a_project_vm_resets_the_terminal_mode() {
        let (_dir, mut app) = test_app();
        let project = app.config.projects_root.join("demo");
        std::fs::create_dir_all(&project).unwrap();
        app.vms = vec![fake_vm(&app, "rust", project.clone())];
        assign_fake_project(&mut app, &project, "rust");
        app.projects = vec![Project {
            name: "demo".into(),
            path: project.clone(),
            git: GitSummary::default(),
            last_opened: None,
        }];
        app.visible = vec![0];
        app.selected = 0;
        app.screen = Screen::Project;
        app.focus = Focus::Vm;
        app.terminal_mode = TerminalMode::Raw;
        let effects = app.start_project_vm();
        assert_eq!(
            app.terminal_mode,
            TerminalMode::Normal,
            "the terminal mode must reset for each VM"
        );
        assert_eq!(app.vm.state, VmUiState::Starting);
        assert!(app.session.is_none());
        match effects.as_slice() {
            [Effect::StartVm { vm, project: p }] => {
                assert_eq!(p.as_deref(), Some(project.as_path()));
                assert_eq!(vm, "rust");
            }
            other => panic!("expected StartVm, got {other:?}"),
        }
    }

    #[test]
    fn a_second_start_is_rejected_while_the_first_is_booting() {
        let (_dir, mut app) = test_app();
        app.screen = Screen::Project;
        app.focus = Focus::Vm;
        app.vm.state = VmUiState::Starting;
        let effects = app.start_project_vm();
        assert!(effects.is_empty());
        assert!(
            app.toast
                .as_ref()
                .is_some_and(|toast| toast.text.contains("already starting"))
        );
    }

    #[test]
    fn attaching_a_console_enters_the_terminal_view() {
        let (_dir, mut app) = test_app();
        app.attach_console(Box::new(FakeConsole::new("/projects/demo")));
        assert_eq!(app.screen, Screen::Project);
        assert_eq!(app.vm.state, VmUiState::Running);
        assert!(app.session_active());
        assert_eq!(app.attached_vm.as_deref(), Some("fake"));
    }

    #[test]
    fn attaching_a_console_clears_stale_input_and_scrollback() {
        let (_dir, mut app) = test_app();
        app.input = "stale command".into();
        app.scroll = 7;
        app.terminal.push_bytes(b"old output\r\n");
        app.attach_console(Box::new(FakeConsole::new("/projects/demo")));
        assert!(app.input.is_empty());
        assert_eq!(app.scroll, 0);
        assert!(app.terminal.is_empty());
    }

    #[test]
    fn attaching_selects_the_matching_vm_and_starts_in_normal_mode() {
        let (_dir, mut app) = test_app();
        let demo = app.config.projects_root.join("demo");
        std::fs::create_dir_all(&demo).unwrap();
        // Persist the VM and its registry membership so the registry refresh
        // in `enter_project` keeps the selection instead of emptying the list.
        hegn_vm::registry::VmRegistry::new(app.config.clone())
            .ensure_for_project(&demo, None)
            .unwrap();
        let vm = fake_vm(&app, "demo", demo.clone());
        install_vms(&mut app, vec![vm]);
        app.terminal_mode = TerminalMode::Insert;

        let log = ConsoleLog::default();
        app.attach_console(log.console_named(demo, "demo"));

        assert_ne!(
            app.vm.state,
            VmUiState::Starting,
            "a successful attach is no longer booting"
        );
        assert_eq!(app.vm.backend, "cloud-hypervisor");
        assert!(app.vm.started_at.is_some());
        assert_eq!(app.selected_vm().unwrap().name, "demo");
        assert_eq!(app.terminal_mode, TerminalMode::Normal);
        assert!(app.terminal_focus);
    }

    #[test]
    fn attaching_is_rejected_while_another_vm_is_booting() {
        let (_dir, mut app) = test_app();
        let inside = app.config.vms_dir.join("demo").join("workspace");
        let vm = fake_vm(&app, "demo", inside);
        install_vms(&mut app, vec![vm]);
        app.vm.state = VmUiState::Starting;

        let effects = app.attach_vm("demo");

        assert!(effects.is_empty());
        assert!(app.session.is_none());
        assert!(
            app.toast
                .as_ref()
                .is_some_and(|toast| toast.text.contains("already starting"))
        );
    }

    #[test]
    fn fail_start_never_falls_back_to_a_host_shell() {
        let (_dir, mut app) = test_app();
        app.fail_start("boom");
        assert!(app.session.is_none());
        assert_eq!(app.vm.state, VmUiState::Failed);
        assert!(!app.session_active());
    }

    fn save_update_vm(app: &App, name: &str, mode: Option<hegn_config::updates::UpdateMode>) {
        let updates = mode.map(|mode| hegn_config::updates::VmUpdates {
            mode: Some(mode),
            ..hegn_config::updates::VmUpdates::default()
        });
        VmStore::new(&app.config)
            .save(&VmConfig {
                name: name.into(),
                updates,
                ..VmConfig::default()
            })
            .unwrap();
    }

    fn save_update_state_file(app: &App, name: &str, state: &UpdateState) {
        let vm_cfg = VmStore::new(&app.config).load(name).unwrap();
        update_state::save(&app.config, &vm_cfg, state).unwrap();
    }

    fn gated_update_state(
        fingerprint: &str,
        prompted: Option<&str>,
        checked_at: Option<chrono::DateTime<Utc>>,
    ) -> UpdateState {
        UpdateState {
            fingerprint: Some(fingerprint.into()),
            prompted_fingerprint: prompted.map(str::to_string),
            checked_at,
            ..UpdateState::default()
        }
    }

    #[test]
    fn stale_fingerprint_gates_embedded_attach_and_requests_check() {
        let (_dir, mut app) = test_app();
        save_update_vm(&app, "demo", None);
        save_update_state_file(&app, "demo", &gated_update_state("sha256:fp", None, None));

        let effects = app.attach_vm("demo");
        assert!(
            matches!(effects.as_slice(), [Effect::CheckUpdates { vm }] if vm == "demo"),
            "{effects:?}"
        );
        assert_eq!(app.vm.state, VmUiState::Stopped);
        let Some(Modal::Updates(modal)) = &app.modal else {
            panic!("expected update modal, got {:?}", app.modal);
        };
        assert!(modal.checking);
        assert!(!modal.loaded);
        let pending = app
            .pending_update_attach
            .as_ref()
            .expect("expected pending attach");
        assert_eq!(pending.vm, "demo");
        assert_eq!(pending.kind, PendingAttachKind::Attach);
    }

    #[test]
    fn fresh_fingerprint_gates_attach_without_check_and_close_attaches() {
        let (_dir, mut app) = test_app();
        save_update_vm(&app, "demo", None);
        save_update_state_file(
            &app,
            "demo",
            &gated_update_state("sha256:fp", None, Some(Utc::now())),
        );

        let effects = app.attach_vm("demo");
        assert!(effects.is_empty());
        let Some(Modal::Updates(modal)) = &app.modal else {
            panic!("expected update modal, got {:?}", app.modal);
        };
        assert!(!modal.checking);
        assert!(modal.loaded);
        assert_eq!(
            app.pending_update_attach.as_ref().map(|p| p.kind),
            Some(PendingAttachKind::Attach)
        );

        let effects = app.handle_action(ActionId::UpdateModalClose);
        assert!(
            matches!(effects.as_slice(), [Effect::AttachVm { vm }] if vm == "demo"),
            "{effects:?}"
        );
        assert!(app.modal.is_none());
        assert!(app.pending_update_attach.is_none());
        let vm_cfg = VmStore::new(&app.config).load("demo").unwrap();
        let loaded = update_state::load(&app.config, &vm_cfg).unwrap();
        assert_eq!(loaded.prompted_fingerprint.as_deref(), Some("sha256:fp"));
    }

    #[test]
    fn gate_skips_prompted_fingerprint_and_disabled_policies() {
        let (_dir, mut app) = test_app();
        save_update_vm(&app, "demo", None);
        save_update_state_file(
            &app,
            "demo",
            &gated_update_state("sha256:fp", Some("sha256:fp"), None),
        );
        let effects = app.attach_vm("demo");
        assert!(matches!(effects.as_slice(), [Effect::AttachVm { .. }]));
        assert!(app.modal.is_none());
        assert!(app.pending_update_attach.is_none());

        let (_dir, mut app) = test_app();
        app.config.updates.mode = UpdateMode::Off;
        save_update_vm(&app, "demo", None);
        save_update_state_file(&app, "demo", &gated_update_state("sha256:fp", None, None));
        let effects = app.attach_vm("demo");
        assert!(matches!(effects.as_slice(), [Effect::AttachVm { .. }]));
        assert!(app.modal.is_none());

        let (_dir, mut app) = test_app();
        save_update_vm(&app, "demo", Some(UpdateMode::Off));
        save_update_state_file(&app, "demo", &gated_update_state("sha256:fp", None, None));
        let effects = app.attach_vm("demo");
        assert!(matches!(effects.as_slice(), [Effect::AttachVm { .. }]));
        assert!(app.modal.is_none());

        let (_dir, mut app) = test_app();
        app.config.updates.prompt_on_attach = false;
        save_update_vm(&app, "demo", None);
        save_update_state_file(&app, "demo", &gated_update_state("sha256:fp", None, None));
        let effects = app.attach_vm("demo");
        assert!(matches!(effects.as_slice(), [Effect::AttachVm { .. }]));
        assert!(app.modal.is_none());
    }

    #[test]
    fn gated_check_with_new_fingerprint_waits_for_modal_close() {
        let (_dir, mut app) = test_app();
        save_update_vm(&app, "demo", None);
        save_update_state_file(&app, "demo", &gated_update_state("sha256:old", None, None));

        let effects = app.attach_vm("demo");
        assert!(matches!(effects.as_slice(), [Effect::CheckUpdates { .. }]));
        let checked = UpdateState {
            fingerprint: Some("sha256:new".into()),
            checked_at: Some(Utc::now()),
            ..UpdateState::default()
        };
        let effects = app.handle_update_check_finished(
            "demo",
            Ok(UpdateCheckOutcome {
                state: checked.clone(),
                helper_ready: true,
                message: None,
            }),
        );
        assert!(effects.is_empty(), "modal stays open for the user");
        assert!(app.pending_update_attach.is_some());
        assert!(matches!(
            &app.modal,
            Some(Modal::Updates(modal)) if !modal.checking && modal.loaded
        ));

        let effects = app.handle_action(ActionId::UpdateModalClose);
        assert!(matches!(effects.as_slice(), [Effect::AttachVm { .. }]));
        let vm_cfg = VmStore::new(&app.config).load("demo").unwrap();
        let loaded = update_state::load(&app.config, &vm_cfg).unwrap();
        assert_eq!(loaded.prompted_fingerprint.as_deref(), Some("sha256:new"));
    }

    #[test]
    fn gated_check_without_updates_resumes_attach() {
        let (_dir, mut app) = test_app();
        save_update_vm(&app, "demo", None);
        save_update_state_file(&app, "demo", &gated_update_state("sha256:old", None, None));

        let effects = app.attach_vm("demo");
        assert!(matches!(effects.as_slice(), [Effect::CheckUpdates { .. }]));
        let checked = UpdateState {
            fingerprint: None,
            checked_at: Some(Utc::now()),
            ..UpdateState::default()
        };
        let effects = app.handle_update_check_finished(
            "demo",
            Ok(UpdateCheckOutcome {
                state: checked,
                helper_ready: true,
                message: None,
            }),
        );
        assert!(
            matches!(effects.as_slice(), [Effect::AttachVm { vm }] if vm == "demo"),
            "{effects:?}"
        );
        assert!(app.modal.is_none());
        assert!(app.pending_update_attach.is_none());
    }

    fn setup_demo_project(app: &mut App) -> PathBuf {
        let project = app.config.projects_root.join("demo");
        std::fs::create_dir_all(&project).unwrap();
        let vm = fake_vm(app, "demo", project.clone());
        app.vms = vec![vm];
        assign_fake_project(app, &project, "demo");
        app.projects = vec![Project {
            name: "demo".into(),
            path: project.clone(),
            git: GitSummary::default(),
            last_opened: None,
        }];
        app.visible = vec![0];
        app.selected = 0;
        app.screen = Screen::Project;
        app.open_project = Some(project.clone());
        project
    }

    #[test]
    fn ssh_attach_gate_resumes_ssh_effect_on_close() {
        let (_dir, mut app) = test_app();
        let project = setup_demo_project(&mut app);
        save_update_vm(&app, "demo", None);
        save_update_state_file(&app, "demo", &gated_update_state("sha256:fp", None, None));

        let effects = app.request_ssh_attach("demo".into());
        assert!(
            matches!(effects.as_slice(), [Effect::CheckUpdates { vm }] if vm == "demo"),
            "{effects:?}"
        );
        assert!(app.ssh_attach_in_flight.is_none());
        let pending = app.pending_update_attach.as_ref().unwrap();
        assert_eq!(pending.kind, PendingAttachKind::Ssh);
        assert_eq!(pending.project, Some(project.clone()));

        let effects = app.handle_action(ActionId::UpdateModalClose);
        assert!(
            matches!(
                effects.as_slice(),
                [Effect::AttachSsh { vm, project: p, .. }]
                    if vm == "demo" && *p == Some(project.clone())
            ),
            "{effects:?}"
        );
        assert!(app.ssh_attach_in_flight.is_some());
        assert!(app.pending_update_attach.is_none());
    }

    #[test]
    fn start_project_vm_gate_resumes_start_effect_on_close() {
        let (_dir, mut app) = test_app();
        let project = setup_demo_project(&mut app);
        save_update_vm(&app, "demo", None);
        save_update_state_file(&app, "demo", &gated_update_state("sha256:fp", None, None));

        let effects = app.start_project_vm();
        assert!(
            matches!(effects.as_slice(), [Effect::CheckUpdates { vm }] if vm == "demo"),
            "{effects:?}"
        );
        let pending = app.pending_update_attach.as_ref().unwrap();
        assert_eq!(pending.kind, PendingAttachKind::Start);
        assert_eq!(pending.project, Some(project.clone()));
        assert_eq!(app.vm.state, VmUiState::Stopped);

        let effects = app.handle_action(ActionId::UpdateModalClose);
        assert!(
            matches!(
                effects.as_slice(),
                [Effect::StartVm { vm, project: p }]
                    if vm == "demo" && *p == Some(project.clone())
            ),
            "{effects:?}"
        );
        assert_eq!(app.vm.state, VmUiState::Starting);
        assert_eq!(app.screen, Screen::Project);
    }
}
