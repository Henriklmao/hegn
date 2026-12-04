//! Quit handling: resolve the target VM's `quit_action`, show the prompt when
//! it asks, persist a remembered choice and defer the exit until a snapshot
//! stop finishes.

use crossterm::event::{KeyCode, KeyEvent};

use crate::config::QuitAction;
use crate::vm::config::VmStore;

use super::util::rect_contains;
use super::*;

impl App {
    /// Target VM for the quit action.
    ///
    /// Precedence is explicit: the attached console, then the open VM screen,
    /// then the row selected in the dashboard's VM pane. A target outside that
    /// order is never used, so the prompt cannot act on an arbitrary VM.
    pub fn quit_target_name(&self) -> Option<String> {
        self.attached_vm
            .clone()
            .or_else(|| self.vm_open.clone())
            .or_else(|| self.selected_dashboard_vm().map(|vm| vm.name.clone()))
    }

    /// Whether the target VM is running.
    ///
    /// The registry summary is authoritative, but an attached console proves
    /// the VM was alive even when the cached summary has not caught up.
    pub fn quit_target_is_running(&self) -> bool {
        let Some(name) = self.quit_target_name() else {
            return false;
        };
        let summary_running = self
            .vms
            .iter()
            .find(|vm| vm.name == name)
            .is_some_and(|vm| vm.state == "running");
        summary_running
            || (self.attached_vm.as_deref() == Some(name.as_str())
                && self.vm.state == VmUiState::Running)
    }

    /// Handle a request to quit the TUI.
    ///
    /// Without a running target this keeps the old behaviour and exits at once.
    /// Otherwise the VM's own `quit_action` decides between leaving, stopping
    /// with a snapshot and opening the prompt.
    pub(super) fn request_quit(&mut self) -> Vec<Effect> {
        if let Some(vm) = self.pending_quit.clone() {
            self.toast(
                format!("VM {vm} is already stopping before quitting…"),
                ToastLevel::Info,
            );
            return Vec::new();
        }
        let Some(vm) = self.quit_target_name() else {
            return self.quit_now();
        };
        if !self.quit_target_is_running() {
            return self.quit_now();
        }
        let action = match VmStore::new(&self.config).load(&vm) {
            Ok(config) => config.quit_action,
            Err(err) => {
                self.show_error(
                    "Quit check failed",
                    format!("Could not read the config for VM '{vm}': {err:#}"),
                );
                return Vec::new();
            }
        };
        match action {
            QuitAction::Leave => self.quit_now(),
            QuitAction::Suspend => self.begin_snapshot_quit(vm),
            QuitAction::Ask => {
                self.modal = Some(Modal::Quit(QuitPrompt::new(vm)));
                Vec::new()
            }
        }
    }

    fn quit_now(&mut self) -> Vec<Effect> {
        self.should_quit = true;
        vec![Effect::Quit]
    }

    /// Queue `Effect::SuspendVm` and remember that the TUI may only exit when
    /// the matching `ScanMessage::VmStopped` arrives.
    fn begin_snapshot_quit(&mut self, vm: String) -> Vec<Effect> {
        self.pending_quit = Some(vm.clone());
        self.toast(
            format!("suspending VM {vm} with a snapshot before quitting…"),
            ToastLevel::Info,
        );
        vec![Effect::SuspendVm { vm }]
    }

    /// Clear the pending quit when a stop for `vm` completes or fails.
    pub(crate) fn take_pending_quit(&mut self, vm: &str) -> bool {
        if self.pending_quit.as_deref() == Some(vm) {
            self.pending_quit = None;
            true
        } else {
            false
        }
    }

