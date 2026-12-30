//! Footer and mouse action dispatch, including synthetic keys for the
//! clickable hints in modals.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use super::*;

impl App {
    /// Resolve the VM and guest directory for opening the file manager.
    ///
    /// Shared by the `F` key and the palette action: the dashboard VM pane and
    /// the VM screen open `/projects`; project contexts open the cached
    /// `/projects/<slug>` path (or its deterministic fallback). A stopped VM
    /// produces a warning toast instead of an effect.
    pub(super) fn open_file_manager(&mut self) -> Vec<Effect> {
        let (vm, guest_path) = match self.screen {
            Screen::Dashboard if self.focus == Focus::Vms => {
                let Some(vm) = self.selected_dashboard_vm() else {
                    self.toast("no VM selected", ToastLevel::Warn);
                    return Vec::new();
                };
                (vm.name.clone(), None)
            }
            Screen::Dashboard | Screen::Project => {
                let project = if self.screen == Screen::Dashboard {
                    self.selected_project().map(|project| project.path.clone())
                } else {
                    self.active_project().map(|project| project.path.clone())
                };
                let Some(project) = project else {
                    self.toast("no project selected", ToastLevel::Warn);
                    return Vec::new();
                };
                let Some(vm) = self.project_vm_name(&project).map(str::to_string) else {
                    self.toast(
                        "the project is unassigned — press a to pick a VM",
                        ToastLevel::Warn,
                    );
                    return Vec::new();
                };
                let guest_path = self.project_guest_path(&project).or_else(|| {
                    self.project_entry(&project).map(|entry| {
                        format!(
                            "{}/{}",
                            self.config.guest_projects_base.trim_end_matches('/'),
                            hegn_vm::manager::slugify(&entry.name)
                        )
                    })
                });
                (vm, guest_path)
            }
            Screen::Vm => {
                let Some(vm) = self.vm_open.clone() else {
                    self.toast("no VM selected", ToastLevel::Warn);
                    return Vec::new();
                };
                (vm, None)
            }
        };
        if !self.vm_is_running(&vm) {
            self.toast(
                format!("VM '{vm}' is not running — start it first"),
                ToastLevel::Warn,
            );
            return Vec::new();
        }
        vec![Effect::OpenVmFileManager { vm, guest_path }]
    }

    /// Feed a synthetic key to the fork form (used by clickable hints).
    pub(super) fn fork_key(&mut self, code: KeyCode) -> Vec<Effect> {
        if matches!(self.modal, Some(Modal::ForkWorkspace(_))) {
            self.handle_key(KeyEvent::new(code, KeyModifiers::NONE))
        } else {
            Vec::new()
        }
    }

    /// Feed a synthetic key to the assignment form.
    pub(super) fn assign_key(&mut self, code: KeyCode) -> Vec<Effect> {
        if matches!(self.modal, Some(Modal::AssignProject(_))) {
            self.handle_key(KeyEvent::new(code, KeyModifiers::NONE))
        } else {
            Vec::new()
        }
    }

    /// Dispatch a footer click or a direct action (mouse support).
    pub fn handle_action(&mut self, action: ActionId) -> Vec<Effect> {
        let effects = self.handle_action_inner(action);
        self.flush_pending_completions_prompt(&effects);
        effects
    }

