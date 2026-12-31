//! Shell dotfile confirmation gate for every attach entry point.
//!
//! Before a VM is attached, the host dotfile for the VM's selected shell
//! (`bashrc`, `zshrc` or `config.fish`) is checked against the per-VM decision
//! state. A pending change opens [`Modal::ShellDotfile`] and holds the original
//! attach until the user applies or skips it, mirroring the update gate. Both
//! gates compose: the update gate runs first and hands over to this one when it
//! completes.

use std::path::PathBuf;

use hegn_agent::shell_dotfiles;
use hegn_config::vm::VmStore;

use super::*;

impl App {
    /// Open the shell dotfile modal instead of attaching when the host dotfile
    /// for `vm`'s selected shell still needs a decision.
    ///
    /// Any error reading the VM config, loading the dotfile or parsing state
    /// only warns: a broken dotfile check must never block an attach.
    pub fn shell_dotfile_gate_attach(
        &mut self,
        vm: &str,
        project: Option<PathBuf>,
        kind: PendingAttachKind,
    ) -> Option<Vec<Effect>> {
        let change = match VmStore::new(&self.config)
            .load(vm)
            .map_err(|err| format!("cannot read VM {vm}: {err:#}"))
            .and_then(|vm_cfg| {
                shell_dotfiles::pending_change(&self.config, &vm_cfg)
                    .map_err(|err| format!("cannot check shell dotfile for {vm}: {err:#}"))
            }) {
            Ok(change) => change?,
            Err(error) => {
                self.toast(error, ToastLevel::Warn);
                return None;
            }
        };
        self.pending_shell_dotfile_attach = Some(PendingUpdateAttach {
            vm: vm.to_string(),
            project,
            kind,
        });
        self.modal = Some(Modal::ShellDotfile(ShellDotfileModal {
            vm: vm.to_string(),
            change,
            scroll: 0,
        }));
        Some(Vec::new())
    }

    /// Resume the attach held back by the shell dotfile gate through the same
    /// inner paths as normal attach. Never re-runs either attach gate.
    pub fn finish_pending_shell_dotfile_attach(&mut self) -> Vec<Effect> {
        let Some(pending) = self.pending_shell_dotfile_attach.take() else {
            return Vec::new();
        };
        self.resume_pending_attach(pending)
    }

    /// Apply the choice: resume the held attach immediately and queue the
    /// background upload for `vm`.
    ///
    /// The attach owns any VM boot (progress, provisioning and auto-launch),
    /// so the upload worker only waits for the VM to become reachable. Its
    /// result is reported later through [`Self::handle_shell_dotfile_finished`].
    pub(super) fn apply_shell_dotfile(&mut self, modal: ShellDotfileModal) -> Vec<Effect> {
        let vm = modal.vm;
        let approved = modal.change;
        let mut effects = vec![Effect::ApplyShellDotfile { vm, approved }];
        effects.extend(self.finish_pending_shell_dotfile_attach());
        effects
    }

    /// Record the skipped dotfile decision, toast, and resume the held attach.
    ///
    /// A state-write failure warns but still resumes the attach: skipping is
    /// always allowed and the next attach simply asks again.
    pub(super) fn skip_shell_dotfile(&mut self, modal: ShellDotfileModal) -> Vec<Effect> {
        let recorded = match VmStore::new(&self.config).load(&modal.vm) {
            Ok(vm_cfg) => {
                match shell_dotfiles::mark_skipped(&self.config, &vm_cfg, &modal.change) {
                    Ok(()) => true,
                    Err(err) => {
                        self.toast(
                            format!(
                                "could not record shell dotfile skip for {}: {err:#}",
                                modal.vm
                            ),
                            ToastLevel::Warn,
                        );
                        false
                    }
                }
            }
            Err(err) => {
                self.toast(
                    format!("cannot read VM {}: {err:#}", modal.vm),
                    ToastLevel::Warn,
                );
                false
            }
        };
        if recorded {
            self.toast("shell dotfile skipped", ToastLevel::Info);
        }
        self.finish_pending_shell_dotfile_attach()
    }