    pub(super) fn handle_quit_prompt_key(
        &mut self,
        key: KeyEvent,
        mut prompt: QuitPrompt,
    ) -> Vec<Effect> {
        match key.code {
            KeyCode::Esc | KeyCode::Char('q') => Vec::new(),
            KeyCode::Up | KeyCode::Char('k') => {
                prompt.choice = QuitChoice::LeaveRunning;
                self.modal = Some(Modal::Quit(prompt));
                Vec::new()
            }
            KeyCode::Down | KeyCode::Char('j') => {
                prompt.choice = QuitChoice::StopWithSnapshot;
                self.modal = Some(Modal::Quit(prompt));
                Vec::new()
            }
            KeyCode::Char(' ') => {
                prompt.toggle_remember();
                self.modal = Some(Modal::Quit(prompt));
                Vec::new()
            }
            KeyCode::Enter => self.confirm_quit_prompt(prompt),
            KeyCode::Char('n') | KeyCode::Char('l') => {
                prompt.choice = QuitChoice::LeaveRunning;
                self.confirm_quit_prompt(prompt)
            }
            KeyCode::Char('s') => {
                prompt.choice = QuitChoice::StopWithSnapshot;
                self.confirm_quit_prompt(prompt)
            }
            _ => {
                self.modal = Some(Modal::Quit(prompt));
                Vec::new()
            }
        }
    }

    /// Apply the highlighted choice. Persistence happens first so a failed
    /// save keeps the modal closed but the TUI open, with the error visible.
    fn confirm_quit_prompt(&mut self, prompt: QuitPrompt) -> Vec<Effect> {
        let action = match prompt.choice {
            QuitChoice::LeaveRunning => QuitAction::Leave,
            QuitChoice::StopWithSnapshot => QuitAction::Suspend,
        };
        if prompt.remember && !self.persist_quit_action(&prompt.vm, action) {
            return Vec::new();
        }
        match prompt.choice {
            QuitChoice::LeaveRunning => self.quit_now(),
            QuitChoice::StopWithSnapshot => self.begin_snapshot_quit(prompt.vm),
        }
    }

    /// Write the remembered action into the target VM's own `vm.toml`.
    ///
    /// The global `config.toml` is deliberately untouched: the checkbox is a
    /// per-VM choice.
    fn persist_quit_action(&mut self, vm: &str, action: QuitAction) -> bool {
        let store = VmStore::new(&self.config);
        let result = store.load(vm).and_then(|mut config| {
            config.quit_action = action;
            store.save(&config)
        });
        match result {
            Ok(()) => {
                self.toast(
                    format!("remembered quit action for VM {vm}: {}", action.as_str()),
                    ToastLevel::Info,
                );
                true
            }
            Err(err) => {
                self.show_error(
                    "Could not save quit action",
                    format!(
                        "Failed to remember the quit action for VM '{vm}': {err:#}. \
                         The TUI stays open so you can retry."
                    ),
                );
                false
            }
        }
    }