    fn handle_action_inner(&mut self, action: ActionId) -> Vec<Effect> {
        match action {
            ActionId::Open => {
                if self.screen == Screen::Dashboard {
                    self.searching = false;
                }
                self.open_selected()
            }
            ActionId::Create => {
                self.open_add_project(AddTab::New);
                Vec::new()
            }
            ActionId::Import => {
                self.open_add_project(AddTab::Link);
                Vec::new()
            }
            ActionId::Confirm => match &self.modal {
                Some(Modal::Palette(_)) => self.run_palette_entry(),
                Some(Modal::Quit(_)) => {
                    self.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE))
                }
                Some(Modal::ForkWorkspace(_) | Modal::AssignProject(_)) => {
                    self.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE))
                }
                Some(
                    Modal::Confirm(_)
                    | Modal::DeleteVm(_)
                    | Modal::DeleteProject(_)
                    | Modal::DetachProject(_),
                ) => self.handle_key(KeyEvent::new(KeyCode::Char('y'), KeyModifiers::NONE)),
                _ => Vec::new(),
            },
            ActionId::Cancel => {
                if matches!(
                    self.modal,
                    Some(
                        Modal::Confirm(_)
                            | Modal::DeleteVm(_)
                            | Modal::DeleteProject(_)
                            | Modal::DetachProject(_)
                            | Modal::ForkWorkspace(_)
                            | Modal::AssignProject(_)
                            | Modal::ProjectConfig(_)
                            | Modal::AddProject(_)
                            | Modal::Quit(_)
                            | Modal::Updates(_)
                    )
                ) || matches!(self.modal, Some(Modal::ShellDotfile(_)))
                {
                    self.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE))
                } else {
                    Vec::new()
                }
            }
            ActionId::NextField => {
                if let Some(Modal::AssignProject(mut form)) = self.modal.take() {
                    form.cycle(1);
                    self.modal = Some(Modal::AssignProject(form));
                    Vec::new()
                } else if matches!(
                    self.modal,
                    Some(Modal::AddProject(_) | Modal::CreateVm(_) | Modal::ForkWorkspace(_))
                ) {
                    self.handle_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE))
                } else {
                    Vec::new()
                }
            }
            ActionId::SubmitAdd => match self.modal.take() {
                Some(Modal::AddProject(form)) => self.submit_add_project(form),
                Some(other) => {
                    self.modal = Some(other);
                    Vec::new()
                }
                None => Vec::new(),
            },
            ActionId::AddTabNew => {
                if let Some(Modal::AddProject(form)) = self.modal.as_mut() {
                    form.set_tab(AddTab::New);
                }
                Vec::new()
            }
            ActionId::AddTabLink => {
                if let Some(Modal::AddProject(form)) = self.modal.as_mut() {
                    form.set_tab(AddTab::Link);
                }
                Vec::new()
            }
            ActionId::AddTabClone => {
                if let Some(Modal::AddProject(form)) = self.modal.as_mut() {
                    form.set_tab(AddTab::Clone);
                }
                Vec::new()
            }
            ActionId::CloneDelete => {
                if let Some(Modal::CloneReport(modal)) = self.modal.take() {
                    self.handle_clone_report_key(
                        KeyEvent::new(KeyCode::Char('d'), KeyModifiers::NONE),
                        modal,
                    )
                } else {
                    Vec::new()
                }
            }
            ActionId::CloneKeep => {
                if let Some(Modal::CloneReport(modal)) = self.modal.take() {
                    self.handle_clone_report_key(
                        KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
                        modal,
                    )
                } else {
                    Vec::new()
                }
            }
            ActionId::CompletePath => {
                if let Some(Modal::AddProject(mut form)) = self.modal.take() {
                    if form.focus == AddFocus::Path {
                        self.complete_add_path(&mut form);
                    }
                    self.modal = Some(Modal::AddProject(form));
                }
                Vec::new()
            }
            ActionId::Zoxide => {
                if let Some(Modal::AddProject(mut form)) = self.modal.take() {
                    if form.focus == AddFocus::Path {
                        self.toggle_zoxide(&mut form);
                    }
                    self.modal = Some(Modal::AddProject(form));
                }
                Vec::new()
            }
            ActionId::SubmitVm => match self.modal.take() {
                Some(Modal::CreateVm(form)) => self.submit_create_vm(form),
                Some(other) => {
                    self.modal = Some(other);
                    Vec::new()
                }
                None => Vec::new(),
            },
            ActionId::SubmitAssign => self.assign_key(KeyCode::Enter),
            ActionId::SubmitFork => self.fork_key(KeyCode::Enter),
            ActionId::Edit => self.effect_for_selected(Effect::OpenEditor),
            ActionId::Lazygit => self.effect_for_selected(Effect::OpenLazygit),
            ActionId::OpenFileManager => self.open_file_manager(),
            ActionId::Refresh => vec![Effect::RefreshProjects, Effect::RefreshVms],
            ActionId::Doctor => {
                self.modal = Some(Modal::Doctor(DoctorModal::new(
                    hegn_diagnostics::doctor::run(&self.config),
                )));
                Vec::new()
            }
            ActionId::DoctorSetup => {
                if matches!(self.modal, Some(Modal::Doctor(_))) {
                    self.open_setup_confirmation()
                } else {
                    Vec::new()
                }
            }
            ActionId::DownloadImages => match self.modal.take() {
                Some(Modal::Doctor(mut modal)) if modal.report.can_download() => {
                    modal.downloading = true;
                    self.modal = Some(Modal::Doctor(modal));
                    vec![Effect::DownloadImages]
                }
                Some(other) => {
                    self.modal = Some(other);
                    Vec::new()
                }
                None => vec![Effect::DownloadImages],
            },
            ActionId::Help => {
                self.modal = Some(Modal::Help(HelpState::default()));
                Vec::new()
            }
            ActionId::HelpSearch => {
                if let Some(Modal::Help(help)) = self.modal.as_mut() {
                    help.searching = true;
                }
                Vec::new()
            }
            ActionId::HelpSearchStop => {
                if let Some(Modal::Help(help)) = self.modal.as_mut() {
                    help.searching = false;
                }
                Vec::new()
            }
            ActionId::Quit => self.request_quit(),
            ActionId::QuitLeave => {
                if matches!(self.modal, Some(Modal::Quit(_))) {
                    self.handle_key(KeyEvent::new(KeyCode::Char('n'), KeyModifiers::NONE))
                } else {
                    Vec::new()
                }
            }
            ActionId::ToggleRemember => {
                if matches!(self.modal, Some(Modal::Quit(_))) {
                    self.handle_key(KeyEvent::new(KeyCode::Char(' '), KeyModifiers::NONE))
                } else {
                    Vec::new()
                }
            }
            ActionId::Back => {
                if self.screen == Screen::Vm {
                    self.leave_vm();
                } else {
                    self.leave_project();
                }
                Vec::new()
            }
            ActionId::ToggleRaw => self.attach_active_vm_ssh(),
            ActionId::InsertMode => {
                if self.screen == Screen::Project {
                    let effects = self.open_terminal();
                    self.project_view = ProjectView::Split;
                    self.terminal_focus = true;
                    self.terminal_mode = TerminalMode::Insert;
                    self.toast("insert mode — Esc returns to normal", ToastLevel::Info);
                    effects
                } else {
                    Vec::new()
                }
            }
            ActionId::NormalMode => {
                if self.screen == Screen::Project {
                    self.terminal_mode = TerminalMode::Normal;
                    self.toast("normal mode — press i or a to type", ToastLevel::Info);
                }
                Vec::new()
            }
            ActionId::Launch => self.request_launch(None),
            ActionId::ScrollUp => {
                if self.screen == Screen::Project {
                    self.scroll = self.scroll.saturating_add(5).min(self.terminal.len());
                }
                Vec::new()
            }
            ActionId::Restore => self.confirm_restore_snapshot(),
            ActionId::DeleteSnapshot => self.confirm_delete_snapshot(),
            ActionId::FocusVm => {
                if self.screen == Screen::Vm {
                    self.focus = Focus::Projects;
                    self.refresh_vms();
                    Vec::new()
                } else {
                    self.open_selected_projects_vm()
                }
            }
            ActionId::StartVm | ActionId::Shell => self.attach_active_vm_ssh(),
            ActionId::StopVm => self.stop_selected_vm(),
            ActionId::ApplyVm => self.apply_selected_vm(),
            ActionId::DeleteVm => self.confirm_delete_vm(),
            ActionId::AssignProject => match self.screen {
                Screen::Vm => self.assign_project_to_open_vm_action(),
                Screen::Project => {
                    let Some(project) = self
                        .active_project()
                        .map(|project| project.path.clone())
                        .or_else(|| self.selected_project().map(|p| p.path.clone()))
                    else {
                        return Vec::new();
                    };
                    self.open_assign_form(project, None)
                }
                Screen::Dashboard => {
                    let Some(project) = self.selected_project().map(|p| p.path.clone()) else {
                        return Vec::new();
                    };
                    self.open_assign_form(project, None)
                }
            },
            ActionId::DetachProject => {
                if self.screen == Screen::Vm {
                    self.detach_selected_member()
                } else {
                    self.confirm_detach_project()
                }
            }
            ActionId::ForkWorkspace => {
                if self.screen == Screen::Vm {
                    self.fork_selected_member()
                } else {
                    self.open_fork_workspace()
                }
            }
            ActionId::SetPrimary => {
                self.set_selected_primary();
                Vec::new()
            }
            ActionId::NewVm => {
                self.open_create_vm_form();
                Vec::new()
            }
            ActionId::DeleteProject => self.confirm_delete_project(),
            ActionId::DeleteProjectFiles => {
                if matches!(self.modal, Some(Modal::DeleteProject(_))) {
                    self.handle_key(KeyEvent::new(KeyCode::Char('f'), KeyModifiers::NONE))
                } else {
                    Vec::new()
                }
            }
            ActionId::VmConfig => self.open_vm_config(),
            ActionId::GlobalConfig => self.open_global_config(),
            ActionId::ProjectConfig => self.open_project_config(),
            ActionId::ProjectConfigSave => match self.modal.take() {
                Some(Modal::ProjectConfig(form)) => self.save_project_config(form),
                other => {
                    self.modal = other;
                    Vec::new()
                }
            },
            ActionId::ProjectConfigLaunch => match self.modal.take() {
                Some(Modal::ProjectConfig(form)) => self.launch_project_config(form),
                other => {
                    self.modal = other;
                    Vec::new()
                }
            },
            ActionId::KeepFiles => {
                self.handle_key(KeyEvent::new(KeyCode::Char('n'), KeyModifiers::NONE))
            }
            ActionId::EditConfig => match self.modal.take() {
                Some(Modal::Config(mut form)) => {
                    if form.is_editing() {
                        form.error = Some("apply or cancel the current edit first".into());
                        self.modal = Some(Modal::Config(form));
                        Vec::new()
                    } else if form.dirty() {
                        form.error = Some("save or revert before editing the raw file".into());
                        self.modal = Some(Modal::Config(form));
                        Vec::new()
                    } else {
                        vec![Effect::OpenEditor(form.path)]
                    }
                }
                Some(other) => {
                    self.modal = Some(other);
                    Vec::new()
                }
                None => Vec::new(),
            },
            ActionId::SaveConfig => match self.modal.take() {
                Some(Modal::Config(form)) => self.save_config_form(form),
                Some(other) => {
                    self.modal = Some(other);
                    Vec::new()
                }
                None => Vec::new(),
            },
            ActionId::ReloadConfig => match self.modal.take() {
                Some(Modal::Config(form)) => self.revert_config_form(form),
                Some(other) => {
                    self.modal = Some(other);
                    Vec::new()
                }
                None => Vec::new(),
            },
            ActionId::NewSnapshot => {
                self.toast(
                    "create snapshots with: hegn snapshot create",
                    ToastLevel::Info,
                );
                Vec::new()
            }
            ActionId::Allow => {
                if self.modal.is_some() {
                    self.handle_key(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::NONE))
                } else {
                    Vec::new()
                }
            }
            ActionId::Checkpoint => {
                if self.modal.is_some() {
                    self.handle_key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::NONE))
                } else {
                    Vec::new()
                }
            }
            ActionId::Deny => {
                if self.modal.is_some() {
                    self.handle_key(KeyEvent::new(KeyCode::Char('d'), KeyModifiers::NONE))
                } else {
                    Vec::new()
                }
            }
            ActionId::ToggleForkMode => self.fork_key(KeyCode::Tab),
            ActionId::ToggleReadOnly => self.assign_key(KeyCode::Char('r')),
            ActionId::Close => {
                self.scroll_hover = false;
                self.scroll_dragging = false;
                if matches!(self.modal, Some(Modal::Updates(_))) {
                    self.close_update_modal()
                } else if matches!(self.modal, Some(Modal::ShellDotfile(_))) {
                    // Closing the dotfile prompt means the default answer: skip.
                    self.handle_action(ActionId::ShellDotfileSkip)
                } else {
                    self.modal = None;
                    Vec::new()
                }
            }
            ActionId::Pane1 => {
                self.focus_pane(1);
                Vec::new()
            }
            ActionId::Pane2 => {
                self.focus_pane(2);
                Vec::new()
            }
            ActionId::Pane3 => {
                self.focus_pane(3);
                Vec::new()
            }
            ActionId::Pane4 => {
                self.focus_pane(4);
                Vec::new()
            }
            ActionId::Palette => {
                self.open_palette();
                Vec::new()
            }
            ActionId::Filter => {
                if self.screen == Screen::Dashboard {
                    self.focus = Focus::Projects;
                    self.searching = true;
                }
                Vec::new()
            }
            ActionId::FilterStop => {
                if self.screen == Screen::Dashboard {
                    self.searching = false;
                }
                Vec::new()
            }
            ActionId::OpenCloneProject => {
                self.open_add_project(AddTab::Clone);
                Vec::new()
            }
            ActionId::GitCheckpoint => self.git_checkpoint(),
            ActionId::CheckUpdates => self.check_updates_action(),
            ActionId::ApplyUpdates => self.open_apply_updates_action(),
            ActionId::UpdateStatus => self.open_update_status_action(),
            ActionId::UpdateModalUp => {
                if let Some(Modal::Updates(state)) = self.modal.as_mut() {
                    state.move_cursor(-1);
                }
                Vec::new()
            }
            ActionId::UpdateModalDown => {
                if let Some(Modal::Updates(state)) = self.modal.as_mut() {
                    state.move_cursor(1);
                }
                Vec::new()
            }
            ActionId::UpdateModalToggle => {
                if let Some(Modal::Updates(state)) = self.modal.as_mut()
                    && !state.busy
                {
                    let row = state.cursor;
                    state.toggle(row);
                }
                Vec::new()
            }
            ActionId::UpdateModalToggleMajor => {
                if let Some(Modal::Updates(state)) = self.modal.as_mut()
                    && !state.busy
                {
                    state.toggle(UpdateModalState::ROW_MAJOR);
                }
                Vec::new()
            }
            ActionId::UpdateModalApply => {
                let Some(Modal::Updates(state)) = self.modal.as_mut() else {
                    return Vec::new();
                };
                if state.busy {
                    return Vec::new();
                }
                let selection = state.selected_categories();
                if selection.is_empty() {
                    state.error = Some("select at least one update category".to_string());
                    return Vec::new();
                }
                let vm = state.vm.clone();
                let package_scope = state.package_scope();
                let allow_major = state.allow_major;
                state.busy = true;
                state.checking = false;
                state.error = None;
                self.update_busy.insert(vm.clone());
                vec![Effect::ApplyUpdates {
                    vm,
                    selection,
                    package_scope,
                    allow_major,
                }]
            }
            ActionId::UpdateModalClose => {
                self.scroll_hover = false;
                self.scroll_dragging = false;
                if matches!(self.modal, Some(Modal::Updates(_))) {
                    self.close_update_modal()
                } else {
                    Vec::new()
                }
            }
            ActionId::UpdateModalRetry => {
                if let Some(Modal::Updates(state)) = self.modal.as_mut()
                    && !state.busy
                    && !state.checking
                {
                    let vm = state.vm.clone();
                    state.checking = true;
                    state.loaded = false;
                    state.error = None;
                    state.note = None;
                    vec![Effect::CheckUpdates { vm }]
                } else {
                    Vec::new()
                }
            }
            ActionId::ShellDotfileApply => match self.modal.take() {
                Some(Modal::ShellDotfile(modal)) => self.apply_shell_dotfile(modal),
                Some(other) => {
                    self.modal = Some(other);
                    Vec::new()
                }
                None => Vec::new(),
            },
            ActionId::ShellDotfileSkip => match self.modal.take() {
                Some(Modal::ShellDotfile(modal)) => self.skip_shell_dotfile(modal),
                Some(other) => {
                    self.modal = Some(other);
                    Vec::new()
                }
                None => Vec::new(),
            },
        }
    }

    /// Focus the numbered pane/section of the current screen.
    pub(super) fn focus_pane(&mut self, number: u8) {
        match self.screen {
            Screen::Dashboard => {
                self.focus = match number {
                    1 => Focus::Projects,
                    2 => Focus::Vms,
                    3 => Focus::Details,
                    _ => Focus::Preview,
                };
            }
            Screen::Project => {
                let section = match number {
                    1 => ProjectSection::Vm,
                    2 => ProjectSection::Snapshots,
                    3 => ProjectSection::Health,
                    _ => ProjectSection::Git,
                };
                self.focus = section.focus();
                self.project_view = ProjectView::Split;
                self.terminal_focus = false;
            }
            Screen::Vm => {
                let section = match number {
                    1 => VmSection::Projects,
                    2 => VmSection::Snapshots,
                    3 => VmSection::Tools,
                    _ => VmSection::Health,
                };
                self.focus = section.focus();
            }
        }
    }

    pub(super) fn open_palette(&mut self) {
        self.modal = Some(Modal::Palette(PaletteState::default()));
    }

    /// Run the entry under the palette cursor and close the palette.
    pub(super) fn run_palette_entry(&mut self) -> Vec<Effect> {
        let Some(Modal::Palette(state)) = self.modal.take() else {
            return Vec::new();
        };
        let actions = state.actions();
        let Some(entry) = actions.get(state.cursor).copied() else {
            self.modal = Some(Modal::Palette(state));
            return Vec::new();
        };
        self.handle_action(entry.action)
    }

    pub(super) fn git_checkpoint(&mut self) -> Vec<Effect> {
        let path = self
            .open_project
            .clone()
            .or_else(|| self.selected_project().map(|project| project.path.clone()));
        let Some(path) = path else {
            self.toast("no project selected", ToastLevel::Warn);
            return Vec::new();
        };
        match hegn_project::create_checkpoint(&path, "manual") {
            Ok(branch) => {
                self.toast(format!("checkpoint {branch}"), ToastLevel::Info);
                self.refresh_project_git(&path);
            }
            Err(err) => self.toast(format!("checkpoint failed: {err}"), ToastLevel::Error),
        }
        Vec::new()
    }

    fn refresh_project_git(&mut self, path: &std::path::Path) {
        if let Some(project) = self
            .projects
            .iter_mut()
            .find(|project| project.path == path)
        {
            project.git = hegn_project::read_git_summary(path);
        }
    }
}