    /// Feed the result of the background shell dotfile upload into the app.
    ///
    /// Runs after the runtime uploaded the dotfile and recorded it as applied
    /// (success) or failed to upload (error). The held attach was already
    /// resumed when the decision was made, so this only reports a toast and
    /// never touches an open modal or a newer pending attach.
    pub fn handle_shell_dotfile_finished(
        &mut self,
        vm: &str,
        result: Result<String, String>,
    ) -> Vec<Effect> {
        match result {
            Ok(message) => {
                let toast = if message.trim().is_empty() {
                    format!("shell dotfile applied for {vm}")
                } else {
                    format!("shell dotfile applied for {vm}: {message}")
                };
                self.toast(toast, ToastLevel::Info);
            }
            Err(error) => {
                self.toast(
                    format!("shell dotfile upload failed for {vm}: {error}"),
                    ToastLevel::Error,
                );
            }
        }
        Vec::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::test_support::*;
    use chrono::Utc;
    use hegn_agent::shell_dotfiles::{pending_change, state_path};
    use hegn_agent::update::UpdateState;
    use hegn_config::vm::VmConfig;
    use hegn_vm::manager::update_state;

    fn save_vm(app: &App, name: &str) -> VmConfig {
        let vm_cfg = VmConfig {
            name: name.into(),
            shell: Shell::Bash,
            ..VmConfig::default()
        };
        VmStore::new(&app.config).save(&vm_cfg).unwrap();
        vm_cfg
    }

    fn write_source(app: &App, shell: Shell, contents: &[u8]) -> PathBuf {
        std::fs::create_dir_all(&app.config.shell_dir).unwrap();
        let path = app.config.shell_dir.join(shell.dotfile());
        std::fs::write(&path, contents).unwrap();
        path
    }

    fn save_update_vm_and_fresh_state(app: &App, name: &str) {
        save_vm(app, name);
        let vm_cfg = VmStore::new(&app.config).load(name).unwrap();
        update_state::save(
            &app.config,
            &vm_cfg,
            &UpdateState {
                fingerprint: Some("sha256:fp".into()),
                checked_at: Some(Utc::now()),
                ..UpdateState::default()
            },
        )
        .unwrap();
    }

    fn setup_project(app: &mut App, vm: &str) -> PathBuf {
        let project = app.config.projects_root.join("demo");
        std::fs::create_dir_all(&project).unwrap();
        app.vms = vec![fake_vm(app, vm, project.clone())];
        assign_fake_project(app, &project, vm);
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

    fn open_dotfile_modal(app: &mut App, vm: &str) {
        let _ = app.shell_dotfile_gate_attach(vm, None, PendingAttachKind::Attach);
        assert!(
            matches!(&app.modal, Some(Modal::ShellDotfile(modal)) if modal.vm == vm),
            "expected shell dotfile modal, got {:?}",
            app.modal
        );
    }

    #[test]
    fn missing_source_attaches_unchanged() {
        let (_dir, mut app) = test_app();
        save_vm(&app, "demo");

        let effects = app.attach_vm("demo");

        assert!(
            matches!(effects.as_slice(), [Effect::AttachVm { vm }] if vm == "demo"),
            "{effects:?}"
        );
        assert!(app.modal.is_none());
        assert!(app.pending_shell_dotfile_attach.is_none());
        assert!(app.toast.is_none());
    }

    #[test]
    fn pending_source_shows_modal_and_holds_attach() {
        let (_dir, mut app) = test_app();
        save_vm(&app, "demo");
        let source = write_source(&app, Shell::Bash, b"export A=1\n");

        let effects = app.attach_vm("demo");

        assert!(effects.is_empty());
        let Some(Modal::ShellDotfile(modal)) = &app.modal else {
            panic!("expected shell dotfile modal, got {:?}", app.modal);
        };
        assert_eq!(modal.vm, "demo");
        assert_eq!(modal.change.shell, Shell::Bash);
        assert_eq!(modal.change.source, source);
        assert_eq!(modal.change.user.as_str(), "root");
        assert_eq!(modal.change.target, "/root/.bashrc");
        assert_eq!(modal.change.hash.len(), 64);
        let pending = app
            .pending_shell_dotfile_attach
            .as_ref()
            .expect("expected held attach");
        assert_eq!(pending.vm, "demo");
        assert_eq!(pending.kind, PendingAttachKind::Attach);
        assert!(pending.project.is_none());
        assert_eq!(app.vm.state, VmUiState::Stopped, "attach must wait");
    }

    #[test]
    fn skip_records_state_and_resumes_attach() {
        let (_dir, mut app) = test_app();
        let vm_cfg = save_vm(&app, "demo");
        write_source(&app, Shell::Bash, b"export A=1\n");
        open_dotfile_modal(&mut app, "demo");

        let effects = app.handle_key(key(KeyCode::Char('n')));

        assert!(
            matches!(effects.as_slice(), [Effect::AttachVm { vm }] if vm == "demo"),
            "{effects:?}"
        );
        assert!(app.modal.is_none());
        assert!(app.pending_shell_dotfile_attach.is_none());
        assert_eq!(app.vm.state, VmUiState::Starting);
        let raw = std::fs::read_to_string(state_path(&app.config, &vm_cfg)).unwrap();
        assert!(raw.contains("\"decision\": \"skipped\""), "{raw}");
        assert!(pending_change(&app.config, &vm_cfg).unwrap().is_none());
    }

    #[test]
    fn skip_key_variants_and_close_all_skip() {
        for code in [KeyCode::Char('s'), KeyCode::Esc] {
            let (_dir, mut app) = test_app();
            save_vm(&app, "demo");
            write_source(&app, Shell::Bash, b"a\n");
            open_dotfile_modal(&mut app, "demo");

            let effects = app.handle_key(key(code));

            assert!(
                matches!(effects.as_slice(), [Effect::AttachVm { .. }]),
                "{code:?}: {effects:?}"
            );
            assert!(app.modal.is_none());
            assert!(app.pending_shell_dotfile_attach.is_none());
        }

        let (_dir, mut app) = test_app();
        save_vm(&app, "demo");
        write_source(&app, Shell::Bash, b"a\n");
        open_dotfile_modal(&mut app, "demo");
        let effects = app.handle_action(ActionId::Close);
        assert!(
            matches!(effects.as_slice(), [Effect::AttachVm { .. }]),
            "{effects:?}"
        );
        assert!(app.modal.is_none());
        assert!(app.pending_shell_dotfile_attach.is_none());
    }

    #[test]
    fn apply_emits_effect_and_resumes_attach_immediately() {
        let (_dir, mut app) = test_app();
        let vm_cfg = save_vm(&app, "demo");
        write_source(&app, Shell::Bash, b"export A=1\n");
        open_dotfile_modal(&mut app, "demo");
        let expected = match &app.modal {
            Some(Modal::ShellDotfile(modal)) => modal.change.clone(),
            other => panic!("expected shell dotfile modal, got {other:?}"),
        };

        let effects = app.handle_action(ActionId::ShellDotfileApply);

        assert!(
            matches!(
                effects.as_slice(),
                [Effect::ApplyShellDotfile { vm: upload, approved }, Effect::AttachVm { vm: attach }]
                    if upload == "demo" && attach == "demo" && approved == &expected
            ),
            "{effects:?}"
        );
        assert_eq!(
            pending_change(&app.config, &vm_cfg).unwrap().unwrap().hash,
            expected.hash,
            "the approved effect must carry the modal's pending hash"
        );
        assert!(app.modal.is_none());
        assert!(app.pending_shell_dotfile_attach.is_none());
        assert_eq!(app.vm.state, VmUiState::Starting);
        assert!(
            pending_change(&app.config, &vm_cfg).unwrap().is_some(),
            "the app must not record applied before the upload succeeds"
        );

        let effects = app.handle_shell_dotfile_finished("demo", Ok("/root/.bashrc".into()));
        assert!(
            effects.is_empty(),
            "the attach already resumed: {effects:?}"
        );
        let toast = app.toast.as_ref().expect("expected success toast");
        assert_eq!(toast.level, ToastLevel::Info);
        assert!(toast.text.contains("/root/.bashrc"), "{}", toast.text);
        assert_eq!(app.vm.state, VmUiState::Starting);
    }

    #[test]
    fn apply_with_a_key_resumes_attach() {
        let (_dir, mut app) = test_app();
        save_vm(&app, "demo");
        write_source(&app, Shell::Bash, b"a\n");
        open_dotfile_modal(&mut app, "demo");
        let effects = app.handle_key(key(KeyCode::Char('a')));
        assert!(
            matches!(
                effects.as_slice(),
                [Effect::ApplyShellDotfile { vm: upload, .. }, Effect::AttachVm { vm: attach }]
                    if upload == "demo" && attach == "demo"
            ),
            "{effects:?}"
        );
    }

    #[test]
    fn upload_failure_toasts_and_keeps_attach_without_recording_applied() {
        let (_dir, mut app) = test_app();
        let vm_cfg = save_vm(&app, "demo");
        write_source(&app, Shell::Bash, b"export A=1\n");
        open_dotfile_modal(&mut app, "demo");
        let effects = app.handle_action(ActionId::ShellDotfileApply);
        assert!(
            matches!(
                effects.as_slice(),
                [Effect::ApplyShellDotfile { .. }, Effect::AttachVm { .. }]
            ),
            "{effects:?}"
        );

        let effects = app.handle_shell_dotfile_finished("demo", Err("ssh unreachable".into()));

        assert!(
            effects.is_empty(),
            "the attach was already resumed: {effects:?}"
        );
        assert!(app.pending_shell_dotfile_attach.is_none());
        assert_eq!(app.vm.state, VmUiState::Starting);
        let toast = app.toast.as_ref().expect("expected error toast");
        assert_eq!(toast.level, ToastLevel::Error);
        assert!(toast.text.contains("ssh unreachable"), "{}", toast.text);
        assert!(
            pending_change(&app.config, &vm_cfg).unwrap().is_some(),
            "a failed upload must not record applied"
        );
        assert!(
            !state_path(&app.config, &vm_cfg).exists(),
            "a failed upload must not write state"
        );
    }

    #[test]
    fn same_hash_after_skip_does_not_prompt_but_changed_hash_does() {
        let (_dir, mut app) = test_app();
        save_vm(&app, "demo");
        write_source(&app, Shell::Bash, b"first\n");
        open_dotfile_modal(&mut app, "demo");
        let _ = app.handle_action(ActionId::ShellDotfileSkip);
        app.modal = None;

        assert!(
            app.shell_dotfile_gate_attach("demo", None, PendingAttachKind::Attach)
                .is_none(),
            "the skipped hash is not prompted again"
        );
        assert!(app.modal.is_none());

        write_source(&app, Shell::Bash, b"second\n");
        assert!(
            app.shell_dotfile_gate_attach("demo", None, PendingAttachKind::Attach)
                .is_some()
        );
        assert!(matches!(app.modal, Some(Modal::ShellDotfile(_))));
    }

    #[test]
    fn ignored_modal_keys_keep_the_modal_open() {
        let (_dir, mut app) = test_app();
        save_vm(&app, "demo");
        write_source(&app, Shell::Bash, b"a\n");
        open_dotfile_modal(&mut app, "demo");

        let effects = app.handle_key(key(KeyCode::Char('x')));

        assert!(effects.is_empty());
        assert!(matches!(app.modal, Some(Modal::ShellDotfile(_))));
        assert!(app.pending_shell_dotfile_attach.is_some());
    }

    #[test]
    fn modal_footer_click_applies_or_skips() {
        let (_dir, mut app) = test_app();
        save_vm(&app, "demo");
        write_source(&app, Shell::Bash, b"a\n");
        open_dotfile_modal(&mut app, "demo");
        app.footer_hits = vec![FooterHit {
            rect: Rect::new(2, 10, 12, 1),
            action: ActionId::ShellDotfileApply,
        }];
        let effects = app.handle_mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: 4,
            row: 10,
            modifiers: KeyModifiers::NONE,
        });
        assert!(
            matches!(
                effects.as_slice(),
                [Effect::ApplyShellDotfile { vm: upload, .. }, Effect::AttachVm { vm: attach }]
                    if upload == "demo" && attach == "demo"
            ),
            "{effects:?}"
        );
        assert!(app.modal.is_none());

        // Reopen after the background upload result and click Skip instead.
        let _ = app.handle_shell_dotfile_finished("demo", Err("retry".into()));
        app.vm.state = VmUiState::Stopped;
        open_dotfile_modal(&mut app, "demo");
        app.footer_hits = vec![FooterHit {
            rect: Rect::new(2, 10, 12, 1),
            action: ActionId::ShellDotfileSkip,
        }];
        let effects = app.handle_mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: 4,
            row: 10,
            modifiers: KeyModifiers::NONE,
        });
        assert!(matches!(effects.as_slice(), [Effect::AttachVm { .. }]));
        assert!(app.modal.is_none());
    }

    #[test]
    fn update_modal_then_shell_modal_then_attach_compose() {
        let (_dir, mut app) = test_app();
        save_update_vm_and_fresh_state(&app, "demo");
        write_source(&app, Shell::Bash, b"export A=1\n");

        let effects = app.attach_vm("demo");
        assert!(effects.is_empty());
        assert!(matches!(app.modal, Some(Modal::Updates(_))));
        assert!(app.pending_update_attach.is_some());
        assert!(app.pending_shell_dotfile_attach.is_none());

        let effects = app.handle_action(ActionId::UpdateModalClose);
        assert!(effects.is_empty(), "the shell modal holds the attach");
        assert!(matches!(app.modal, Some(Modal::ShellDotfile(_))));
        assert!(app.pending_update_attach.is_none());
        let pending = app
            .pending_shell_dotfile_attach
            .as_ref()
            .expect("shell gate holds the attach");
        assert_eq!(pending.kind, PendingAttachKind::Attach);
        assert_eq!(app.vm.state, VmUiState::Stopped);

        let effects = app.handle_action(ActionId::ShellDotfileApply);
        assert!(
            matches!(
                effects.as_slice(),
                [Effect::ApplyShellDotfile { vm: upload, .. }, Effect::AttachVm { vm: attach }]
                    if upload == "demo" && attach == "demo"
            ),
            "{effects:?}"
        );
        assert!(app.modal.is_none());
        assert!(app.pending_shell_dotfile_attach.is_none());
        assert_eq!(app.vm.state, VmUiState::Starting);

        let effects = app.handle_shell_dotfile_finished("demo", Ok("/root/.bashrc".into()));
        assert!(
            effects.is_empty(),
            "the attach already resumed: {effects:?}"
        );
    }

    #[test]
    fn ssh_attach_composes_with_the_shell_gate() {
        let (_dir, mut app) = test_app();
        save_vm(&app, "demo");
        write_source(&app, Shell::Bash, b"export A=1\n");

        let effects = app.request_ssh_attach("demo".into());
        assert!(effects.is_empty());
        assert!(matches!(app.modal, Some(Modal::ShellDotfile(_))));
        assert_eq!(
            app.pending_shell_dotfile_attach.as_ref().map(|p| p.kind),
            Some(PendingAttachKind::Ssh)
        );
        assert!(app.ssh_attach_in_flight.is_none());

        let effects = app.handle_action(ActionId::ShellDotfileSkip);
        assert!(
            matches!(effects.as_slice(), [Effect::AttachSsh { vm, .. }] if vm == "demo"),
            "{effects:?}"
        );
        assert!(app.ssh_attach_in_flight.is_some());
    }

    #[test]
    fn start_project_vm_composes_with_the_shell_gate() {
        let (_dir, mut app) = test_app();
        let project = setup_project(&mut app, "demo");
        save_vm(&app, "demo");
        write_source(&app, Shell::Bash, b"export A=1\n");

        let effects = app.start_project_vm();
        assert!(effects.is_empty());
        assert!(matches!(app.modal, Some(Modal::ShellDotfile(_))));
        let pending = app.pending_shell_dotfile_attach.as_ref().unwrap();
        assert_eq!(pending.kind, PendingAttachKind::Start);
        assert_eq!(pending.project.as_deref(), Some(project.as_path()));

        let effects = app.handle_action(ActionId::ShellDotfileSkip);
        assert!(
            matches!(
                effects.as_slice(),
                [Effect::StartVm { vm, project: p }]
                    if vm == "demo" && *p == Some(project.clone())
            ),
            "{effects:?}"
        );
        assert_eq!(app.vm.state, VmUiState::Starting);
    }

    #[test]
    fn update_modal_close_resumes_ssh_after_shell_gate_when_unchanged() {
        let (_dir, mut app) = test_app();
        save_update_vm_and_fresh_state(&app, "demo");

        let effects = app.request_ssh_attach("demo".into());
        assert!(effects.is_empty());
        assert!(matches!(app.modal, Some(Modal::Updates(_))));

        let effects = app.handle_action(ActionId::UpdateModalClose);
        assert!(
            matches!(effects.as_slice(), [Effect::AttachSsh { vm, .. }] if vm == "demo"),
            "without a dotfile the update close resumes the SSH attach directly: {effects:?}"
        );
        assert!(app.pending_shell_dotfile_attach.is_none());
    }

    #[test]
    fn finished_result_never_touches_an_open_modal_or_pending_attach() {
        let (_dir, mut app) = test_app();
        save_vm(&app, "demo");
        save_vm(&app, "other");
        write_source(&app, Shell::Bash, b"a\n");
        open_dotfile_modal(&mut app, "demo");

        let effects = app.handle_shell_dotfile_finished("other", Ok("/root/.bashrc".into()));
        assert!(effects.is_empty());
        assert!(matches!(app.modal, Some(Modal::ShellDotfile(_))));
        assert!(app.pending_shell_dotfile_attach.is_some());

        let effects = app.handle_shell_dotfile_finished("demo", Err("stale failure".into()));
        assert!(effects.is_empty());
        assert!(matches!(app.modal, Some(Modal::ShellDotfile(_))));
        assert!(
            app.pending_shell_dotfile_attach
                .as_ref()
                .is_some_and(|pending| pending.vm == "demo")
        );
        assert_eq!(app.vm.state, VmUiState::Stopped);
        let toast = app.toast.as_ref().expect("expected error toast");
        assert_eq!(toast.level, ToastLevel::Error);
    }

    #[test]
    fn finished_without_pending_returns_no_effects() {
        let (_dir, mut app) = test_app();
        let effects = app.handle_shell_dotfile_finished("demo", Ok("/root/.bashrc".into()));
        assert!(effects.is_empty());
        let effects = app.handle_shell_dotfile_finished("demo", Err("boom".into()));
        assert!(effects.is_empty());
        assert_eq!(
            app.toast.as_ref().map(|toast| toast.level),
            Some(ToastLevel::Error)
        );
    }
}