    /// Click an action row or the "Remember for this VM" checkbox.
    ///
    /// A single click selects (or toggles the checkbox); a double click on an
    /// action confirms it, mirroring the other modals.
    pub(super) fn click_quit(&mut self, pos: (u16, u16)) -> Vec<Effect> {
        let Some(Modal::Quit(mut prompt)) = self.modal.take() else {
            return Vec::new();
        };
        let Some(row) = self
            .modal_rows
            .iter()
            .find(|hit| rect_contains(hit.rect, pos))
            .copied()
        else {
            self.modal = Some(Modal::Quit(prompt));
            return Vec::new();
        };
        match row.index {
            0 => {
                prompt.choice = QuitChoice::LeaveRunning;
                if self.is_double_click("quit:leave".into()) {
                    return self.confirm_quit_prompt(prompt);
                }
            }
            1 => {
                prompt.choice = QuitChoice::StopWithSnapshot;
                if self.is_double_click("quit:stop".into()) {
                    return self.confirm_quit_prompt(prompt);
                }
            }
            _ => prompt.toggle_remember(),
        }
        self.modal = Some(Modal::Quit(prompt));
        Vec::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tui::app::test_support::*;
    use crate::vm::config::VmConfig;

    fn save_vm(app: &App, name: &str, action: QuitAction) {
        VmStore::new(&app.config)
            .save(&VmConfig {
                name: name.into(),
                quit_action: action,
                ..VmConfig::default()
            })
            .unwrap();
    }

    fn install_running(app: &mut App, names: &[&str]) {
        app.vms = names
            .iter()
            .map(|name| {
                let mut vm = fake_vm(app, name, app.config.projects_root.join("demo"));
                vm.state = "running".into();
                vm
            })
            .collect();
    }

    fn open_prompt(app: &mut App, vm: &str) {
        save_vm(app, vm, QuitAction::Ask);
        install_running(app, &[vm]);
        app.attached_vm = Some(vm.into());
        assert!(app.request_quit().is_empty());
        assert!(matches!(&app.modal, Some(Modal::Quit(prompt)) if prompt.vm == vm));
    }

    #[test]
    fn quit_target_precedence_is_attached_open_then_dashboard() {
        let (_dir, mut app) = test_app();
        install_running(&mut app, &["alpha", "beta", "gamma"]);
        app.dashboard_vm_selected = 2;

        app.attached_vm = Some("alpha".into());
        app.vm_open = Some("beta".into());
        assert_eq!(app.quit_target_name().as_deref(), Some("alpha"));

        app.attached_vm = None;
        assert_eq!(app.quit_target_name().as_deref(), Some("beta"));

        app.vm_open = None;
        assert_eq!(app.quit_target_name().as_deref(), Some("gamma"));
    }

    #[test]
    fn quit_without_a_running_target_quits_immediately() {
        let (_dir, mut app) = test_app();
        let effects = app.handle_key(key(KeyCode::Char('q')));
        assert!(app.should_quit);
        assert!(matches!(effects.as_slice(), [Effect::Quit]));

        app.should_quit = false;
        app.vms = vec![fake_vm(&app, "rust", app.config.projects_root.join("demo"))];
        app.dashboard_vm_selected = 0;
        assert!(app.request_quit().iter().any(|e| matches!(e, Effect::Quit)));
        assert!(
            app.should_quit,
            "a stopped target keeps the old immediate quit"
        );
        assert!(app.modal.is_none());
    }

    #[test]
    fn leave_action_quits_immediately() {
        let (_dir, mut app) = test_app();
        save_vm(&app, "rust", QuitAction::Leave);
        install_running(&mut app, &["rust"]);
        app.attached_vm = Some("rust".into());

        let effects = app.request_quit();
        assert!(matches!(effects.as_slice(), [Effect::Quit]));
        assert!(app.should_quit);
        assert!(app.modal.is_none());
    }

    #[test]
    fn suspend_action_suspends_before_quitting() {
        let (_dir, mut app) = test_app();
        save_vm(&app, "rust", QuitAction::Suspend);
        install_running(&mut app, &["rust"]);
        app.attached_vm = Some("rust".into());

        let effects = app.request_quit();
        assert!(matches!(effects.as_slice(), [Effect::SuspendVm { vm }] if vm == "rust"));
        assert_eq!(app.pending_quit.as_deref(), Some("rust"));
        assert!(!app.should_quit, "the exit waits for VmStopped");
        assert!(
            app.request_quit().is_empty(),
            "a second quit must not spawn another suspend job"
        );
        assert!(app.take_pending_quit("rust"));
        assert!(app.pending_quit.is_none());
    }

    #[test]
    fn quit_with_snapshot_never_emits_a_plain_stop() {
        // The configured `suspend` action.
        let (_dir, mut app) = test_app();
        save_vm(&app, "rust", QuitAction::Suspend);
        install_running(&mut app, &["rust"]);
        app.attached_vm = Some("rust".into());
        let effects = app.request_quit();
        assert!(matches!(effects.as_slice(), [Effect::SuspendVm { .. }]));
        assert!(
            !effects.iter().any(|e| matches!(e, Effect::StopVm { .. })),
            "quit-with-snapshot must suspend so attach can restore the VM"
        );

        // The prompt's `s` shortcut.
        let (_dir, mut app) = test_app();
        open_prompt(&mut app, "rust");
        let effects = app.handle_key(key(KeyCode::Char('s')));
        assert!(matches!(effects.as_slice(), [Effect::SuspendVm { .. }]));
        assert!(!app.should_quit, "the exit waits for VmStopped");
    }

    #[test]
    fn ask_action_opens_the_prompt_and_escape_cancels() {
        let (_dir, mut app) = test_app();
        open_prompt(&mut app, "rust");
        let Some(Modal::Quit(prompt)) = &app.modal else {
            panic!("expected the quit prompt");
        };
        assert_eq!(prompt.choice, QuitChoice::LeaveRunning);
        assert!(!prompt.remember);
        assert!(!app.should_quit);

        app.handle_key(key(KeyCode::Esc));
        assert!(app.modal.is_none());
        assert!(!app.should_quit, "Esc keeps the TUI open");
        assert!(app.pending_quit.is_none());
    }

    #[test]
    fn prompt_keys_toggle_the_choice_and_checkbox() {
        let (_dir, mut app) = test_app();
        open_prompt(&mut app, "rust");

        app.handle_key(key(KeyCode::Down));
        app.handle_key(key(KeyCode::Char('j')));
        let Some(Modal::Quit(prompt)) = &app.modal else {
            panic!("expected the quit prompt");
        };
        assert_eq!(prompt.choice, QuitChoice::StopWithSnapshot);

        app.handle_key(key(KeyCode::Up));
        let Some(Modal::Quit(prompt)) = &app.modal else {
            panic!("expected the quit prompt");
        };
        assert_eq!(prompt.choice, QuitChoice::LeaveRunning);

        app.handle_key(key(KeyCode::Char(' ')));
        let Some(Modal::Quit(prompt)) = &app.modal else {
            panic!("expected the quit prompt");
        };
        assert!(prompt.remember);
        app.handle_key(key(KeyCode::Char(' ')));
        let Some(Modal::Quit(prompt)) = &app.modal else {
            panic!("expected the quit prompt");
        };
        assert!(!prompt.remember);
    }

    #[test]
    fn remember_leave_persists_to_the_vm_config() {
        let (_dir, mut app) = test_app();
        open_prompt(&mut app, "rust");
        app.handle_key(key(KeyCode::Char(' ')));
        let effects = app.handle_key(key(KeyCode::Enter));

        assert!(matches!(effects.as_slice(), [Effect::Quit]));
        assert!(app.should_quit);
        let saved = VmStore::new(&app.config).load("rust").unwrap();
        assert_eq!(saved.quit_action, QuitAction::Leave);
    }

    #[test]
    fn remember_suspend_persists_and_defers_the_quit() {
        let (_dir, mut app) = test_app();
        open_prompt(&mut app, "rust");
        app.handle_key(key(KeyCode::Char(' ')));
        app.handle_key(key(KeyCode::Char('j')));
        let effects = app.handle_key(key(KeyCode::Enter));

        assert!(matches!(effects.as_slice(), [Effect::SuspendVm { vm }] if vm == "rust"));
        assert!(!app.should_quit);
        assert_eq!(app.pending_quit.as_deref(), Some("rust"));
        let saved = VmStore::new(&app.config).load("rust").unwrap();
        assert_eq!(saved.quit_action, QuitAction::Suspend);
    }

    #[test]
    fn saving_the_remembered_action_failure_keeps_the_tui_open() {
        let (_dir, mut app) = test_app();
        open_prompt(&mut app, "rust");
        // Make the next load/save fail while the modal stays open.
        let path = VmStore::new(&app.config).config_path("rust").unwrap();
        std::fs::remove_file(&path).unwrap();
        std::fs::create_dir(&path).unwrap();

        app.handle_key(key(KeyCode::Char(' ')));
        let effects = app.handle_key(key(KeyCode::Enter));

        assert!(effects.is_empty());
        assert!(!app.should_quit);
        assert!(app.pending_quit.is_none());
        assert!(matches!(app.modal, Some(Modal::Error { .. })));
    }

    #[test]
    fn n_and_l_choose_leave_running_and_quit() {
        for code in [KeyCode::Char('n'), KeyCode::Char('l')] {
            let (_dir, mut app) = test_app();
            open_prompt(&mut app, "rust");
            let effects = app.handle_key(key(code));
            assert!(matches!(effects.as_slice(), [Effect::Quit]));
            assert!(app.should_quit);
        }
    }

    #[test]
    fn clicking_the_checkbox_toggles_remember() {
        let (_dir, mut app) = test_app();
        app.modal = Some(Modal::Quit(QuitPrompt::new("rust")));
        app.modal_rows = vec![crate::tui::app::RowHit {
            rect: ratatui::layout::Rect::new(4, 5, 20, 1),
            index: 2,
        }];
        app.click_quit((6, 5));
        let Some(Modal::Quit(prompt)) = &app.modal else {
            panic!("expected the quit prompt");
        };
        assert!(prompt.remember);
    }
}