/// Helper exposed for the footer action; the modal form is owned by the state
/// machine, so this keeps the dispatch in one place.
impl App {
    pub(super) fn assign_project_to_open_vm_action(&mut self) -> Vec<Effect> {
        let Some(vm) = self.vm_open.clone() else {
            return Vec::new();
        };
        let candidates = self.unassigned_project_candidates();
        if candidates.is_empty() {
            self.toast("no unassigned projects", ToastLevel::Warn);
            return Vec::new();
        }
        self.modal = Some(Modal::AssignProject(AssignProjectForm::for_vm(
            vm, candidates,
        )));
        Vec::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::test_support::*;

    #[test]
    fn footer_confirm_action_deletes_instead_of_opening_project() {
        let (_dir, mut app) = test_app();
        let paths = SnapshotStore::new(&app.config.snapshots_dir)
            .prepare("old")
            .unwrap();
        SnapshotStore::new(&app.config.snapshots_dir)
            .save_meta(&SnapshotMeta {
                name: "old".into(),
                created_at: chrono::Utc::now(),
                vm_state: "Paused".into(),
                dir: paths.dir,
                vm: None,
                project: None,
                size_bytes: 0,
                note: None,
                ..SnapshotMeta::default()
            })
            .unwrap();
        app.refresh_snapshots();
        app.focus = Focus::Snapshots;
        app.handle_key(key(KeyCode::Char('d')));
        assert!(matches!(app.modal, Some(Modal::Confirm(_))));
        app.handle_action(ActionId::Confirm);
        assert!(app.modal.is_none());
        assert!(app.snapshots.is_empty());
        assert!(!app.config.snapshots_dir.join("old").exists());
    }

    #[test]
    fn footer_add_action_submits_without_discarding_input() {
        let (_dir, mut app) = test_app();
        app.handle_key(key(KeyCode::Char('c')));
        for c in "from-footer".chars() {
            app.handle_key(key(KeyCode::Char(c)));
        }
        app.handle_action(ActionId::SubmitAdd);
        assert!(app.modal.is_none(), "{:?}", app.modal);
        assert!(app.config.projects_root.join("from-footer").is_dir());
    }

    #[test]
    fn terminal_scroll_footer_action_scrolls_instead_of_opening() {
        let (_dir, mut app) = test_app();
        app.screen = Screen::Project;
        app.terminal.push_bytes(b"one\ntwo\n");
        app.handle_action(ActionId::ScrollUp);
        assert!(app.scroll > 0);
        assert_eq!(app.screen, Screen::Project);
    }

    #[test]
    fn footer_help_action_opens_modal() {
        let (_dir, mut app) = test_app();
        app.handle_action(ActionId::Help);
        assert!(matches!(app.modal, Some(Modal::Help(_))));
        app.handle_action(ActionId::HelpSearch);
        assert!(matches!(&app.modal, Some(Modal::Help(help)) if help.searching));
        app.handle_key(key(KeyCode::Esc));
        assert!(matches!(&app.modal, Some(Modal::Help(help)) if !help.searching));
        app.handle_key(key(KeyCode::Esc));
        assert!(app.modal.is_none());
    }

    #[test]
    fn fork_hint_actions_drive_the_form() {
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
        app.open_project = Some(project);
        app.handle_action(ActionId::ForkWorkspace);
        assert!(matches!(app.modal, Some(Modal::ForkWorkspace(_))));
        app.handle_action(ActionId::ToggleForkMode);
        match &app.modal {
            Some(Modal::ForkWorkspace(form)) => assert_eq!(form.mode_label(), "worktree"),
            other => panic!("expected fork modal, got {other:?}"),
        }
    }

    #[test]
    fn assign_choose_hint_cycles_the_candidate_list() {
        let (_dir, mut app) = test_app();
        app.modal = Some(Modal::AssignProject(AssignProjectForm::for_project(
            "demo",
            vec!["rust".into(), "go".into()],
        )));
        app.handle_action(ActionId::NextField);
        let Some(Modal::AssignProject(form)) = &app.modal else {
            panic!("the assign modal stays open");
        };
        assert_eq!(form.cursor, 1);
    }

    #[test]
    fn vm_footer_actions_attach_stop_and_apply() {
        let (_dir, mut app) = test_app();
        app.vms = vec![fake_vm(&app, "rust", app.config.projects_root.join("demo"))];
        app.open_vm_screen("rust".into());

        assert!(matches!(
            app.handle_action(ActionId::StartVm).as_slice(),
            [Effect::AttachSsh { vm, .. }] if vm == "rust"
        ));
        assert!(matches!(
            app.handle_action(ActionId::StopVm).as_slice(),
            [Effect::StopVm { vm }] if vm == "rust"
        ));
        assert!(matches!(
            app.handle_action(ActionId::ApplyVm).as_slice(),
            [Effect::ApplyVm { vm }] if vm == "rust"
        ));
    }
}
