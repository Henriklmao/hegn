//! Keyboard handling for the dashboard, the project and VM screens, the
//! embedded terminal and every modal.

use std::path::PathBuf;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use crate::form::FormOutcome;

use super::*;

impl App {
    /// Handle a key press and return side effects for the terminal loop.
    pub fn handle_key(&mut self, key: KeyEvent) -> Vec<Effect> {
        self.hovered = None;
        self.config_hover = None;
        if self.modal.is_some() {
            let effects = self.handle_modal_key(key);
            self.flush_pending_completions_prompt(&effects);
            return effects;
        }
        self.scroll_hover = false;
        self.scroll_dragging = false;
        match self.screen {
            Screen::Dashboard => self.handle_dashboard_key(key),
            Screen::Project => self.handle_project_key(key),
            Screen::Vm => self.handle_vm_key(key),
        }
    }

    pub(super) fn handle_dashboard_key(&mut self, key: KeyEvent) -> Vec<Effect> {
        if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c') {
            return self.request_quit();
        }

        if self.searching {
            match key.code {
                KeyCode::Char('u') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                    self.query.clear();
                    self.refresh_filter();
                }
                KeyCode::Char(c) => {
                    self.query.push(c);
                    self.refresh_filter();
                }
                KeyCode::Backspace => {
                    self.query.pop();
                    self.refresh_filter();
                }
                KeyCode::Enter => {
                    self.searching = false;
                    return self.open_selected();
                }
                KeyCode::Esc => {
                    self.searching = false;
                }
                KeyCode::Up => self.select_next(-1),
                KeyCode::Down => self.select_next(1),
                KeyCode::Tab => self.focus_next(),
                _ => {}
            }
            return Vec::new();
        }

        match key.code {
            KeyCode::Char('q') => self.request_quit(),
            KeyCode::Esc => {
                if !self.query.is_empty() {
                    self.query.clear();
                    self.refresh_filter();
                }
                Vec::new()
            }
            KeyCode::Char('/') => {
                self.focus = Focus::Projects;
                self.searching = true;
                Vec::new()
            }
            KeyCode::Char('?') => {
                self.modal = Some(Modal::Help(HelpState::default()));
                Vec::new()
            }
            KeyCode::Char('P') => self.open_project_config(),
            KeyCode::Char(',') => self.open_global_config(),
            KeyCode::Char('!') => self.handle_action(ActionId::Doctor),
            KeyCode::Char(' ') => {
                self.open_palette();
                Vec::new()
            }
            KeyCode::Char('j') | KeyCode::Down => {
                self.select_next(1);
                Vec::new()
            }
            KeyCode::Char('k') | KeyCode::Up => {
                self.select_next(-1);
                Vec::new()
            }
            KeyCode::PageDown => {
                self.select_next(5);
                Vec::new()
            }
            KeyCode::PageUp => {
                self.select_next(-5);
                Vec::new()
            }
            KeyCode::Tab => {
                self.focus_next();
                Vec::new()
            }
            KeyCode::BackTab => {
                self.focus_prev();
                Vec::new()
            }
            KeyCode::Enter | KeyCode::Char('o') if self.focus == Focus::Vms => {
                let Some(vm) = self.selected_dashboard_vm().map(|vm| vm.name.clone()) else {
                    self.toast("no VM selected", ToastLevel::Warn);
                    return Vec::new();
                };
                self.open_vm_screen(vm)
            }
            KeyCode::Enter | KeyCode::Char('o') => self.open_selected(),
            KeyCode::Char('c') | KeyCode::Right => {
                self.open_add_project(AddTab::New);
                Vec::new()
            }
            KeyCode::Char('h') | KeyCode::Left => {
                self.open_add_project(AddTab::Link);
                Vec::new()
            }
            KeyCode::Char('e') => self.effect_for_selected(Effect::OpenEditor),
            KeyCode::Char('g') => self.effect_for_selected(Effect::OpenLazygit),
            KeyCode::Char('r') => {
                self.refresh_snapshots();
                self.refresh_project_entries();
                vec![Effect::RefreshProjects, Effect::RefreshVms]
            }
            KeyCode::Char('d') if self.focus == Focus::Snapshots => self.confirm_delete_snapshot(),
            KeyCode::Char('d') => self.confirm_delete_project(),
            KeyCode::Char('v') => self.open_selected_projects_vm(),
            KeyCode::Char('n') if self.focus == Focus::Snapshots => {
                self.handle_action(ActionId::NewSnapshot)
            }
            KeyCode::Char('n') | KeyCode::Char('V') => {
                self.open_create_vm_form();
                Vec::new()
            }
            KeyCode::Char('a') => self.assign_selected_project(),
            KeyCode::Char('f') => self.fork_selected_project(),
            KeyCode::Char('F') => self.handle_action(ActionId::OpenFileManager),
            KeyCode::Char('D') if self.focus == Focus::Vms => self.confirm_delete_vm(),
            KeyCode::Char('D') => self.confirm_detach_project(),
            KeyCode::Char(number @ '1'..='4') => {
                self.focus_pane(number as u8 - b'0');
                Vec::new()
            }
            KeyCode::Char('S') => self.stop_selected_vm(),
            KeyCode::Char('A') => self.apply_selected_vm(),
            KeyCode::Char('t') => {
                if self.session.is_some() {
                    self.show_session_project();
                    Vec::new()
                } else {
                    self.toast("no active session", ToastLevel::Warn);
                    Vec::new()
                }
            }
            _ => Vec::new(),
        }
    }

    pub(super) fn open_selected_projects_vm(&mut self) -> Vec<Effect> {
        let Some(project) = self.active_project().map(|project| project.path.clone()) else {
            self.toast("no project selected", ToastLevel::Warn);
            return Vec::new();
        };
        match self.project_vm_name(&project).map(str::to_string) {
            Some(vm) => self.open_vm_screen(vm),
            None => {
                self.toast(
                    "the project is unassigned — press a to pick a VM",
                    ToastLevel::Warn,
                );
                Vec::new()
            }
        }
    }

    fn assign_selected_project(&mut self) -> Vec<Effect> {
        let Some(project) = self.selected_project().map(|project| project.path.clone()) else {
            self.toast("no project selected", ToastLevel::Warn);
            return Vec::new();
        };
        self.open_assign_form(project, None)
    }

    fn fork_selected_project(&mut self) -> Vec<Effect> {
        let Some(project) = self.selected_project().map(|project| project.path.clone()) else {
            self.toast("no project selected", ToastLevel::Warn);
            return Vec::new();
        };
        let parent = self.project_entry(&project).map(|entry| entry.name.clone());
        self.confirm_fork_workspace(parent)
    }

    pub(super) fn open_create_vm_form(&mut self) {
        let form = self.create_vm_form();
        self.modal = Some(Modal::CreateVm(form));
    }

    pub(super) fn create_vm_form(&mut self) -> CreateVmForm {
        let mut form = CreateVmForm::new(
            self.config.harness,
            self.config.shell,
            self.config.vcpus,
            self.config.memory_mib,
        );
        if let Ok((entries, ignored)) =
            hegn_agent::profile::ProfileStore::new(&self.config).list_configs_with_warnings()
        {
            form.load_configs(&entries);
            for warning in ignored {
                self.toast(warning, ToastLevel::Warn);
            }
        }
        form
    }

    pub(super) fn effect_for_selected(
        &self,
        effect: impl FnOnce(PathBuf) -> Effect,
    ) -> Vec<Effect> {
        match self.selected_project() {
            Some(project) => vec![effect(project.path.clone())],
            None => Vec::new(),
        }
    }

    pub(super) fn handle_project_key(&mut self, key: KeyEvent) -> Vec<Effect> {
        if hegn_session::attach_bar::detach_requested(key) {
            self.leave_project();
            return Vec::new();
        }
        // Left leaves the project unless the guest is actively receiving text.
        if key.code == KeyCode::Left && self.terminal_mode == TerminalMode::Normal {
            self.leave_project();
            return Vec::new();
        }
        if !self.terminal_focus
            && self.terminal_mode == TerminalMode::Normal
            && let KeyCode::Char(number @ '1'..='4') = key.code
        {
            self.focus_pane(number as u8 - b'0');
            return Vec::new();
        }
        if !self.terminal_focus
            && self.terminal_mode != TerminalMode::Insert
            && matches!(key.code, KeyCode::Tab | KeyCode::BackTab)
        {
            if key.code == KeyCode::BackTab {
                self.focus_prev();
            } else {
                self.focus_next();
            }
            return Vec::new();
        }
        if key.code == KeyCode::Char(' ') && !self.terminal_focus {
            self.open_palette();
            return Vec::new();
        }
        if self.terminal_focus {
            return self.handle_project_terminal_key(key);
        }

        if key.code == KeyCode::Esc {
            if self.project_view == ProjectView::Focus {
                self.project_view = ProjectView::Split;
                self.terminal_focus = false;
            } else {
                self.leave_project();
            }
            return Vec::new();
        }

        match key.code {
            KeyCode::Tab | KeyCode::BackTab => {
                if key.code == KeyCode::BackTab {
                    self.focus_prev();
                } else {
                    self.focus_next();
                }
                Vec::new()
            }
            KeyCode::Char('j') | KeyCode::Down => {
                self.select_next(1);
                Vec::new()
            }
            KeyCode::Char('k') | KeyCode::Up => {
                self.select_next(-1);
                Vec::new()
            }
            KeyCode::PageDown => {
                self.select_next(5);
                Vec::new()
            }
            KeyCode::PageUp => {
                self.select_next(-5);
                Vec::new()
            }
            KeyCode::Enter if self.focus == Focus::Snapshots => self.confirm_restore_snapshot(),
            KeyCode::Enter if matches!(self.focus, Focus::Vm | Focus::Projects) => {
                self.attach_project_vm()
            }
            KeyCode::Char('i') | KeyCode::Char('t') => self.focus_project_terminal(),
            KeyCode::Char('a') => self.open_terminal(),
            KeyCode::Char('L') => self.request_launch(None),
            KeyCode::Char('n') if self.focus == Focus::Snapshots => {
                self.handle_action(ActionId::NewSnapshot)
            }
            KeyCode::Char('M') | KeyCode::Char('f') => self.open_fork_workspace(),
            KeyCode::Char('F') => self.handle_action(ActionId::OpenFileManager),
            KeyCode::Char('S') => self.stop_selected_vm(),
            KeyCode::Char('A') => self.apply_selected_vm(),
            KeyCode::Char('d') if self.focus == Focus::Snapshots => self.confirm_delete_snapshot(),
            KeyCode::Char('d') if self.focus == Focus::Vm => self.confirm_detach_project(),
            KeyCode::Char('D') => self.confirm_delete_vm(),
            KeyCode::Char('v') => self.open_selected_projects_vm(),
            KeyCode::Char('e') if self.focus == Focus::Vm => self.open_vm_config(),
            KeyCode::Char('e') => self.effect_for_open_project(Effect::OpenEditor),
            KeyCode::Char('g') => self.effect_for_open_project(Effect::OpenLazygit),
            KeyCode::Char('c') if self.focus == Focus::Git => self.git_checkpoint(),
            KeyCode::Char('r') => {
                self.refresh_snapshots();
                self.refresh_project_entries();
                vec![Effect::RefreshProjects, Effect::RefreshVms]
            }
            KeyCode::Char('?') => {
                self.modal = Some(Modal::Help(HelpState::default()));
                Vec::new()
            }
            KeyCode::Char('P') => self.open_project_config(),
            KeyCode::Char(',') => self.open_global_config(),
            KeyCode::Char('!') => self.handle_action(ActionId::Doctor),
            KeyCode::Char('q') => {
                self.leave_project();
                Vec::new()
            }
            _ => Vec::new(),
        }
    }

    /// Focus the terminal pane in normal mode; starting a console is left to
    /// the explicit insert path so navigation never turns into a typing trap.
    pub(super) fn focus_project_terminal(&mut self) -> Vec<Effect> {
        let effects = if self.session.is_none() {
            self.open_terminal()
        } else {
            Vec::new()
        };
        self.project_view = ProjectView::Split;
        self.terminal_focus = true;
        self.terminal_mode = TerminalMode::Normal;
        effects
    }

    pub(super) fn handle_vm_key(&mut self, key: KeyEvent) -> Vec<Effect> {
        if hegn_session::attach_bar::detach_requested(key) {
            self.leave_vm();
            return Vec::new();
        }
        if key.code == KeyCode::Char(' ') {
            self.open_palette();
            return Vec::new();
        }
        if key.code == KeyCode::Left {
            self.leave_vm();
            return Vec::new();
        }
        if let KeyCode::Char(number @ '1'..='4') = key.code {
            let section = match number {
                '1' => VmSection::Projects,
                '2' => VmSection::Snapshots,
                '3' => VmSection::Tools,
                _ => VmSection::Health,
            };
            self.focus = section.focus();
            return Vec::new();
        }
        if matches!(key.code, KeyCode::Tab | KeyCode::BackTab) {
            if key.code == KeyCode::BackTab {
                self.focus_prev();
            } else {
                self.focus_next();
            }
            return Vec::new();
        }
        if key.code == KeyCode::Esc {
            self.leave_vm();
            return Vec::new();
        }
        match key.code {
            KeyCode::Char('j') | KeyCode::Down => {
                self.select_next(1);
                Vec::new()
            }
            KeyCode::Char('k') | KeyCode::Up => {
                self.select_next(-1);
                Vec::new()
            }
            KeyCode::PageDown => {
                self.select_next(5);
                Vec::new()
            }
            KeyCode::PageUp => {
                self.select_next(-5);
                Vec::new()
            }
            KeyCode::Enter if self.focus == Focus::Projects => {
                let Some(member) = self.vm_members.get(self.vm_member_selected).cloned() else {
                    return Vec::new();
                };
                let path = member.path;
                self.open_project_via_path(path)
            }
            KeyCode::Enter if self.focus == Focus::Snapshots => self.confirm_restore_snapshot(),
            KeyCode::Enter if self.focus == Focus::Tools => self.attach_active_vm_ssh(),
            KeyCode::Char('s') => self.attach_active_vm_ssh(),
            KeyCode::Char('u') => self.handle_action(ActionId::CheckUpdates),
            KeyCode::Char('S') => self.stop_selected_vm(),
            KeyCode::Char('A') => self.apply_selected_vm(),
            KeyCode::Char('p') => self.set_selected_primary(),
            KeyCode::Char('a') => self.assign_project_to_open_vm(),
            KeyCode::Char('f') => self.fork_selected_member(),
            KeyCode::Char('F') => self.handle_action(ActionId::OpenFileManager),
            KeyCode::Char('d') if self.focus == Focus::Projects => self.detach_selected_member(),
            KeyCode::Char('d') if self.focus == Focus::Snapshots => self.confirm_delete_snapshot(),
            KeyCode::Char('D') => self.confirm_delete_vm(),
            KeyCode::Char('n') if self.focus == Focus::Snapshots => {
                self.handle_action(ActionId::NewSnapshot)
            }
            KeyCode::Char('n') => {
                self.open_create_vm_form();
                Vec::new()
            }
            KeyCode::Char('e') => self.open_vm_config(),
            KeyCode::Char('r') => {
                self.refresh_snapshots();
                vec![Effect::RefreshVms, Effect::RefreshProjects]
            }
            KeyCode::Char('?') => {
                self.modal = Some(Modal::Help(HelpState::default()));
                Vec::new()
            }
            KeyCode::Char(',') => self.open_global_config(),
            KeyCode::Char('!') => self.handle_action(ActionId::Doctor),
            KeyCode::Char('q') => {
                self.leave_vm();
                Vec::new()
            }
            _ => Vec::new(),
        }
    }

    fn open_project_via_path(&mut self, path: PathBuf) -> Vec<Effect> {
        self.open_project_path(path);
        self.attach_project_vm()
    }

    pub(super) fn set_selected_primary(&mut self) -> Vec<Effect> {
        let Some(vm) = self.vm_open.clone() else {
            return Vec::new();
        };
        let Some(member) = self.vm_members.get(self.vm_member_selected) else {
            self.toast("no project selected", ToastLevel::Warn);
            return Vec::new();
        };
        if member.kind == hegn_project::ProjectKind::Worktree {
            self.toast(
                "a worktree rides its parent's share and cannot be primary",
                ToastLevel::Warn,
            );
            return Vec::new();
        }
        vec![Effect::SetVmPrimary {
            vm,
            project: member.name.clone(),
        }]
    }

    fn assign_project_to_open_vm(&mut self) -> Vec<Effect> {
        let Some(vm) = self.vm_open.clone() else {
            return Vec::new();
        };
        let candidates = self.unassigned_project_candidates();
        if candidates.is_empty() {
            self.toast(
                "no unassigned projects; import one with h first",
                ToastLevel::Warn,
            );
            return Vec::new();
        }
        self.modal = Some(Modal::AssignProject(AssignProjectForm::for_vm(
            vm, candidates,
        )));
        Vec::new()
    }

    /// Unassigned registry members plus discovered projects that are not in
    /// the registry yet. Worktrees inherit their parent's VM.
    pub(super) fn unassigned_project_candidates(&self) -> Vec<String> {
        let mut candidates: Vec<String> = self
            .project_entries
            .iter()
            .filter(|entry| entry.vm.is_none() && entry.kind != hegn_project::ProjectKind::Worktree)
            .map(|entry| entry.name.clone())
            .collect();
        for project in &self.projects {
            let registered = self
                .project_entries
                .iter()
                .any(|entry| hegn_vm::same_project(&entry.path, &project.path));
            if !registered {
                candidates.push(project.name.clone());
            }
        }
        candidates.sort();
        candidates.dedup();
        candidates
    }

    pub(super) fn fork_selected_member(&mut self) -> Vec<Effect> {
        let parent = self
            .vm_members
            .get(self.vm_member_selected)
            .map(|member| member.name.clone());
        self.confirm_fork_workspace(parent)
    }

    pub(super) fn detach_selected_member(&mut self) -> Vec<Effect> {
        let Some(member) = self.vm_members.get(self.vm_member_selected) else {
            self.toast("no project selected", ToastLevel::Warn);
            return Vec::new();
        };
        if member.kind == hegn_project::ProjectKind::Worktree {
            self.toast(
                "a worktree inherits its parent's VM and cannot be detached",
                ToastLevel::Warn,
            );
            return Vec::new();
        }
        self.modal = Some(Modal::DetachProject(DetachProjectModal {
            project: member.name.clone(),
            vm: self.vm_open.clone().unwrap_or_default(),
            scroll: 0,
        }));
        Vec::new()
    }

    /// Drop a detached project from the member list before the background
    /// worker reports back, so a second keypress cannot re-prompt for the same
    /// project from a stale row.
    pub(super) fn forget_detached_member(&mut self, project: &str) {
        let Some(index) = self
            .vm_members
            .iter()
            .position(|member| member.name == project)
        else {
            return;
        };
        self.vm_members.remove(index);
        if index < self.vm_member_selected {
            self.vm_member_selected -= 1;
        }
        if self.vm_member_selected >= self.vm_members.len() {
            self.vm_member_selected = self.vm_members.len().saturating_sub(1);
        }
    }

    pub(super) fn handle_project_terminal_key(&mut self, key: KeyEvent) -> Vec<Effect> {
        if key.code == KeyCode::Esc {
            match self.terminal_mode {
                TerminalMode::Insert | TerminalMode::Raw => {
                    self.terminal_mode = TerminalMode::Normal;
                    self.toast("normal mode — press i or a to type", ToastLevel::Info);
                }
                _ => self.terminal_focus = false,
            }
            return Vec::new();
        }

        match self.terminal_mode {
            TerminalMode::Normal => match key.code {
                KeyCode::Char('i') | KeyCode::Char('a') => {
                    self.terminal_mode = TerminalMode::Insert;
                    self.toast("insert mode — Esc returns to normal", ToastLevel::Info);
                }
                KeyCode::Char('M') | KeyCode::Char('f') => return self.open_fork_workspace(),
                KeyCode::Char('F') => return self.handle_action(ActionId::OpenFileManager),
                KeyCode::Char('L') => return self.request_launch(None),
                KeyCode::Char('l') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                    self.terminal.clear();
                    self.scroll = 0;
                }
                KeyCode::PageUp => {
                    self.scroll = self.scroll.saturating_add(5).min(self.terminal.len());
                }
                KeyCode::PageDown => {
                    self.scroll = self.scroll.saturating_sub(5);
                }
                KeyCode::Home => {
                    self.scroll = self.terminal.len().saturating_sub(1);
                }
                KeyCode::End => {
                    self.scroll = 0;
                }
                _ => {}
            },
            TerminalMode::Insert | TerminalMode::Raw => match key.code {
                KeyCode::Enter => {
                    return self.submit_input();
                }
                KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                    self.input.clear();
                    self.write_bytes(b"\x03");
                }
                KeyCode::Char('d') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                    self.write_bytes(b"\x04");
                }
                KeyCode::Char('l') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                    self.terminal.clear();
                    self.scroll = 0;
                }
                KeyCode::Char('u') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                    self.input.clear();
                }
                KeyCode::Char(c)
                    if !key.modifiers.contains(KeyModifiers::CONTROL)
                        && !key.modifiers.contains(KeyModifiers::ALT) =>
                {
                    if self.input.len() < 8192 {
                        self.input.push(c);
                    }
                }
                KeyCode::Backspace => {
                    self.input.pop();
                }
                KeyCode::Tab => self.write_bytes(b"\t"),
                KeyCode::PageUp => {
                    self.scroll = self.scroll.saturating_add(5).min(self.terminal.len());
                }
                KeyCode::PageDown => {
                    self.scroll = self.scroll.saturating_sub(5);
                }
                KeyCode::Home => {
                    self.scroll = self.terminal.len().saturating_sub(1);
                }
                KeyCode::End => {
                    self.scroll = 0;
                }
                _ => {}
            },
        }
        Vec::new()
    }

    pub(super) fn handle_modal_key(&mut self, key: KeyEvent) -> Vec<Effect> {
        let Some(modal) = self.modal.take() else {
            return Vec::new();
        };
        match modal {
            Modal::Help(mut help) => {
                if help.searching {
                    let scroll = match key.code {
                        KeyCode::Up => Some(-1),
                        KeyCode::Down => Some(1),
                        _ => None,
                    };
                    let page = match key.code {
                        KeyCode::PageUp => Some(-1),
                        KeyCode::PageDown => Some(1),
                        _ => None,
                    };
                    match key.code {
                        KeyCode::Char('u') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                            help.query.clear();
                            help.scroll = 0;
                        }
                        KeyCode::Char(c) => {
                            help.query.push(c);
                            help.scroll = 0;
                        }
                        KeyCode::Backspace => {
                            help.query.pop();
                            help.scroll = 0;
                        }
                        KeyCode::Esc | KeyCode::Enter => help.searching = false,
                        _ => {}
                    }
                    self.modal = Some(Modal::Help(help));
                    if let Some(delta) = scroll {
                        self.scroll_modal(delta);
                    }
                    if let Some(pages) = page {
                        self.scroll_modal_page(pages);
                    }
                    return Vec::new();
                }
                match key.code {
                    KeyCode::Char('/') => {
                        help.searching = true;
                        self.modal = Some(Modal::Help(help));
                    }
                    KeyCode::Char('j') | KeyCode::Down => {
                        self.modal = Some(Modal::Help(help));
                        self.scroll_modal(1);
                    }
                    KeyCode::Char('k') | KeyCode::Up => {
                        self.modal = Some(Modal::Help(help));
                        self.scroll_modal(-1);
                    }
                    KeyCode::PageDown => {
                        self.modal = Some(Modal::Help(help));
                        self.scroll_modal_page(1);
                    }
                    KeyCode::PageUp => {
                        self.modal = Some(Modal::Help(help));
                        self.scroll_modal_page(-1);
                    }
                    KeyCode::Esc if !help.query.is_empty() => {
                        help.query.clear();
                        help.scroll = 0;
                        self.modal = Some(Modal::Help(help));
                    }
                    KeyCode::Esc | KeyCode::Char('q') | KeyCode::Char('?') | KeyCode::Enter => {
                        // closed
                    }
                    _ => self.modal = Some(Modal::Help(help)),
                }
                Vec::new()
            }
            Modal::Error { .. } => Vec::new(),
            Modal::Palette(mut palette) => {
                match key.code {
                    KeyCode::Esc => return Vec::new(),
                    KeyCode::Enter => {
                        let actions = palette.actions();
                        if let Some(entry) = actions.get(palette.cursor).copied() {
                            return self.handle_action(entry.action);
                        }
                        self.modal = Some(Modal::Palette(palette));
                    }
                    KeyCode::Up => {
                        palette.cursor = palette.cursor.saturating_sub(1);
                        if palette.cursor < palette.scroll {
                            palette.scroll = palette.cursor;
                        }
                        self.modal = Some(Modal::Palette(palette));
                    }
                    KeyCode::Down => {
                        let len = palette.actions().len();
                        if len > 0 && palette.cursor + 1 < len {
                            palette.cursor += 1;
                        }
                        if palette.cursor >= palette.scroll + 10 {
                            palette.scroll = palette.cursor.saturating_sub(9);
                        }
                        self.modal = Some(Modal::Palette(palette));
                    }
                    KeyCode::PageDown => {
                        palette.cursor =
                            (palette.cursor + 10).min(palette.actions().len().saturating_sub(1));
                        palette.scroll = palette.scroll.saturating_add(10);
                        self.modal = Some(Modal::Palette(palette));
                    }
                    KeyCode::PageUp => {
                        palette.cursor = palette.cursor.saturating_sub(10);
                        palette.scroll = palette.scroll.saturating_sub(10);
                        self.modal = Some(Modal::Palette(palette));
                    }
                    KeyCode::Backspace => {
                        palette.query.pop();
                        palette.cursor = 0;
                        palette.scroll = 0;
                        self.modal = Some(Modal::Palette(palette));
                    }
                    KeyCode::Char(c)
                        if !key.modifiers.contains(KeyModifiers::CONTROL)
                            && !key.modifiers.contains(KeyModifiers::ALT) =>
                    {
                        palette.query.push(c);
                        palette.cursor = 0;
                        palette.scroll = 0;
                        self.modal = Some(Modal::Palette(palette));
                    }
                    _ => self.modal = Some(Modal::Palette(palette)),
                }
                Vec::new()
            }
            Modal::Confirm(prompt) => self.handle_confirm_key(key, prompt),
            Modal::Quit(prompt) => self.handle_quit_prompt_key(key, prompt),
            Modal::Config(mut form) => match form.handle_key(key) {
                FormOutcome::Stay => {
                    self.modal = Some(Modal::Config(form));
                    Vec::new()
                }
                FormOutcome::Close => Vec::new(),
                FormOutcome::Save => self.save_config_form(form),
                FormOutcome::Revert => self.revert_config_form(form),
                FormOutcome::OpenFile => vec![Effect::OpenEditor(form.path)],
                FormOutcome::OpenProfile(harness) => vec![Effect::OpenProfileEditor(harness)],
            },
            Modal::DeleteVm(mut modal) => match key.code {
                KeyCode::Esc | KeyCode::Char('q') => Vec::new(),
                KeyCode::Char('y') => match modal.stage {
                    DeleteVmStage::Confirm => {
                        modal.stage = DeleteVmStage::Files;
                        self.modal = Some(Modal::DeleteVm(modal));
                        Vec::new()
                    }
                    DeleteVmStage::Files => self.delete_vm_effect(modal, true),
                },
                KeyCode::Char('n') if modal.stage == DeleteVmStage::Files => {
                    self.delete_vm_effect(modal, false)
                }
                KeyCode::Char('n') => Vec::new(),
                KeyCode::Char('j') | KeyCode::Down => {
                    self.modal = Some(Modal::DeleteVm(modal));
                    self.scroll_modal(1);
                    Vec::new()
                }
                KeyCode::Char('k') | KeyCode::Up => {
                    self.modal = Some(Modal::DeleteVm(modal));
                    self.scroll_modal(-1);
                    Vec::new()
                }
                KeyCode::PageDown => {
                    self.modal = Some(Modal::DeleteVm(modal));
                    self.scroll_modal_page(1);
                    Vec::new()
                }
                KeyCode::PageUp => {
                    self.modal = Some(Modal::DeleteVm(modal));
                    self.scroll_modal_page(-1);
                    Vec::new()
                }
                _ => {
                    self.modal = Some(Modal::DeleteVm(modal));
                    Vec::new()
                }
            },
            Modal::DetachProject(modal) => match key.code {
                KeyCode::Char('y') => {
                    self.forget_detached_member(&modal.project);
                    vec![Effect::UnassignProject {
                        project: modal.project,
                    }]
                }
                KeyCode::Esc | KeyCode::Char('n') | KeyCode::Char('q') => Vec::new(),
                KeyCode::Char('j') | KeyCode::Down => {
                    self.modal = Some(Modal::DetachProject(modal));
                    self.scroll_modal(1);
                    Vec::new()
                }
                KeyCode::Char('k') | KeyCode::Up => {
                    self.modal = Some(Modal::DetachProject(modal));
                    self.scroll_modal(-1);
                    Vec::new()
                }
                _ => {
                    self.modal = Some(Modal::DetachProject(modal));
                    Vec::new()
                }
            },
            Modal::DeleteProject(modal) => match key.code {
                KeyCode::Char('y') => self.delete_project_effect(modal, false),
                KeyCode::Char('f') => self.delete_project_effect(modal, true),
                KeyCode::Esc | KeyCode::Char('n') | KeyCode::Char('q') => Vec::new(),
                KeyCode::Char('j') | KeyCode::Down => {
                    self.modal = Some(Modal::DeleteProject(modal));
                    self.scroll_modal(1);
                    Vec::new()
                }
                KeyCode::Char('k') | KeyCode::Up => {
                    self.modal = Some(Modal::DeleteProject(modal));
                    self.scroll_modal(-1);
                    Vec::new()
                }
                KeyCode::PageDown => {
                    self.modal = Some(Modal::DeleteProject(modal));
                    self.scroll_modal_page(1);
                    Vec::new()
                }
                KeyCode::PageUp => {
                    self.modal = Some(Modal::DeleteProject(modal));
                    self.scroll_modal_page(-1);
                    Vec::new()
                }
                _ => {
                    self.modal = Some(Modal::DeleteProject(modal));
                    Vec::new()
                }
            },
            Modal::CreateVm(mut form) => {
                if key.code == KeyCode::Esc {
                    return Vec::new();
                }
                match key.code {
                    KeyCode::Tab => {
                        form.cycle_focus(false);
                        self.modal = Some(Modal::CreateVm(form));
                    }
                    KeyCode::BackTab => {
                        form.cycle_focus(true);
                        self.modal = Some(Modal::CreateVm(form));
                    }
                    KeyCode::Enter if form.focus == CreateVmFocus::Create => {
                        return self.submit_create_vm(form);
                    }
                    KeyCode::Enter => {
                        form.cycle_focus(false);
                        self.modal = Some(Modal::CreateVm(form));
                    }
                    KeyCode::Char(' ') if form.focus == CreateVmFocus::Configs => {
                        if let Some(config) = form.configs.get_mut(form.config_cursor) {
                            config.selected = !config.selected;
                        }
                        self.modal = Some(Modal::CreateVm(form));
                    }
                    _ => {
                        self.edit_create_vm_form(&mut form, key);
                        self.modal = Some(Modal::CreateVm(form));
                    }
                }
                Vec::new()
            }
            Modal::AssignProject(mut form) => match key.code {
                KeyCode::Esc | KeyCode::Char('q') => Vec::new(),
                KeyCode::Left | KeyCode::Char('h') | KeyCode::Up | KeyCode::Char('k') => {
                    form.cycle(-1);
                    self.modal = Some(Modal::AssignProject(form));
                    Vec::new()
                }
                KeyCode::Right | KeyCode::Char('l') | KeyCode::Down | KeyCode::Char('j') => {
                    form.cycle(1);
                    self.modal = Some(Modal::AssignProject(form));
                    Vec::new()
                }
                KeyCode::Char('r') => {
                    form.read_only = !form.read_only;
                    self.modal = Some(Modal::AssignProject(form));
                    Vec::new()
                }
                KeyCode::Enter => self.submit_assign_project(form),
                _ => {
                    self.modal = Some(Modal::AssignProject(form));
                    Vec::new()
                }
            },
            Modal::ForkWorkspace(mut form) => match key.code {
                KeyCode::Esc => Vec::new(),
                KeyCode::Tab | KeyCode::BackTab => {
                    form.toggle_mode();
                    self.modal = Some(Modal::ForkWorkspace(form));
                    Vec::new()
                }
                KeyCode::Enter => vec![Effect::ForkWorkspace {
                    parent: form.parent,
                    name: form.name,
                    mode: form.mode,
                }],
                KeyCode::Backspace => {
                    form.name.pop();
                    self.modal = Some(Modal::ForkWorkspace(form));
                    Vec::new()
                }
                KeyCode::Char(c)
                    if !key.modifiers.contains(KeyModifiers::CONTROL)
                        && !key.modifiers.contains(KeyModifiers::ALT) =>
                {
                    if form.name.len() < 128 {
                        form.name.push(c);
                    }
                    self.modal = Some(Modal::ForkWorkspace(form));
                    Vec::new()
                }
                _ => {
                    self.modal = Some(Modal::ForkWorkspace(form));
                    Vec::new()
                }
            },
            Modal::ProjectConfig(mut form) => match key.code {
                KeyCode::Esc | KeyCode::Char('q') => Vec::new(),
                KeyCode::Up | KeyCode::Char('k') => {
                    form.select(-1);
                    self.modal = Some(Modal::ProjectConfig(form));
                    Vec::new()
                }
                KeyCode::Down | KeyCode::Char('j') => {
                    form.select(1);
                    self.modal = Some(Modal::ProjectConfig(form));
                    Vec::new()
                }
                KeyCode::Left | KeyCode::Char('h') => {
                    self.cycle_project_config(&mut form, -1);
                    self.modal = Some(Modal::ProjectConfig(form));
                    Vec::new()
                }
                KeyCode::Right | KeyCode::Char('l') => {
                    self.cycle_project_config(&mut form, 1);
                    self.modal = Some(Modal::ProjectConfig(form));
                    Vec::new()
                }
                KeyCode::Enter => self.save_project_config(form),
                KeyCode::Char('r') | KeyCode::Char('L') => self.launch_project_config(form),
                _ => {
                    self.modal = Some(Modal::ProjectConfig(form));
                    Vec::new()
                }
            },
            Modal::Doctor(mut modal) => match key.code {
                KeyCode::Esc | KeyCode::Char('q') => Vec::new(),
                KeyCode::Char('r') => {
                    modal.report = hegn_diagnostics::doctor::run(&self.config);
                    modal.downloading = false;
                    modal.scroll = 0;
                    self.modal = Some(Modal::Doctor(modal));
                    Vec::new()
                }
                KeyCode::Char('d') if modal.report.can_download() && !modal.downloading => {
                    modal.downloading = true;
                    self.modal = Some(Modal::Doctor(modal));
                    vec![Effect::DownloadImages]
                }
                KeyCode::Char('s')
                    if modal.report.can_setup() && !modal.downloading && !modal.setting_up =>
                {
                    self.modal = Some(Modal::Doctor(modal));
                    self.open_setup_confirmation()
                }
                KeyCode::Char('j') | KeyCode::Down => {
                    self.modal = Some(Modal::Doctor(modal));
                    self.scroll_modal(1);
                    Vec::new()
                }
                KeyCode::Char('k') | KeyCode::Up => {
                    self.modal = Some(Modal::Doctor(modal));
                    self.scroll_modal(-1);
                    Vec::new()
                }
                KeyCode::PageDown => {
                    self.modal = Some(Modal::Doctor(modal));
                    self.scroll_modal_page(1);
                    Vec::new()
                }
                KeyCode::PageUp => {
                    self.modal = Some(Modal::Doctor(modal));
                    self.scroll_modal_page(-1);
                    Vec::new()
                }
                _ => {
                    self.modal = Some(Modal::Doctor(modal));
                    Vec::new()
                }
            },
            Modal::Security(prompt) => self.handle_security_key(key, prompt),
            Modal::AddProject(form) => self.handle_add_project_key(key, form),
            Modal::CloneReport(modal) => self.handle_clone_report_key(key, modal),
            Modal::ShellDotfile(modal) => match key.code {
                KeyCode::Char('y') | KeyCode::Char('a') => {
                    self.modal = Some(Modal::ShellDotfile(modal));
                    self.handle_action(ActionId::ShellDotfileApply)
                }
                KeyCode::Char('n') | KeyCode::Char('s') | KeyCode::Esc => {
                    self.modal = Some(Modal::ShellDotfile(modal));
                    self.handle_action(ActionId::ShellDotfileSkip)
                }
                KeyCode::Char('j') | KeyCode::Down => {
                    self.modal = Some(Modal::ShellDotfile(modal));
                    self.scroll_modal(1);
                    Vec::new()
                }
                KeyCode::Char('k') | KeyCode::Up => {
                    self.modal = Some(Modal::ShellDotfile(modal));
                    self.scroll_modal(-1);
                    Vec::new()
                }
                KeyCode::PageDown => {
                    self.modal = Some(Modal::ShellDotfile(modal));
                    self.scroll_modal_page(1);
                    Vec::new()
                }
                KeyCode::PageUp => {
                    self.modal = Some(Modal::ShellDotfile(modal));
                    self.scroll_modal_page(-1);
                    Vec::new()
                }
                _ => {
                    self.modal = Some(Modal::ShellDotfile(modal));
                    Vec::new()
                }
            },
            Modal::Updates(mut state) => match key.code {
                KeyCode::Up | KeyCode::Char('k') => {
                    state.move_cursor(-1);
                    self.modal = Some(Modal::Updates(state));
                    Vec::new()
                }
                KeyCode::Down | KeyCode::Char('j') => {
                    state.move_cursor(1);
                    self.modal = Some(Modal::Updates(state));
                    Vec::new()
                }
                KeyCode::Enter | KeyCode::Char(' ') => {
                    if !state.busy {
                        let row = state.cursor;
                        state.toggle(row);
                    }
                    self.modal = Some(Modal::Updates(state));
                    Vec::new()
                }
                KeyCode::Char('m') => {
                    if !state.busy {
                        state.toggle(UpdateModalState::ROW_MAJOR);
                    }
                    self.modal = Some(Modal::Updates(state));
                    Vec::new()
                }
                KeyCode::Char('a') => {
                    self.modal = Some(Modal::Updates(state));
                    self.handle_action(ActionId::UpdateModalApply)
                }
                KeyCode::Esc | KeyCode::Char('n') => {
                    self.modal = Some(Modal::Updates(state));
                    self.handle_action(ActionId::UpdateModalClose)
                }
                _ => {
                    self.modal = Some(Modal::Updates(state));
                    Vec::new()
                }
            },
        }
    }

    pub(super) fn submit_create_vm(&mut self, form: CreateVmForm) -> Vec<Effect> {
        let name = form.name.trim().to_string();
        if name.is_empty() {
            let mut form = form;
            form.error = Some("enter a VM name".into());
            self.modal = Some(Modal::CreateVm(form));
            return Vec::new();
        }
        vec![Effect::CreateVm {
            name,
            harness: form.harness,
            shell: form.shell,
            vcpus: form.vcpus,
            memory_mib: form.memory_mib,
            profiles: form.selected_configs(),
        }]
    }

    pub(super) fn submit_assign_project(&mut self, form: AssignProjectForm) -> Vec<Effect> {
        let Some(candidate) = form.selected().map(str::to_string) else {
            let mut form = form;
            form.error = Some("no candidate to assign".into());
            self.modal = Some(Modal::AssignProject(form));
            return Vec::new();
        };
        let (project, vm) = match (form.project.clone(), form.vm.clone()) {
            (Some(project), None) => (project, candidate),
            (None, Some(vm)) => (candidate, vm),
            (Some(project), Some(vm)) => (project, vm),
            (None, None) => {
                let mut form = form;
                form.error = Some("select a VM and a project".into());
                self.modal = Some(Modal::AssignProject(form));
                return Vec::new();
            }
        };
        let path = self
            .project_entry_by_name(&project)
            .map(|entry| entry.path.clone())
            .or_else(|| {
                self.projects
                    .iter()
                    .find(|candidate| candidate.name == project)
                    .map(|candidate| candidate.path.clone())
            })
            .unwrap_or_else(|| self.config.projects_root.join(&project));
        vec![Effect::AssignProject {
            project,
            path,
            vm,
            read_only: form.read_only,
        }]
    }

    fn project_entry_by_name(&self, name: &str) -> Option<&hegn_project::ProjectEntry> {
        self.project_entries.iter().find(|entry| entry.name == name)
    }

    fn edit_create_vm_form(&self, form: &mut CreateVmForm, key: KeyEvent) {
        match form.focus {
            CreateVmFocus::Name => match key.code {
                KeyCode::Char(c)
                    if !key.modifiers.contains(KeyModifiers::CONTROL)
                        && !key.modifiers.contains(KeyModifiers::ALT) =>
                {
                    form.name.push(c)
                }
                KeyCode::Backspace => {
                    form.name.pop();
                }
                _ => {}
            },
            CreateVmFocus::Harness => match key.code {
                KeyCode::Left => {
                    form.harness = cycle_optional_harness(form.harness, -1);
                }
                KeyCode::Right | KeyCode::Char(' ') => {
                    form.harness = cycle_optional_harness(form.harness, 1);
                }
                _ => {}
            },
            CreateVmFocus::Shell => match key.code {
                KeyCode::Left => {
                    form.shell = cycle_shell(form.shell, -1);
                }
                KeyCode::Right | KeyCode::Char(' ') => {
                    form.shell = cycle_shell(form.shell, 1);
                }
                _ => {}
            },
            CreateVmFocus::Vcpus => match key.code {
                KeyCode::Left | KeyCode::Char('h') => {
                    form.vcpus = form.vcpus.saturating_sub(1).max(1)
                }
                KeyCode::Right | KeyCode::Char('l') | KeyCode::Char(' ') => {
                    form.vcpus = form.vcpus.saturating_add(1).min(32);
                }
                _ => {}
            },
            CreateVmFocus::Memory => match key.code {
                KeyCode::Left | KeyCode::Char('h') => {
                    form.memory_mib = form.memory_mib.saturating_sub(256).max(128);
                }
                KeyCode::Right | KeyCode::Char('l') | KeyCode::Char(' ') => {
                    form.memory_mib = form.memory_mib.saturating_add(256).min(262_144);
                }
                _ => {}
            },
            CreateVmFocus::Configs => match key.code {
                KeyCode::Up | KeyCode::Char('k') => {
                    form.config_cursor = form
                        .config_cursor
                        .checked_sub(1)
                        .unwrap_or(form.configs.len().saturating_sub(1));
                }
                KeyCode::Down | KeyCode::Char('j') => {
                    form.config_cursor = (form.config_cursor + 1) % form.configs.len().max(1);
                }
                KeyCode::Char(' ') => {
                    if let Some(config) = form.configs.get_mut(form.config_cursor) {
                        config.selected = !config.selected;
                    }
                }
                _ => {}
            },
            CreateVmFocus::Create => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::test_support::*;

    fn project_with_vm(app: &mut App) -> PathBuf {
        let project = app.config.projects_root.join("demo");
        std::fs::create_dir_all(&project).unwrap();
        app.vms = vec![fake_vm(app, "rust", project.clone())];
        assign_fake_project(app, &project, "rust");
        app.projects = vec![Project {
            name: "demo".into(),
            path: project.clone(),
            git: GitSummary::default(),
            last_opened: None,
        }];
        app.visible = vec![0];
        app.selected = 0;
        project
    }

    #[test]
    fn search_mode_edits_filter_and_escape_leaves_it() {
        let (_dir, mut app) = test_app();
        app.set_projects(vec![fake_project("alpha"), fake_project("beta")]);
        app.focus = Focus::Vms;
        app.handle_key(key(KeyCode::Char('/')));
        assert!(app.searching);
        assert_eq!(app.focus, Focus::Projects);
        app.handle_key(key(KeyCode::Char('b')));
        assert_eq!(app.query, "b");
        assert_eq!(app.selected_project().unwrap().name, "beta");
        app.handle_key(key(KeyCode::Esc));
        assert!(!app.searching);
    }

    #[test]
    fn quit_key_sets_flag() {
        let (_dir, mut app) = test_app();
        let effects = app.handle_key(key(KeyCode::Char('q')));
        assert!(app.should_quit);
        assert!(matches!(effects.as_slice(), [Effect::Quit]));
    }

    #[test]
    fn tab_toggles_project_sections() {
        let (_dir, mut app) = test_app();
        app.screen = Screen::Project;
        app.focus = Focus::Vm;
        app.handle_key(key(KeyCode::Tab));
        assert_eq!(app.focus, Focus::Snapshots);
        app.handle_key(key(KeyCode::Tab));
        assert_eq!(app.focus, Focus::Health);
        app.handle_key(key(KeyCode::Tab));
        assert_eq!(app.focus, Focus::Git);
        app.handle_key(key(KeyCode::Tab));
        assert_eq!(app.focus, Focus::Vm);
        app.handle_key(key(KeyCode::BackTab));
        assert_eq!(app.focus, Focus::Git);
    }

    #[test]
    fn shift_tab_walks_focus_backwards_on_every_screen() {
        let (_dir, mut app) = test_app();
        app.focus = Focus::Projects;
        app.handle_key(key(KeyCode::BackTab));
        assert_eq!(app.focus, Focus::Preview);
        app.handle_key(key(KeyCode::Tab));
        assert_eq!(app.focus, Focus::Projects);

        app.screen = Screen::Project;
        app.focus = Focus::Vm;
        app.handle_key(key(KeyCode::BackTab));
        assert_eq!(app.focus, Focus::Git);

        app.screen = Screen::Vm;
        app.focus = Focus::Projects;
        app.handle_key(key(KeyCode::BackTab));
        assert_eq!(app.focus, Focus::Health);
    }

    #[test]
    fn number_keys_jump_to_project_sections() {
        let (_dir, mut app) = test_app();
        app.screen = Screen::Project;
        app.focus = Focus::Vm;
        app.handle_key(key(KeyCode::Char('2')));
        assert_eq!(app.focus, Focus::Snapshots);
        app.handle_key(key(KeyCode::Char('3')));
        assert_eq!(app.focus, Focus::Health);
        app.handle_key(key(KeyCode::Char('4')));
        assert_eq!(app.focus, Focus::Git);
        app.handle_key(key(KeyCode::Char('1')));
        assert_eq!(app.focus, Focus::Vm);
    }

    #[test]
    fn vm_screen_keys_cycle_its_sections() {
        let (_dir, mut app) = test_app();
        app.vms = vec![fake_vm(&app, "rust", app.config.projects_root.join("demo"))];
        app.open_vm_screen("rust".into());
        assert_eq!(app.focus, Focus::Projects);
        app.handle_key(key(KeyCode::Char('2')));
        assert_eq!(app.focus, Focus::Snapshots);
        app.handle_key(key(KeyCode::Char('3')));
        assert_eq!(app.focus, Focus::Tools);
        app.handle_key(key(KeyCode::Char('4')));
        assert_eq!(app.focus, Focus::Health);
        app.handle_key(key(KeyCode::Tab));
        assert_eq!(app.focus, Focus::Projects);
        app.handle_key(key(KeyCode::Esc));
        assert_eq!(app.screen, Screen::Dashboard);
    }

    #[test]
    fn vm_screen_snapshot_section_uses_n_for_snapshots() {
        let (_dir, mut app) = test_app();
        app.vms = vec![fake_vm(&app, "rust", app.config.projects_root.join("demo"))];
        app.open_vm_screen("rust".into());
        app.focus = Focus::Snapshots;
        let effects = app.handle_key(key(KeyCode::Char('n')));
        assert!(effects.is_empty());
        assert!(app.modal.is_none(), "n must not open create-VM here");
        assert!(
            app.toast
                .as_ref()
                .is_some_and(|toast| toast.text.contains("hegn snapshot create"))
        );
    }

    #[test]
    fn vm_screen_actions_emit_vm_effects() {
        let (_dir, mut app) = test_app();
        app.vms = vec![fake_vm(&app, "rust", app.config.projects_root.join("demo"))];
        app.open_vm_screen("rust".into());

        let effects = app.handle_key(key(KeyCode::Char('s')));
        let request = match effects.as_slice() {
            [Effect::AttachSsh { vm, request, .. }] if vm == "rust" => *request,
            other => panic!("expected AttachSsh, got {other:?}"),
        };
        app.focus = Focus::Tools;
        assert!(
            app.handle_key(key(KeyCode::Enter)).is_empty(),
            "a repeated attach request is suppressed while the worker runs"
        );
        assert!(app.handle_ssh_ready(request, "rust".into(), None));
        assert!(matches!(
            app.handle_key(key(KeyCode::Enter)).as_slice(),
            [Effect::AttachSsh { vm, .. }] if vm == "rust"
        ));
        assert!(matches!(
            app.handle_key(key(KeyCode::Char('S'))).as_slice(),
            [Effect::StopVm { vm }] if vm == "rust"
        ));
        assert!(matches!(
            app.handle_key(key(KeyCode::Char('A'))).as_slice(),
            [Effect::ApplyVm { vm }] if vm == "rust"
        ));
    }

    #[test]
    fn enter_never_confirms_a_deletion() {
        let (_dir, mut app) = test_app();
        let inside = app.config.vms_dir.join("demo").join("workspace");
        let vm = fake_vm(&app, "demo", inside);
        app.vms = vec![vm];
        app.attached_vm = Some("demo".into());
        app.focus = Focus::Vm;
        app.confirm_delete_vm();
        app.handle_key(key(KeyCode::Enter));
        assert!(matches!(
            app.modal,
            Some(Modal::DeleteVm(DeleteVmModal {
                stage: DeleteVmStage::Confirm,
                ..
            }))
        ));

        app.handle_key(key(KeyCode::Char('y')));
        let effects = app.handle_key(key(KeyCode::Enter));
        assert!(effects.is_empty(), "Enter must not delete files");
        assert!(matches!(
            app.modal,
            Some(Modal::DeleteVm(DeleteVmModal {
                stage: DeleteVmStage::Files,
                ..
            }))
        ));
    }

    #[test]
    fn enter_never_confirms_destructive_prompts() {
        let (_dir, mut app) = test_app();
        app.modal = Some(Modal::Confirm(ConfirmPrompt {
            title: "Delete snapshot".into(),
            message: "Delete 'demo'?".into(),
            confirm_label: "Delete".into(),
            action: ConfirmAction::DeleteSnapshot("demo".into()),
            scroll: 0,
        }));
        app.handle_key(key(KeyCode::Enter));
        assert!(matches!(app.modal, Some(Modal::Confirm(_))));

        app.modal = Some(Modal::Security(SecurityPrompt {
            command: "rm -rf /projects/parser".into(),
            project: PathBuf::from("/tmp"),
            inspection: app
                .security_engine()
                .inspect("rm -rf /projects/parser", None),
            error: None,
            scroll: 0,
        }));
        app.handle_key(key(KeyCode::Enter));
        assert!(
            matches!(app.modal, Some(Modal::Security(_))),
            "Enter must not allow a flagged command"
        );
    }

    #[test]
    fn create_vm_modal_emits_a_create_effect() {
        let (_dir, mut app) = test_app();
        app.handle_key(key(KeyCode::Char('n')));
        assert!(matches!(app.modal, Some(Modal::CreateVm(_))));
        for c in "rust".chars() {
            app.handle_key(key(KeyCode::Char(c)));
        }
        // Tab through harness, shell, resources and package selection to the
        // create button.
        for _ in 0..6 {
            app.handle_key(key(KeyCode::Tab));
        }
        let effects = app.handle_key(key(KeyCode::Enter));
        assert!(matches!(
            effects.as_slice(),
            [Effect::CreateVm { name, shell, .. }]
                if name == "rust" && *shell == hegn_config::Shell::Bash
        ));
        assert!(app.modal.is_none());
    }

    #[test]
    fn create_vm_modal_cycles_optional_harness_and_shell() {
        let (_dir, mut app) = test_app();
        app.handle_key(key(KeyCode::Char('n')));
        app.handle_key(key(KeyCode::Tab));
        let Some(Modal::CreateVm(form)) = &app.modal else {
            panic!("expected create-VM modal");
        };
        assert_eq!(form.focus, CreateVmFocus::Harness);
        assert_eq!(form.harness, None, "the dropdown starts at none");

        app.handle_key(key(KeyCode::Right));
        let Some(Modal::CreateVm(form)) = &app.modal else {
            panic!("expected create-VM modal");
        };
        assert_eq!(form.harness, Some(Harness::Opencode));
        app.handle_key(key(KeyCode::Left));
        let Some(Modal::CreateVm(form)) = &app.modal else {
            panic!("expected create-VM modal");
        };
        assert_eq!(form.harness, None, "left wraps back to none");
        app.handle_key(key(KeyCode::Left));
        let Some(Modal::CreateVm(form)) = &app.modal else {
            panic!("expected create-VM modal");
        };
        assert_eq!(form.harness, Some(Harness::GeminiCli));

        app.handle_key(key(KeyCode::Tab));
        let Some(Modal::CreateVm(form)) = &app.modal else {
            panic!("expected create-VM modal");
        };
        assert_eq!(form.focus, CreateVmFocus::Shell);
        assert_eq!(form.shell, hegn_config::Shell::Bash);
        app.handle_key(key(KeyCode::Char(' ')));
        let Some(Modal::CreateVm(form)) = &app.modal else {
            panic!("expected create-VM modal");
        };
        assert_eq!(form.shell, hegn_config::Shell::Zsh);
        app.handle_key(key(KeyCode::Left));
        let Some(Modal::CreateVm(form)) = &app.modal else {
            panic!("expected create-VM modal");
        };
        assert_eq!(form.shell, hegn_config::Shell::Bash);
    }

    #[test]
    fn snapshot_focus_supports_documented_new_shortcut() {
        let (_dir, mut app) = test_app();
        app.focus = Focus::Snapshots;
        app.handle_key(key(KeyCode::Char('n')));
        let toast = app.toast.as_ref().unwrap();
        assert!(
            toast.text.contains("hegn snapshot create"),
            "{}",
            toast.text
        );
    }

    #[test]
    fn terminal_input_collects_and_clears_on_empty_submit() {
        let (_dir, mut app) = test_app();
        app.screen = Screen::Project;
        app.handle_key(key(KeyCode::Char('i')));
        app.handle_key(key(KeyCode::Char('i')));
        app.handle_key(key(KeyCode::Char('l')));
        app.handle_key(key(KeyCode::Char('s')));
        assert_eq!(app.input, "ls");
        app.handle_key(key(KeyCode::Backspace));
        assert_eq!(app.input, "l");
        app.input.clear();
        app.handle_key(key(KeyCode::Enter));
        assert!(app.input.is_empty());
    }

    #[test]
    fn terminal_starts_in_normal_mode_and_i_enters_insert() {
        let (_dir, mut app) = test_app();
        app.screen = Screen::Project;
        // Normal mode swallows printable keys instead of forwarding them.
        app.handle_key(key(KeyCode::Char('x')));
        assert!(app.input.is_empty());
        app.handle_key(key(KeyCode::Char('i')));
        assert_eq!(app.terminal_mode, TerminalMode::Normal);
        app.handle_key(key(KeyCode::Char('i')));
        assert_eq!(app.terminal_mode, TerminalMode::Insert);
        app.handle_key(key(KeyCode::Char('x')));
        assert_eq!(app.input, "x");
        app.handle_key(key(KeyCode::Esc));
        assert_eq!(app.terminal_mode, TerminalMode::Normal);
        assert_eq!(app.screen, Screen::Project);
        // Esc in normal mode returns focus to the sections; the pane stays.
        app.handle_key(key(KeyCode::Esc));
        assert_eq!(app.screen, Screen::Project);
        // Left (or the breadcrumb) leaves the project.
        app.handle_key(key(KeyCode::Left));
        assert_eq!(app.screen, Screen::Dashboard);
    }

    #[test]
    fn insert_mode_esc_does_not_leave_the_terminal() {
        let (_dir, mut app) = test_app();
        app.screen = Screen::Project;
        app.handle_key(key(KeyCode::Char('a')));
        assert_eq!(app.terminal_mode, TerminalMode::Insert);
        app.handle_key(key(KeyCode::Esc));
        assert_eq!(app.screen, Screen::Project);
    }

    #[test]
    fn left_arrow_leaves_the_project_terminal_in_normal_mode() {
        let (_dir, mut app) = test_app();
        app.attach_console(Box::new(FakeConsole::new("/projects/demo")));
        assert_eq!(app.screen, Screen::Project);

        app.handle_key(key(KeyCode::Left));
        assert_eq!(app.screen, Screen::Dashboard);
    }

    #[test]
    fn left_arrow_in_insert_or_raw_mode_does_not_leave_the_terminal() {
        let (_dir, mut app) = test_app();
        app.attach_console(Box::new(FakeConsole::new("/projects/demo")));

        app.terminal_mode = TerminalMode::Insert;
        app.handle_key(key(KeyCode::Left));
        assert_eq!(app.screen, Screen::Project);

        app.terminal_mode = TerminalMode::Raw;
        app.handle_key(key(KeyCode::Left));
        assert_eq!(app.screen, Screen::Project);
    }

    #[test]
    fn fork_workspace_is_reachable_from_the_project_terminal() {
        let (dir, mut app) = test_app();
        let project = project_with_vm(&mut app);
        app.attach_console(Box::new(FakeConsole::new(project)));
        assert_eq!(app.screen, Screen::Project);
        let effects = app.handle_key(key(KeyCode::Char('M')));
        assert!(effects.is_empty());
        match &app.modal {
            Some(Modal::ForkWorkspace(form)) => assert_eq!(form.parent, "demo"),
            other => panic!("expected fork form, got {other:?}"),
        }
        let _ = dir;
    }

    #[test]
    fn help_search_mode_captures_typing_and_clears_in_steps() {
        let (_dir, mut app) = test_app();
        app.modal = Some(Modal::Help(HelpState::default()));
        app.handle_key(key(KeyCode::Char('/')));
        assert!(matches!(&app.modal, Some(Modal::Help(help)) if help.searching));

        for c in "sq".chars() {
            app.handle_key(key(KeyCode::Char(c)));
        }
        let Some(Modal::Help(help)) = &app.modal else {
            panic!("typing must not close the help modal");
        };
        assert_eq!(help.query, "sq");

        app.handle_key(key(KeyCode::Backspace));
        app.handle_key(key(KeyCode::Esc));
        let Some(Modal::Help(help)) = &app.modal else {
            panic!("the first Esc stops searching");
        };
        assert!(!help.searching);
        assert_eq!(help.query, "s");

        app.handle_key(key(KeyCode::Esc));
        assert!(matches!(&app.modal, Some(Modal::Help(help)) if help.query.is_empty()));

        app.handle_key(key(KeyCode::Esc));
        assert!(app.modal.is_none());
    }

    #[test]
    fn vm_focus_and_delete_double_confirmation() {
        let (_dir, mut app) = test_app();
        let inside = app.config.vms_dir.join("demo").join("workspace");
        app.focus = Focus::Vm;
        let vm = fake_vm(&app, "demo", inside);
        app.vms = vec![vm];
        app.attached_vm = Some("demo".into());
        app.confirm_delete_vm();

        app.handle_key(key(KeyCode::Char('y')));
        assert!(matches!(
            app.modal,
            Some(Modal::DeleteVm(DeleteVmModal {
                stage: DeleteVmStage::Files,
                ..
            }))
        ));
        let effects = app.handle_key(key(KeyCode::Char('y')));
        assert!(matches!(
            effects.as_slice(),
            [Effect::DeleteVm {
                vm,
                delete_files: true
            }] if vm == "demo"
        ));
    }

    #[test]
    fn dashboard_vm_pane_delete_key_deletes_the_highlighted_vm() {
        let (_dir, mut app) = test_app();
        project_with_vm(&mut app);
        app.vms.push(fake_vm(
            &app,
            "other",
            app.config.vms_dir.join("other").join("workspace"),
        ));
        app.dashboard_vm_selected = 1;
        app.screen = Screen::Dashboard;
        app.focus = Focus::Vms;

        app.handle_key(key(KeyCode::Char('D')));
        let Some(Modal::DeleteVm(modal)) = &app.modal else {
            panic!("the VM pane must delete the VM, not detach a project");
        };
        assert_eq!(modal.vm.name, "other");
        assert_eq!(modal.members, 0);
    }

    #[test]
    fn dashboard_project_pane_delete_key_detaches_the_project() {
        let (_dir, mut app) = test_app();
        project_with_vm(&mut app);
        app.screen = Screen::Dashboard;
        app.focus = Focus::Projects;

        app.handle_key(key(KeyCode::Char('D')));
        let Some(Modal::DetachProject(modal)) = &app.modal else {
            panic!("expected a project detach confirmation");
        };
        assert_eq!(modal.project, "demo");
        assert_eq!(modal.vm, "rust");
    }

    #[test]
    fn projects_focus_delete_opens_the_project_delete_modal() {
        let (_dir, mut app) = test_app();
        let project = project_with_vm(&mut app);
        app.focus = Focus::Projects;

        app.handle_key(key(KeyCode::Char('d')));
        let Some(Modal::DeleteProject(modal)) = &app.modal else {
            panic!("expected a project delete confirmation");
        };
        assert_eq!(modal.project.name, "demo");
        assert_eq!(modal.vms, vec!["rust".to_string()]);
        assert_eq!(modal.project.path, project);
    }

    #[test]
    fn project_delete_without_a_vm_does_not_need_a_vm() {
        let (_dir, mut app) = test_app();
        app.projects = vec![Project {
            name: "empty".into(),
            path: app.config.projects_root.join("empty"),
            git: GitSummary::default(),
            last_opened: None,
        }];
        app.visible = vec![0];
        app.selected = 0;
        app.vms.clear();
        app.focus = Focus::Projects;

        app.handle_key(key(KeyCode::Char('d')));
        let Some(Modal::DeleteProject(modal)) = &app.modal else {
            panic!("expected a project delete confirmation");
        };
        assert!(modal.vms.is_empty());
    }

    #[test]
    fn delete_project_asks_about_files_and_shows_git_state() {
        let (_dir, mut app) = test_app();
        let path = app.config.projects_root.join("dirty");
        std::fs::create_dir_all(&path).unwrap();
        let status = std::process::Command::new("git")
            .arg("-C")
            .arg(&path)
            .args(["init", "--quiet"])
            .status()
            .unwrap();
        assert!(status.success());
        std::fs::write(path.join("untracked.txt"), "work in progress").unwrap();
        app.projects = vec![Project {
            name: "dirty".into(),
            path: path.clone(),
            git: GitSummary::default(),
            last_opened: None,
        }];
        app.visible = vec![0];
        app.selected = 0;

        app.handle_key(key(KeyCode::Char('d')));
        let Some(Modal::DeleteProject(modal)) = &app.modal else {
            panic!("expected a project delete confirmation");
        };
        assert!(modal.git.is_repo);
        assert_eq!(modal.git.untracked, 1);

        // Enter never confirms a destructive prompt.
        let effects = app.handle_key(key(KeyCode::Enter));
        assert!(effects.is_empty());
        assert!(matches!(app.modal, Some(Modal::DeleteProject(_))));

        let effects = app.handle_key(key(KeyCode::Char('f')));
        assert!(matches!(
            effects.as_slice(),
            [Effect::DeleteProject { project, delete_files: true }] if project == &path
        ));
        assert!(app.modal.is_none());
    }

    #[test]
    fn keeping_project_files_emits_a_keep_effect() {
        let (_dir, mut app) = test_app();
        let path = app.config.projects_root.join("demo");
        std::fs::create_dir_all(&path).unwrap();
        app.projects = vec![Project {
            name: "demo".into(),
            path: path.clone(),
            git: GitSummary::default(),
            last_opened: None,
        }];
        app.visible = vec![0];
        app.selected = 0;

        app.handle_key(key(KeyCode::Char('d')));
        let effects = app.handle_key(key(KeyCode::Char('y')));
        assert!(matches!(
            effects.as_slice(),
            [Effect::DeleteProject { project, delete_files: false }] if project == &path
        ));
    }

    #[test]
    fn number_keys_do_nothing_without_a_selected_project() {
        let (_dir, mut app) = test_app();
        app.set_projects(vec![]);
        app.screen = Screen::Dashboard;
        app.focus = Focus::Projects;

        assert!(app.handle_key(key(KeyCode::Char('2'))).is_empty());
        assert_eq!(app.screen, Screen::Dashboard);
        assert_eq!(app.focus, Focus::Vms);

        assert!(app.handle_key(key(KeyCode::Char('3'))).is_empty());
        assert_eq!(app.screen, Screen::Dashboard);
        assert_eq!(app.focus, Focus::Details);

        assert!(app.handle_key(key(KeyCode::Char('4'))).is_empty());
        assert_eq!(app.focus, Focus::Preview);
        assert!(app.handle_key(key(KeyCode::Char('1'))).is_empty());
        assert_eq!(app.focus, Focus::Projects);
        assert!(app.toast.is_none());
    }

    #[test]
    fn number_keys_focus_panes_on_the_open_screens() {
        let (_dir, mut app) = test_app();
        let mut project = fake_project("demo");
        project.path = app.config.projects_root.join("demo");
        std::fs::create_dir_all(&project.path).unwrap();
        app.set_projects(vec![project]);
        app.screen = Screen::Project;

        app.handle_key(key(KeyCode::Char('2')));
        assert_eq!(app.screen, Screen::Project);
        assert_eq!(app.focus, Focus::Snapshots);
        assert_eq!(app.project_view, ProjectView::Split);
    }

    #[test]
    fn keeping_files_emits_a_keep_effect() {
        let (_dir, mut app) = test_app();
        let inside = app.config.vms_dir.join("demo").join("workspace");
        app.focus = Focus::Vm;
        let vm = fake_vm(&app, "demo", inside);
        app.vms = vec![vm];
        app.attached_vm = Some("demo".into());
        app.confirm_delete_vm();
        app.handle_key(key(KeyCode::Char('y')));
        let effects = app.handle_key(key(KeyCode::Char('n')));
        assert!(matches!(
            effects.as_slice(),
            [Effect::DeleteVm {
                vm,
                delete_files: false
            }] if vm == "demo"
        ));
    }

    #[test]
    fn stop_shortcut_only_works_with_vm_focus() {
        let (_dir, mut app) = test_app();
        let inside = app.config.vms_dir.join("demo").join("workspace");
        app.vms = vec![fake_vm(&app, "demo", inside)];
        app.focus = Focus::Projects;
        let effects = app.handle_key(key(KeyCode::Char('S')));
        assert!(
            effects.is_empty(),
            "S must not stop a VM from the dashboard picker"
        );
        app.focus = Focus::Vm;
        app.projects = vec![Project {
            name: "demo".into(),
            path: app.config.projects_root.join("demo"),
            git: GitSummary::default(),
            last_opened: None,
        }];
        app.visible = vec![0];
        app.selected = 0;
        let project = app.config.projects_root.join("demo");
        std::fs::create_dir_all(&project).unwrap();
        assign_fake_project(&mut app, &project, "demo");
        app.refresh_vm_filter();
        let effects = app.handle_key(key(KeyCode::Char('S')));
        assert!(matches!(
            effects.as_slice(),
            [Effect::StopVm { vm }] if vm == "demo"
        ));
    }

    #[test]
    fn a_section_number_keeps_the_split_view() {
        let (_dir, mut app) = test_app();
        app.screen = Screen::Project;
        app.project_view = ProjectView::Split;
        app.focus = Focus::Vm;
        app.handle_key(key(KeyCode::Char('2')));
        assert_eq!(app.project_view, ProjectView::Split);
        assert_eq!(app.focus, Focus::Snapshots);
        assert!(!app.terminal_focus);
    }

    #[test]
    fn digits_stay_text_in_the_terminal_and_in_filter_fields() {
        let (_dir, mut app) = test_app();
        app.screen = Screen::Project;
        app.focus = Focus::Vm;
        app.terminal_focus = true;
        app.handle_key(key(KeyCode::Char('2')));
        assert_eq!(app.focus, Focus::Vm, "digits belong to the terminal");

        app.screen = Screen::Dashboard;
        app.terminal_focus = false;
        app.focus = Focus::Projects;
        app.handle_key(key(KeyCode::Char('/')));
        app.handle_key(key(KeyCode::Char('2')));
        assert_eq!(app.query, "2");
        assert_eq!(app.focus, Focus::Projects);
    }

    #[test]
    fn esc_keeps_the_terminal_expanded_until_left_or_breadcrumb() {
        let (_dir, mut app) = test_app();
        app.attach_console(Box::new(FakeConsole::new("/projects/demo")));
        assert_eq!(app.project_view, ProjectView::Split);
        app.terminal_mode = TerminalMode::Insert;
        app.handle_key(key(KeyCode::Esc));
        assert_eq!(app.terminal_mode, TerminalMode::Normal);
        assert!(app.terminal_focus);
        app.handle_key(key(KeyCode::Esc));
        assert_eq!(app.project_view, ProjectView::Split);
        assert!(!app.terminal_focus);
        app.handle_key(key(KeyCode::Left));
        assert_eq!(app.screen, Screen::Dashboard);
    }

    #[test]
    fn delete_vm_cancel_keys_emit_nothing() {
        let (_dir, mut app) = test_app();
        let inside = app.config.vms_dir.join("demo").join("workspace");
        app.vms = vec![fake_vm(&app, "demo", inside)];
        app.attached_vm = Some("demo".into());
        app.confirm_delete_vm();

        app.handle_key(key(KeyCode::Char('d')));
        let effects = app.handle_key(key(KeyCode::Esc));
        assert!(effects.is_empty());
        assert!(app.modal.is_none());

        app.confirm_delete_vm();
        let effects = app.handle_key(key(KeyCode::Char('n')));
        assert!(effects.is_empty());
        assert!(app.modal.is_none());
    }

    #[test]
    fn delete_vm_escape_at_the_files_question_keeps_the_vm() {
        let (_dir, mut app) = test_app();
        let inside = app.config.vms_dir.join("demo").join("workspace");
        app.vms = vec![fake_vm(&app, "demo", inside)];
        app.attached_vm = Some("demo".into());
        app.confirm_delete_vm();
        app.handle_key(key(KeyCode::Char('y')));

        let effects = app.handle_key(key(KeyCode::Esc));

        assert!(
            effects.is_empty(),
            "the last chance must not delete: {effects:?}"
        );
        assert!(app.modal.is_none());
    }

    #[test]
    fn project_delete_cancel_keys_emit_nothing() {
        let (_dir, mut app) = test_app();
        let path = app.config.projects_root.join("demo");
        std::fs::create_dir_all(&path).unwrap();
        app.projects = vec![Project {
            name: "demo".into(),
            path,
            git: GitSummary::default(),
            last_opened: None,
        }];
        app.visible = vec![0];
        app.selected = 0;

        for cancel in [KeyCode::Char('n'), KeyCode::Char('q'), KeyCode::Esc] {
            app.handle_key(key(KeyCode::Char('d')));
            assert!(matches!(app.modal, Some(Modal::DeleteProject(_))));
            let effects = app.handle_key(key(cancel));
            assert!(
                effects.is_empty(),
                "{cancel:?} must not delete: {effects:?}"
            );
            assert!(app.modal.is_none());
        }
    }

    #[test]
    fn dashboard_keys_open_the_add_project_tabs() {
        let (_dir, mut app) = test_app();
        app.handle_key(key(KeyCode::Char('c')));
        assert!(matches!(
            &app.modal,
            Some(Modal::AddProject(form)) if form.tab == AddTab::New
        ));
        app.handle_key(key(KeyCode::Esc));
        assert!(app.modal.is_none());

        app.handle_key(key(KeyCode::Char('h')));
        assert!(matches!(
            &app.modal,
            Some(Modal::AddProject(form)) if form.tab == AddTab::Link
        ));
        app.handle_key(key(KeyCode::Esc));

        app.handle_key(key(KeyCode::Left));
        assert!(matches!(
            &app.modal,
            Some(Modal::AddProject(form)) if form.tab == AddTab::Link
        ));
        app.handle_key(key(KeyCode::Esc));

        app.handle_key(key(KeyCode::Right));
        assert!(matches!(
            &app.modal,
            Some(Modal::AddProject(form)) if form.tab == AddTab::New
        ));
    }

    #[test]
    fn add_new_form_creates_and_registers_a_directory() {
        let (_dir, mut app) = test_app();
        app.handle_key(key(KeyCode::Char('c')));
        for c in "demo-app".chars() {
            app.handle_key(key(KeyCode::Char(c)));
        }
        app.handle_key(key(KeyCode::Tab)); // VM
        app.handle_key(key(KeyCode::Tab)); // Submit
        app.handle_key(key(KeyCode::Enter));
        assert!(app.modal.is_none(), "{:?}", app.modal);
        let path = app.config.projects_root.join("demo-app");
        assert!(path.join("AGENTS.md").is_file());
        assert!(app.projects.iter().any(|project| project.path == path));
        let registry = hegn_project::ProjectRegistry::load(&app.config.state_dir).unwrap();
        assert!(registry.get("demo-app").is_some());
    }

    #[test]
    fn add_new_empty_name_keeps_the_form_open() {
        let (_dir, mut app) = test_app();
        app.handle_key(key(KeyCode::Char('c')));
        app.handle_key(key(KeyCode::Enter));
        match &app.modal {
            Some(Modal::AddProject(form)) => {
                let error = form.error.as_deref().unwrap_or_default();
                assert!(error.contains("project name"), "{error}");
            }
            other => panic!("expected the add form, got {other:?}"),
        }
        assert_eq!(
            std::fs::read_dir(&app.config.projects_root)
                .unwrap()
                .count(),
            0
        );
    }

    #[test]
    fn clone_tab_auto_names_from_the_url_until_the_name_is_edited() {
        let (_dir, mut app) = test_app();
        app.handle_key(key(KeyCode::Char('c')));
        app.handle_key(key(KeyCode::Char('3')));
        assert!(matches!(
            &app.modal,
            Some(Modal::AddProject(form)) if form.tab == AddTab::Clone
                && form.focus == AddFocus::Url
        ));
        for c in "https://example.com/team/demo.git".chars() {
            app.handle_key(key(KeyCode::Char(c)));
        }
        assert!(matches!(
            &app.modal,
            Some(Modal::AddProject(form)) if form.name == "demo" && !form.name_touched
        ));
        app.handle_key(key(KeyCode::Tab)); // Name
        for c in "-manual".chars() {
            app.handle_key(key(KeyCode::Char(c)));
        }
        assert!(matches!(
            &app.modal,
            Some(Modal::AddProject(form)) if form.name == "demo-manual" && form.name_touched
        ));
        app.handle_key(key(KeyCode::BackTab)); // Url
        app.handle_key(key(KeyCode::Backspace));
        assert!(matches!(
            &app.modal,
            Some(Modal::AddProject(form)) if form.name == "demo-manual"
        ));
    }

    #[test]
    fn add_link_form_creates_a_symlink_and_auto_names_it() {
        let (dir, mut app) = test_app();
        let source = dir.path().join("outside/demo");
        std::fs::create_dir_all(&source).unwrap();

        app.handle_key(key(KeyCode::Char('h')));
        for ch in source.to_string_lossy().chars() {
            app.handle_key(key(KeyCode::Char(ch)));
        }
        app.handle_key(key(KeyCode::Enter));

        assert!(
            app.modal.is_none(),
            "successful link closes the modal: {:?}",
            app.modal
        );
        let link = app.config.projects_root.join("demo");
        assert!(
            std::fs::symlink_metadata(&link)
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert!(app.projects.iter().any(|project| project.name == "demo"));
        assert!(
            hegn_project::ProjectRegistry::load(&app.config.state_dir)
                .unwrap()
                .get("demo")
                .is_some()
        );
    }

    #[test]
    fn add_link_form_rejects_empty_missing_and_protected_paths() {
        let (_dir, mut app) = test_app();
        app.handle_key(key(KeyCode::Char('h')));
        app.handle_key(key(KeyCode::Enter));
        match &app.modal {
            Some(Modal::AddProject(form)) => {
                assert!(
                    form.error
                        .as_deref()
                        .unwrap_or("")
                        .contains("enter the path"),
                    "{:?}",
                    form.error
                );
            }
            other => panic!("expected the add form, got {other:?}"),
        }

        app.modal = None;
        app.handle_key(key(KeyCode::Char('h')));
        for c in "/definitely/missing/hegn-import".chars() {
            app.handle_key(key(KeyCode::Char(c)));
        }
        app.handle_key(key(KeyCode::Enter));
        match &app.modal {
            Some(Modal::AddProject(form)) => assert!(
                form.error
                    .as_deref()
                    .unwrap_or("")
                    .contains("does not exist"),
                "{:?}",
                form.error
            ),
            other => panic!("expected the add form, got {other:?}"),
        }

        app.modal = None;
        std::fs::create_dir_all(&app.config.state_dir).unwrap();
        let state_path = app.config.state_dir.to_string_lossy().into_owned();
        app.handle_key(key(KeyCode::Char('h')));
        for ch in state_path.chars() {
            app.handle_key(key(KeyCode::Char(ch)));
        }
        app.handle_key(key(KeyCode::Enter));
        match &app.modal {
            Some(Modal::AddProject(form)) => assert!(
                form.error
                    .as_deref()
                    .unwrap_or("")
                    .contains("overlaps hegn state"),
                "{:?}",
                form.error
            ),
            other => panic!("expected the add form, got {other:?}"),
        }
        assert!(app.projects.is_empty());
    }

    #[test]
    fn clone_report_deletes_only_on_d_and_keeps_on_enter() {
        let (_dir, mut app) = test_app();
        let path = app.config.projects_root.join("demo");
        std::fs::create_dir_all(&path).unwrap();
        app.modal = Some(Modal::CloneReport(CloneReportModal {
            name: "demo".into(),
            path: path.clone(),
            vm: None,
            report: hegn_project::RepoReport::default(),
            scroll: 0,
        }));
        app.handle_key(key(KeyCode::Enter));
        assert!(app.modal.is_none());
        assert!(path.is_dir(), "Enter keeps the clone");
        assert!(
            hegn_project::ProjectRegistry::load(&app.config.state_dir)
                .unwrap()
                .get("demo")
                .is_some(),
            "the registry entry appears only after the report is accepted"
        );

        let second = app.config.projects_root.join("discard");
        std::fs::create_dir_all(&second).unwrap();
        app.modal = Some(Modal::CloneReport(CloneReportModal {
            name: "discard".into(),
            path: second.clone(),
            vm: None,
            report: hegn_project::RepoReport::default(),
            scroll: 0,
        }));
        app.handle_key(key(KeyCode::Char('d')));
        assert!(app.modal.is_none());
        assert!(!second.exists());
        assert!(
            hegn_project::ProjectRegistry::load(&app.config.state_dir)
                .unwrap()
                .get("discard")
                .is_none(),
            "deleting a rejected clone must not register it"
        );
    }

    #[test]
    fn clone_warning_opens_the_security_prompt_and_allow_starts_the_job() {
        let (_dir, mut app) = test_app();
        app.set_security_mode(hegn_config::SecurityMode::Warn);
        app.handle_key(key(KeyCode::Char('c')));
        app.handle_key(key(KeyCode::Char('3')));
        let url = "https://іnstall.example-clі.dev/demo";
        for c in url.chars() {
            app.handle_key(key(KeyCode::Char(c)));
        }
        let effects = app.handle_key(key(KeyCode::Enter));
        assert!(effects.is_empty(), "the warning must wait for consent");
        assert!(matches!(app.modal, Some(Modal::Security(_))));
        assert!(app.pending_clone.is_some());

        let effects = app.handle_key(key(KeyCode::Char('a')));
        assert!(matches!(effects.as_slice(), [Effect::CloneProject(_)]));
        assert!(app.pending_clone.is_none());
        assert!(matches!(&app.modal, Some(Modal::AddProject(form)) if form.busy.is_some()));
    }

    #[test]
    fn add_link_completion_expands_the_common_prefix_and_selects_a_suggestion() {
        let (dir, mut app) = test_app();
        let root = dir.path().join("completion");
        std::fs::create_dir_all(root.join("alpha")).unwrap();
        std::fs::create_dir_all(root.join("alpine")).unwrap();
        app.handle_key(key(KeyCode::Char('h')));
        let prefix = format!("{}/al", root.display());
        for c in prefix.chars() {
            app.handle_key(key(KeyCode::Char(c)));
        }
        app.handle_key(crossterm::event::KeyEvent::new(
            KeyCode::Char(' '),
            crossterm::event::KeyModifiers::CONTROL,
        ));
        let Some(Modal::AddProject(form)) = &app.modal else {
            panic!("expected the add form");
        };
        assert_eq!(form.suggestions.len(), 2);
        assert_eq!(form.path, format!("{}/alp", root.display()));
        assert_eq!(form.suggestion_cursor, Some(0));

        app.handle_key(key(KeyCode::Down));
        app.handle_key(key(KeyCode::Enter));
        assert!(matches!(
            &app.modal,
            Some(Modal::AddProject(form)) if form.path == format!("{}/alpine", root.display())
                && form.suggestions.is_empty()
        ));
    }

    #[test]
    fn vm_screen_u_opens_the_update_check_modal() {
        let (_dir, mut app) = test_app();
        let project = app.config.projects_root.join("demo");
        std::fs::create_dir_all(&project).unwrap();
        hegn_config::vm::VmStore::new(&app.config)
            .save(&hegn_config::vm::VmConfig {
                name: "demo".into(),
                ..hegn_config::vm::VmConfig::default()
            })
            .unwrap();
        let vm = fake_vm(&app, "demo", project);
        install_vms(&mut app, vec![vm]);
        app.open_vm_screen("demo".into());

        let effects = app.handle_key(key(KeyCode::Char('u')));
        assert!(
            matches!(effects.as_slice(), [Effect::CheckUpdates { vm }] if vm == "demo"),
            "{effects:?}"
        );
        assert!(matches!(
            &app.modal,
            Some(Modal::Updates(modal)) if modal.checking && !modal.loaded
        ));
    }

    #[test]
    fn update_modal_keys_navigate_toggle_and_close() {
        let (_dir, mut app) = test_app();
        let vm_cfg = hegn_config::vm::VmConfig {
            name: "demo".into(),
            ..hegn_config::vm::VmConfig::default()
        };
        hegn_config::vm::VmStore::new(&app.config)
            .save(&vm_cfg)
            .unwrap();
        let state = hegn_agent::update::UpdateState {
            fingerprint: Some("sha256:keys".into()),
            checked_at: Some(chrono::Utc::now()),
            ..hegn_agent::update::UpdateState::default()
        };
        hegn_vm::manager::update_state::save(&app.config, &vm_cfg, &state).unwrap();
        app.refresh_update_states();
        app.modal = Some(Modal::Updates(UpdateModalState::from_state(
            "demo", &state, false,
        )));

        app.handle_key(key(KeyCode::Down));
        app.handle_key(key(KeyCode::Char(' ')));
        app.handle_key(key(KeyCode::Up));
        app.handle_key(key(KeyCode::Enter));
        app.handle_key(key(KeyCode::Char('m')));
        let Some(Modal::Updates(modal)) = &app.modal else {
            panic!("expected update modal");
        };
        assert_eq!(modal.cursor, 0);
        assert!(modal.include_harness);
        assert!(modal.include_packages);
        assert!(modal.allow_major);

        let effects = app.handle_key(key(KeyCode::Esc));
        assert!(effects.is_empty());
        assert!(app.modal.is_none());
        let loaded = hegn_vm::manager::update_state::load(&app.config, &vm_cfg).unwrap();
        assert_eq!(loaded.prompted_fingerprint.as_deref(), Some("sha256:keys"));
    }

    #[test]
    fn update_modal_apply_key_emits_effect_and_marks_busy() {
        let (_dir, mut app) = test_app();
        let mut modal = UpdateModalState::from_state(
            "demo",
            &hegn_agent::update::UpdateState::default(),
            false,
        );
        modal.include_harness = true;
        app.modal = Some(Modal::Updates(modal));

        let effects = app.handle_key(key(KeyCode::Char('a')));
        assert!(
            matches!(
                effects.as_slice(),
                [Effect::ApplyUpdates { vm, selection, .. }]
                    if vm == "demo"
                        && selection.as_slice() == [hegn_agent::update::UpdateCategory::Harness]
            ),
            "{effects:?}"
        );
        assert!(app.update_busy.contains("demo"));
        assert!(matches!(&app.modal, Some(Modal::Updates(modal)) if modal.busy));
    }

    #[test]
    fn dashboard_f_opens_the_project_vm_with_the_project_guest_path() {
        let (_dir, mut app) = test_app();
        project_with_vm(&mut app);
        app.vms[0].state = "running".into();
        app.screen = Screen::Dashboard;
        app.focus = Focus::Projects;

        let effects = app.handle_key(key(KeyCode::Char('F')));
        assert!(
            matches!(
                effects.as_slice(),
                [Effect::OpenVmFileManager { vm, guest_path }]
                    if vm == "rust" && guest_path.as_deref() == Some("/projects/demo")
            ),
            "{effects:?}"
        );
    }

    #[test]
    fn dashboard_vm_pane_f_opens_the_selected_vm_at_projects() {
        let (_dir, mut app) = test_app();
        project_with_vm(&mut app);
        app.vms[0].state = "running".into();
        app.screen = Screen::Dashboard;
        app.focus = Focus::Vms;
        app.dashboard_vm_selected = 0;

        let effects = app.handle_key(key(KeyCode::Char('F')));
        assert!(
            matches!(
                effects.as_slice(),
                [Effect::OpenVmFileManager { vm, guest_path }]
                    if vm == "rust" && guest_path.is_none()
            ),
            "{effects:?}"
        );
    }

    #[test]
    fn project_screen_f_opens_the_active_project_guest_path() {
        let (_dir, mut app) = test_app();
        let project = project_with_vm(&mut app);
        app.vms[0].state = "running".into();
        app.screen = Screen::Project;
        app.open_project = Some(project);
        app.focus = Focus::Vm;

        let effects = app.handle_key(key(KeyCode::Char('F')));
        assert!(
            matches!(
                effects.as_slice(),
                [Effect::OpenVmFileManager { vm, guest_path }]
                    if vm == "rust" && guest_path.as_deref() == Some("/projects/demo")
            ),
            "{effects:?}"
        );
    }

    #[test]
    fn vm_screen_f_opens_the_open_vm_at_projects() {
        let (_dir, mut app) = test_app();
        project_with_vm(&mut app);
        app.vms[0].state = "running".into();
        app.open_vm_screen("rust".into());

        let effects = app.handle_key(key(KeyCode::Char('F')));
        assert!(
            matches!(
                effects.as_slice(),
                [Effect::OpenVmFileManager { vm, guest_path }]
                    if vm == "rust" && guest_path.is_none()
            ),
            "{effects:?}"
        );
    }

    #[test]
    fn f_warns_and_emits_nothing_when_the_target_vm_is_stopped() {
        let (_dir, mut app) = test_app();
        project_with_vm(&mut app);
        app.screen = Screen::Dashboard;
        app.focus = Focus::Projects;

        let effects = app.handle_key(key(KeyCode::Char('F')));
        assert!(effects.is_empty(), "{effects:?}");
        let toast = app.toast.as_ref().expect("expected a warning toast");
        assert_eq!(toast.level, ToastLevel::Warn);
        assert_eq!(toast.text, "VM 'rust' is not running — start it first");
    }

    #[test]
    fn f_warns_when_the_project_is_unassigned() {
        let (_dir, mut app) = test_app();
        app.set_projects(vec![fake_project("demo")]);
        app.focus = Focus::Projects;

        let effects = app.handle_key(key(KeyCode::Char('F')));
        assert!(effects.is_empty(), "{effects:?}");
        let toast = app.toast.as_ref().expect("expected a warning toast");
        assert_eq!(toast.level, ToastLevel::Warn);
        assert!(toast.text.contains("unassigned"), "{}", toast.text);
    }

    #[test]
    fn palette_file_manager_action_matches_the_f_key() {
        let (_dir, mut app) = test_app();
        project_with_vm(&mut app);
        app.vms[0].state = "running".into();
        app.screen = Screen::Dashboard;
        app.focus = Focus::Projects;

        let effects = app.handle_action(ActionId::OpenFileManager);
        assert!(
            matches!(
                effects.as_slice(),
                [Effect::OpenVmFileManager { vm, guest_path }]
                    if vm == "rust" && guest_path.as_deref() == Some("/projects/demo")
            ),
            "{effects:?}"
        );
    }

    #[test]
    fn update_modal_n_key_closes_and_resumes_pending_attach() {
        let (_dir, mut app) = test_app();
        let vm_cfg = hegn_config::vm::VmConfig {
            name: "demo".into(),
            ..hegn_config::vm::VmConfig::default()
        };
        hegn_config::vm::VmStore::new(&app.config)
            .save(&vm_cfg)
            .unwrap();
        let state = hegn_agent::update::UpdateState {
            fingerprint: Some("sha256:n".into()),
            ..hegn_agent::update::UpdateState::default()
        };
        app.modal = Some(Modal::Updates(UpdateModalState::from_state(
            "demo", &state, false,
        )));
        app.pending_update_attach = Some(PendingUpdateAttach {
            vm: "demo".into(),
            project: None,
            kind: PendingAttachKind::Attach,
        });

        let effects = app.handle_key(key(KeyCode::Char('n')));
        assert!(matches!(
            effects.as_slice(),
            [Effect::AttachVm { vm }] if vm == "demo"
        ));
        assert!(app.modal.is_none());
        assert!(app.pending_update_attach.is_none());
    }
}
