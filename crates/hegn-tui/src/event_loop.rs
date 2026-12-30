//! The blocking TUI event loop and the drain of background worker messages.
//!
//! Each iteration draws a frame, handles at most one terminal event, ticks the
//! state machine and applies any resulting [`Effect`]s through
//! [`super::effects`]. Worker messages are drained once per iteration so scans,
//! downloads and VM starts surface without blocking the UI.
//!
//! The file is named `event_loop.rs` because `loop` is a Rust keyword.

use std::io::Stdout;
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::time::{Duration, Instant};

use anyhow::Result;
use crossterm::event::{self, Event, KeyEventKind};
use crossterm::execute;
use crossterm::terminal::SetTitle;
use ratatui::Terminal;
use ratatui::backend::CrosstermBackend;

use crate::effects::{handle_effects, launch_vm_file_manager};
use crate::jobs::spawn_apply_vm;
use crate::messages::ScanMessage;
use crate::{App, CompletionInstaller};
use hegn_diagnostics::doctor::DoctorReport;
use hegn_tui_app::app::{Effect, Modal, ToastLevel};
use hegn_tui_ui as ui;

const TICK: Duration = Duration::from_millis(50);
const IDLE_POLL: Duration = Duration::from_millis(250);

pub(super) fn run_loop(
    terminal: &mut Terminal<CrosstermBackend<Stdout>>,
    app: &mut App,
    scan_tx: &mpsc::Sender<ScanMessage>,
    scan_rx: &Receiver<ScanMessage>,
    runtime: &tokio::runtime::Runtime,
    install_completions: CompletionInstaller,
) -> Result<()> {
    let mut last_tick = Instant::now();
    let mut last_title = String::new();
    let mut dirty = true;
    loop {
        if dirty {
            let title = app.window_title();
            if title != last_title {
                execute!(terminal.backend_mut(), SetTitle(title.clone()))?;
                last_title = title;
            }
            let size = terminal.size()?;
            app.set_viewport(size.width, size.height);
            let mut hits = ui::UiHits::default();
            terminal.draw(|frame| {
                hits = ui::draw(frame, app);
            })?;
            let mut clickable = hits.footer;
            clickable.extend(hits.hints);
            app.footer_hits = clickable;
            app.project_rows = hits.projects;
            app.dashboard_vm_rows = hits.vms.clone();
            app.dashboard_panes = hits.dashboard_panes;
            app.vm_rows = hits.vms;
            app.vm_member_rows = hits.vm_members;
            app.snapshot_rows = hits.snapshots;
            app.section_hits = hits.sections;
            app.vm_section_hits = hits.vm_sections;
            app.terminal_hit = hits.terminal;
            app.terminal_strip_hit = hits.terminal_strip;
            app.config_rows = hits.config;
            app.config_steppers = hits.config_steppers;
            app.config_tabs = hits.config_tabs;
            app.modal_fields = hits.fields;
            app.modal_rows = hits.rows;
            app.modal_scroll = hits.modal_scroll;
            dirty = false;
        }

        let cadence = if app.needs_animation_tick() {
            TICK
        } else {
            IDLE_POLL
        };
        let timeout = cadence.saturating_sub(last_tick.elapsed());
        if event::poll(timeout)? {
            match event::read()? {
                Event::Key(key) if key.kind != KeyEventKind::Release => {
                    let effects = app.handle_key(key);
                    handle_effects(
                        terminal,
                        app,
                        effects,
                        scan_tx,
                        runtime,
                        install_completions,
                    )?;
                    dirty = true;
                }
                Event::Mouse(mouse) => {
                    let effects = app.handle_mouse(mouse);
                    handle_effects(
                        terminal,
                        app,
                        effects,
                        scan_tx,
                        runtime,
                        install_completions,
                    )?;
                    dirty = true;
                }
                Event::Resize(cols, rows) => {
                    app.set_viewport(cols, rows);
                    dirty = true;
                }
                _ => {}
            }
        }

        if last_tick.elapsed() >= cadence {
            last_tick = Instant::now();
            if app.poll() {
                dirty = true;
            }
        }

        let (auto_apply, effects, received_any) = drain_scan_tracking(app, scan_rx);
        if received_any {
            dirty = true;
        }
        if !effects.is_empty() {
            handle_effects(
                terminal,
                app,
                effects,
                scan_tx,
                runtime,
                install_completions,
            )?;
            dirty = true;
        }
        for vm in auto_apply {
            let job = app.start_busy(format!("applying VM {vm}"));
            spawn_apply_vm(app.config.clone(), vm, scan_tx.clone(), Some(job));
            dirty = true;
        }
        if let Some(ready) = app.take_pending_file_manager() {
            launch_vm_file_manager(terminal, app, ready);
            dirty = true;
        }
        if let Some(attach) = app.take_pending_attach() {
            handle_effects(
                terminal,
                app,
                vec![Effect::AttachConsole {
                    vm: attach.vm,
                    project: attach.project,
                }],
                scan_tx,
                runtime,
                install_completions,
            )?;
            dirty = true;
        }
        if let Some((spec, vm, project)) = app.take_due_launch() {
            handle_effects(
                terminal,
                app,
                vec![Effect::LaunchAgent { spec, vm, project }],
                scan_tx,
                runtime,
                install_completions,
            )?;
            dirty = true;
        }

        if app.should_quit {
            return Ok(());
        }
    }
}

#[cfg(test)]
fn drain_scan(app: &mut App, scan_rx: &Receiver<ScanMessage>) -> Vec<String> {
    drain_scan_tracking(app, scan_rx).0
}

fn drain_scan_tracking(
    app: &mut App,
    scan_rx: &Receiver<ScanMessage>,
) -> (Vec<String>, Vec<Effect>, bool) {
    let mut auto_apply = Vec::new();
    let mut effects = Vec::new();
    let mut received_any = false;
    loop {
        let msg = match scan_rx.try_recv() {
            Ok(msg) => {
                received_any = true;
                msg
            }
            Err(TryRecvError::Empty) | Err(TryRecvError::Disconnected) => break,
        };
        match msg {
            ScanMessage::Projects(projects) => app.set_projects(projects),
            ScanMessage::Started {
                console,
                branch,
                harness,
                started,
            } => {
                let vm = console.vm_name().to_string();
                let project = console.project().to_path_buf();
                app.attach_console(console);
                app.refresh_guest_paths();
                app.queue_auto_launch(&vm, harness, &project, started);
                match branch {
                    Some(Ok(branch)) => {
                        app.toast(format!("session branch {branch}"), ToastLevel::Info)
                    }
                    Some(Err(err)) => {
                        app.toast(format!("branch not created: {err}"), ToastLevel::Warn)
                    }
                    None => {}
                }
            }
            ScanMessage::StartFailed(err) => app.fail_start(err),
            ScanMessage::SshReady {
                vm,
                project,
                request,
            } => {
                app.refresh_vms();
                if app.handle_ssh_ready(request, vm, project) {
                    app.refresh_guest_paths();
                }
            }
            ScanMessage::SshFailed { vm, error, request } => {
                app.refresh_vms();
                if app.handle_ssh_failed(request, &vm) {
                    let message = format!("SSH attach to {vm} failed: {error}");
                    app.toast(message.clone(), ToastLevel::Error);
                    app.show_error("SSH attach failed", message);
                }
            }
            ScanMessage::VmsChanged { note, level } => {
                app.refresh_vms();
                app.refresh_guest_paths();
                app.toast(note, level);
            }
            ScanMessage::ProjectAssigned { vm, note, first } => {
                app.refresh_vms();
                app.refresh_guest_paths();
                app.toast(note, ToastLevel::Info);
                if first {
                    app.pending_apply.remove(&vm);
                    auto_apply.push(vm);
                } else {
                    app.prompt_apply(&vm);
                }
            }
            ScanMessage::VmApplied { vm, note } => {
                app.pending_apply.remove(&vm);
                app.refresh_vms();
                app.refresh_guest_paths();
                app.toast(note, ToastLevel::Info);
            }
            ScanMessage::VmApplyFailed {
                vm,
                error,
                restarted,
            } => {
                if restarted {
                    // The VM already runs the new config; only the post-boot
                    // readiness check (for example harness provisioning) failed.
                    app.pending_apply.remove(&vm);
                }
                app.refresh_vms();
                app.refresh_guest_paths();
                app.toast(format!("VM operation failed: {error}"), ToastLevel::Error);
            }
            ScanMessage::VmStopped { vm, note } => {
                if app.attached_vm.as_deref() == Some(vm.as_str()) {
                    app.detach_console();
                    app.attached_vm = None;
                }
                app.clear_provision();
                app.refresh_vms();
                app.refresh_guest_paths();
                app.toast(note, ToastLevel::Info);
                if app.take_pending_quit(&vm) {
                    app.should_quit = true;
                }
            }
            ScanMessage::VmStopFailed { vm, error } => {
                app.refresh_vms();
                app.refresh_guest_paths();
                let message = format!("VM {vm} failed to stop or suspend: {error}");
                if app.take_pending_quit(&vm) {
                    app.show_error(
                        "Quit cancelled",
                        format!("{message}. The TUI stays open; retry or quit with 'leave'."),
                    );
                }
                app.toast(message, ToastLevel::Error);
            }
            ScanMessage::SnapshotRestored { console, snapshot } => {
                app.attach_console(console);
                app.refresh_snapshots();
                app.refresh_guest_paths();
                app.toast(format!("restored {snapshot}"), ToastLevel::Info);
            }
            ScanMessage::SnapshotRestoreFailed(err) => {
                app.refresh_snapshots();
                app.toast(format!("restore failed: {err}"), ToastLevel::Error);
            }
            ScanMessage::Error(err) => {
                if app.loading {
                    app.finish_project_scan();
                    app.toast(format!("project scan failed: {err}"), ToastLevel::Error);
                } else {
                    app.toast(err, ToastLevel::Error);
                }
            }
            ScanMessage::Doctor { report, note } => {
                app.clear_download_progress();
                app.assets_ready = app.config.vm_assets_ready();
                app.show_doctor(report, note);
            }
            ScanMessage::CloneReady { path, report } => app.finish_clone(path, report),
            ScanMessage::CloneFailed(err) => app.fail_clone(err),
            ScanMessage::DownloadProgress(progress) => app.set_download_progress(progress),
            ScanMessage::Provision(progress) => {
                app.set_provision_progress(progress);
                app.provision_started();
            }
            ScanMessage::ProvisionReady => app.provision_ready(),
            ScanMessage::ProvisionFailed(err) => app.provision_failed(err),
            ScanMessage::JobFinished(id) => app.finish_busy(id),
            ScanMessage::UpdateProgress { vm, line } => {
                if let Some(Modal::Updates(state)) = app.modal.as_mut()
                    && state.vm == vm
                {
                    let line = line.trim();
                    if !line.is_empty() {
                        state.progress = Some(line.to_string());
                    }
                }
            }
            ScanMessage::UpdateCheckFinished { vm, result } => {
                effects.extend(app.handle_update_check_finished(&vm, result));
            }
            ScanMessage::UpdateApplyFinished { vm, result } => {
                effects.extend(app.handle_update_apply_finished(&vm, result));
                app.refresh_update_states();
            }
            ScanMessage::ShellDotfileFinished { vm, result } => {
                effects.extend(app.handle_shell_dotfile_finished(&vm, result));
            }
            ScanMessage::FileManagerReady {
                vm,
                mountpoint,
                target_path,
            } => {
                app.queue_file_manager(vm, mountpoint, target_path);
            }
            ScanMessage::FileManagerFailed { vm, error } => {
                app.refresh_vms();
                let message = format!("file manager failed for {vm}: {error}");
                app.toast(message.clone(), ToastLevel::Error);
                app.show_error("File manager failed", message);
            }
        }
    }
    (auto_apply, effects, received_any)
}

/// Open the doctor on first launch when anything is broken or hegn can prepare
/// the host without further input.
pub(super) fn should_show_doctor(report: &DoctorReport) -> bool {
    !report.ok || report.can_setup()
}

#[cfg(test)]
mod tests {
    use super::*;
    use hegn_config::Harness;
    use hegn_images::DownloadProgress;
    use hegn_project::{GitSummary, Project, ProjectEntry, ProjectKind, ProjectRegistry};
    use hegn_tui_app::app::{ActionId, ConfirmAction, Modal, Screen, ToastLevel, VmUiState};
    use hegn_vm::console::TerminalConsole;
    use std::path::{Path, PathBuf};

    struct FakeConsole {
        project: PathBuf,
    }

    impl TerminalConsole for FakeConsole {
        fn send(&mut self, _bytes: &[u8]) -> anyhow::Result<()> {
            Ok(())
        }

        fn drain(&mut self) -> Vec<Vec<u8>> {
            Vec::new()
        }

        fn is_exited(&mut self) -> bool {
            false
        }

        fn project(&self) -> &Path {
            &self.project
        }

        fn label(&self) -> &str {
            "fake · serial"
        }

        fn vm_name(&self) -> &str {
            "fake"
        }
    }

    #[allow(clippy::field_reassign_with_default)]
    fn test_app() -> (tempfile::TempDir, App) {
        let dir = tempfile::tempdir().unwrap();
        let mut config = hegn_config::Config::default();
        config.projects_root = dir.path().join("projects");
        config.state_dir = dir.path().join("state");
        config.snapshots_dir = dir.path().join("snapshots");
        config.templates_dir = dir.path().join("templates");
        config.vms_dir = dir.path().join("vms");
        config.profiles_dir = dir.path().join("profiles");
        config.backend = hegn_config::BackendKind::Auto;
        config.auto_branch = false;
        std::fs::create_dir_all(&config.projects_root).unwrap();
        std::fs::create_dir_all(&config.vms_dir).unwrap();
        let app = App::new(config);
        (dir, app)
    }

    fn toast(app: &App) -> (&str, ToastLevel) {
        let toast = app.toast.as_ref().expect("expected a toast");
        (toast.text.as_str(), toast.level)
    }

    fn project(app: &App) -> Project {
        Project {
            name: "demo".into(),
            path: app.config.projects_root.join("demo"),
            git: GitSummary::default(),
            last_opened: None,
        }
    }

    /// Register `name` under `projects_root` and assign it to VM `rust`.
    fn assigned_project(app: &App, name: &str) -> PathBuf {
        let path = app.config.projects_root.join(name);
        std::fs::create_dir_all(&path).unwrap();
        let canonical = path.canonicalize().unwrap();
        let mut registry = ProjectRegistry::load(&app.config.state_dir).unwrap();
        registry
            .upsert(ProjectEntry {
                name: name.into(),
                path: canonical.clone(),
                vm: None,
                read_only: false,
                kind: ProjectKind::External,
                parent: None,
                managed: false,
                hidden: false,
                created_at: chrono::Utc::now(),
            })
            .unwrap();
        registry.assign(name, "rust", false).unwrap();
        canonical
    }

    fn ssh_request(effects: &[Effect]) -> u64 {
        match effects {
            [
                Effect::AttachSsh {
                    vm,
                    project: _,
                    request,
                },
            ] => {
                assert_eq!(vm, "rust");
                *request
            }
            other => panic!("expected AttachSsh, got {other:?}"),
        }
    }

    #[test]
    fn first_launch_opens_the_doctor_when_setup_is_available() {
        let clean = DoctorReport {
            ok: true,
            checks: Vec::new(),
            assets: Vec::new(),
            setup: hegn_diagnostics::doctor::SetupActions::default(),
        };
        assert!(!should_show_doctor(&clean));

        let setup = DoctorReport {
            setup: hegn_diagnostics::doctor::SetupActions {
                init_config: true,
                ..hegn_diagnostics::doctor::SetupActions::default()
            },
            ..clean.clone()
        };
        assert!(should_show_doctor(&setup));

        let broken = DoctorReport { ok: false, ..clean };
        assert!(should_show_doctor(&broken));
    }

    #[test]
    fn optional_doctor_failures_do_not_open_the_modal() {
        let report = DoctorReport {
            ok: true,
            checks: vec![hegn_diagnostics::doctor::Check::new(
                "editor", false, false, "unset",
            )],
            assets: Vec::new(),
            setup: hegn_diagnostics::doctor::SetupActions::default(),
        };
        assert!(!should_show_doctor(&report));
    }

    #[test]
    fn drain_scan_applies_projects_vm_changes_and_errors() {
        let (_dir, mut app) = test_app();
        let (tx, rx) = mpsc::channel();
        let demo = project(&app);

        tx.send(ScanMessage::Projects(vec![demo])).unwrap();
        drain_scan(&mut app, &rx);
        assert_eq!(app.projects.len(), 1);
        assert_eq!(app.projects[0].name, "demo");
        assert_eq!(app.visible, vec![0]);
        assert!(!app.loading);

        tx.send(ScanMessage::VmsChanged {
            note: "VM list refreshed".into(),
            level: ToastLevel::Warn,
        })
        .unwrap();
        drain_scan(&mut app, &rx);
        assert_eq!(toast(&app), ("VM list refreshed", ToastLevel::Warn));

        tx.send(ScanMessage::Error("state file unreadable".into()))
            .unwrap();
        drain_scan(&mut app, &rx);
        assert_eq!(toast(&app), ("state file unreadable", ToastLevel::Error));

        app.loading = true;
        tx.send(ScanMessage::Error("permission denied".into()))
            .unwrap();
        drain_scan(&mut app, &rx);
        assert!(!app.loading);
        assert_eq!(
            toast(&app),
            ("project scan failed: permission denied", ToastLevel::Error)
        );
    }

    #[test]
    fn drain_scan_attaches_a_started_console_and_queues_the_launch() {
        let (_dir, mut app) = test_app();
        let (tx, rx) = mpsc::channel();
        let project = app.config.projects_root.join("demo");

        tx.send(ScanMessage::Started {
            console: Box::new(FakeConsole {
                project: project.clone(),
            }),
            branch: Some(Ok("hegn/session-1".into())),
            harness: Some(Harness::Opencode),
            started: true,
        })
        .unwrap();
        drain_scan(&mut app, &rx);

        assert!(app.session.is_some());
        assert_eq!(app.screen, Screen::Project);
        assert_eq!(app.open_project.as_deref(), Some(project.as_path()));
        assert!(
            app.pending_launch.is_some(),
            "auto_start + the default harness command queue a launch"
        );
        assert_eq!(
            toast(&app),
            ("session branch hegn/session-1", ToastLevel::Info)
        );
    }

    #[test]
    fn drain_scan_prompts_to_apply_after_an_assignment() {
        let (_dir, mut app) = test_app();
        let (tx, rx) = mpsc::channel();

        tx.send(ScanMessage::ProjectAssigned {
            vm: "rust".into(),
            note: "assigned demo to VM rust".into(),
            first: false,
        })
        .unwrap();
        drain_scan(&mut app, &rx);

        let Some(Modal::Confirm(prompt)) = &app.modal else {
            panic!("expected the apply prompt, got {:?}", app.modal);
        };
        assert_eq!(prompt.title, "Restart VM?");
        assert!(
            matches!(&prompt.action, ConfirmAction::ApplyVm(vm) if vm == "rust"),
            "{:?}",
            prompt.action
        );
        assert_eq!(toast(&app), ("assigned demo to VM rust", ToastLevel::Info));
    }

    #[test]
    fn drain_scan_auto_applies_the_first_project_assignment() {
        let (_dir, mut app) = test_app();
        let (tx, rx) = mpsc::channel();

        tx.send(ScanMessage::ProjectAssigned {
            vm: "rust".into(),
            note: "assigned demo to VM rust".into(),
            first: true,
        })
        .unwrap();
        let auto_apply = drain_scan(&mut app, &rx);

        assert_eq!(auto_apply, vec!["rust".to_string()]);
        assert!(app.modal.is_none(), "the first assignment must not prompt");
        assert!(!app.pending_apply.contains("rust"));
        assert_eq!(toast(&app), ("assigned demo to VM rust", ToastLevel::Info));
    }

    #[test]
    fn drain_scan_clears_pending_apply_when_the_vm_is_applied() {
        let (_dir, mut app) = test_app();
        let (tx, rx) = mpsc::channel();
        app.pending_apply.insert("rust".into());

        tx.send(ScanMessage::VmApplied {
            vm: "rust".into(),
            note: "VM rust restarted with the current config".into(),
        })
        .unwrap();
        drain_scan(&mut app, &rx);

        assert!(!app.apply_pending("rust"));
        assert_eq!(
            toast(&app),
            (
                "VM rust restarted with the current config",
                ToastLevel::Info
            )
        );
    }

    #[test]
    fn drain_scan_clears_pending_apply_after_a_restarted_vm_fails_readiness() {
        let (_dir, mut app) = test_app();
        let (tx, rx) = mpsc::channel();
        app.pending_apply.insert("rust".into());

        tx.send(ScanMessage::VmApplyFailed {
            vm: "rust".into(),
            error: "VM 'rust' is running, but the harness setup failed".into(),
            restarted: true,
        })
        .unwrap();
        drain_scan(&mut app, &rx);

        assert!(
            !app.apply_pending("rust"),
            "the restarted VM already runs the new config"
        );
        assert_eq!(
            toast(&app),
            (
                "VM operation failed: VM 'rust' is running, but the harness setup failed",
                ToastLevel::Error
            )
        );
    }

    #[test]
    fn drain_scan_keeps_pending_apply_when_the_restart_failed() {
        let (_dir, mut app) = test_app();
        let (tx, rx) = mpsc::channel();
        app.pending_apply.insert("rust".into());

        tx.send(ScanMessage::VmApplyFailed {
            vm: "rust".into(),
            error: "failed to start the VM".into(),
            restarted: false,
        })
        .unwrap();
        drain_scan(&mut app, &rx);

        assert!(
            app.apply_pending("rust"),
            "a VM that never restarted still needs apply"
        );
        assert_eq!(
            toast(&app),
            (
                "VM operation failed: failed to start the VM",
                ToastLevel::Error
            )
        );
    }

    #[test]
    fn drain_scan_clears_provisioning_when_the_vm_stops() {
        let (_dir, mut app) = test_app();
        let (tx, rx) = mpsc::channel();
        let plan = hegn_agent::provision::ProvisionPlan::new(None, &[]).unwrap();
        app.set_provision_progress(hegn_agent::provision::ProvisionProgress::new(&plan));
        assert!(app.provision.is_some());

        tx.send(ScanMessage::VmStopped {
            vm: "rust".into(),
            note: "VM rust stopped".into(),
        })
        .unwrap();
        drain_scan(&mut app, &rx);

        assert!(app.provision.is_none());
    }

    #[test]
    fn drain_scan_quits_only_after_the_pending_vm_stops() {
        let (_dir, mut app) = test_app();
        let (tx, rx) = mpsc::channel();
        app.pending_quit = Some("rust".into());

        tx.send(ScanMessage::VmStopped {
            vm: "rust".into(),
            note: "VM rust stopped".into(),
        })
        .unwrap();
        drain_scan(&mut app, &rx);

        assert!(app.pending_quit.is_none());
        assert!(app.should_quit);
    }

    #[test]
    fn a_stop_failure_cancels_the_pending_quit_and_shows_the_error() {
        let (_dir, mut app) = test_app();
        let (tx, rx) = mpsc::channel();
        app.pending_quit = Some("rust".into());

        tx.send(ScanMessage::VmStopFailed {
            vm: "rust".into(),
            error: "snapshot write failed".into(),
        })
        .unwrap();
        drain_scan(&mut app, &rx);

        assert!(app.pending_quit.is_none());
        assert!(!app.should_quit, "the TUI stays open so the user can retry");
        let Some(Modal::Error { title, message, .. }) = &app.modal else {
            panic!(
                "expected the failure to open the error modal: {:?}",
                app.modal
            );
        };
        assert_eq!(title, "Quit cancelled");
        assert!(message.contains("snapshot write failed"), "{message}");
    }

    #[test]
    fn a_stop_failure_for_another_vm_does_not_cancel_the_quit() {
        let (_dir, mut app) = test_app();
        let (tx, rx) = mpsc::channel();
        app.pending_quit = Some("rust".into());

        tx.send(ScanMessage::VmStopFailed {
            vm: "other".into(),
            error: "snapshot write failed".into(),
        })
        .unwrap();
        drain_scan(&mut app, &rx);

        assert_eq!(app.pending_quit.as_deref(), Some("rust"));
        assert!(!app.should_quit);
    }

    #[test]
    fn drain_scan_reports_branch_and_start_failures() {
        let (_dir, mut app) = test_app();
        let (tx, rx) = mpsc::channel();
        let project = app.config.projects_root.join("demo");

        tx.send(ScanMessage::Started {
            console: Box::new(FakeConsole {
                project: project.clone(),
            }),
            branch: Some(Err("branch already exists".into())),
            harness: None,
            started: false,
        })
        .unwrap();
        drain_scan(&mut app, &rx);
        assert_eq!(
            toast(&app),
            (
                "branch not created: branch already exists",
                ToastLevel::Warn
            )
        );
        assert!(
            app.pending_launch.is_none(),
            "no harness and an attach-only start queue nothing"
        );

        tx.send(ScanMessage::StartFailed("missing kernel image".into()))
            .unwrap();
        drain_scan(&mut app, &rx);
        assert!(app.session.is_none());
        assert_eq!(app.vm.state, VmUiState::Failed);
        assert_eq!(
            toast(&app),
            ("VM start failed: missing kernel image", ToastLevel::Error)
        );
        match &app.modal {
            Some(Modal::Doctor(modal)) => {
                assert!(
                    modal
                        .error
                        .as_deref()
                        .is_some_and(|error| error.contains("missing kernel"))
                );
            }
            other => panic!("expected the doctor modal, got {other:?}"),
        }
    }

    #[test]
    fn drain_scan_queues_the_ssh_attach_only_after_readiness() {
        let (_dir, mut app) = test_app();
        let (tx, rx) = mpsc::channel();
        let project = assigned_project(&app, "demo");
        app.refresh_project_entries();
        app.open_project = Some(project.clone());
        app.screen = Screen::Project;
        app.focus = hegn_tui_app::app::Focus::Vm;

        let request = ssh_request(&app.handle_action(ActionId::StartVm));
        tx.send(ScanMessage::SshReady {
            vm: "rust".into(),
            project: Some(project.clone()),
            request,
        })
        .unwrap();
        drain_scan(&mut app, &rx);
        let attach = app
            .take_pending_attach()
            .expect("a matching ready attach is queued");
        assert_eq!(attach.vm, "rust");
        assert_eq!(attach.project.as_deref(), Some(project.as_path()));
        assert_eq!(attach.request, request);
        assert!(
            app.pending_attach.is_none(),
            "consuming the attach clears the queue"
        );

        let request = ssh_request(&app.handle_action(ActionId::StartVm));
        tx.send(ScanMessage::SshFailed {
            vm: "rust".into(),
            error: "sshd did not start".into(),
            request,
        })
        .unwrap();
        drain_scan(&mut app, &rx);
        assert!(
            app.pending_attach.is_none(),
            "a failure must clear the queued attach"
        );
        assert!(app.vm.note.is_none(), "a failure clears the preparing note");
        assert_eq!(
            toast(&app),
            (
                "SSH attach to rust failed: sshd did not start",
                ToastLevel::Error
            )
        );
        match &app.modal {
            Some(Modal::Error { title, message, .. }) => {
                assert_eq!(title, "SSH attach failed");
                assert!(message.contains("sshd did not start"));
            }
            other => panic!("expected the SSH error modal, got {other:?}"),
        }
    }

    #[test]
    fn drain_scan_ignores_a_superseded_ssh_result() {
        let (_dir, mut app) = test_app();
        let (tx, rx) = mpsc::channel();
        let project = assigned_project(&app, "demo");
        app.refresh_project_entries();
        app.open_project = Some(project.clone());
        app.screen = Screen::Project;
        app.focus = hegn_tui_app::app::Focus::Vm;

        let stale = ssh_request(&app.handle_action(ActionId::StartVm));
        // Finish the first request, then start a newer one for the same target.
        assert!(app.handle_ssh_failed(stale, "rust"));
        let current = ssh_request(&app.handle_action(ActionId::StartVm));
        assert_ne!(stale, current);

        tx.send(ScanMessage::SshReady {
            vm: "rust".into(),
            project: Some(project.clone()),
            request: stale,
        })
        .unwrap();
        drain_scan(&mut app, &rx);
        assert!(
            app.pending_attach.is_none(),
            "a stale worker must not queue an attach"
        );

        tx.send(ScanMessage::SshReady {
            vm: "rust".into(),
            project: Some(project),
            request: current,
        })
        .unwrap();
        drain_scan(&mut app, &rx);
        assert_eq!(
            app.pending_attach.as_ref().map(|attach| attach.request),
            Some(current),
            "the matching worker still queues its attach"
        );
    }

    #[test]
    fn a_queued_attach_is_dropped_when_the_target_changed() {
        let (_dir, mut app) = test_app();
        let (tx, rx) = mpsc::channel();
        let project = assigned_project(&app, "demo");
        app.refresh_project_entries();
        app.open_project = Some(project.clone());
        app.screen = Screen::Project;
        app.focus = hegn_tui_app::app::Focus::Vm;

        let request = ssh_request(&app.handle_action(ActionId::StartVm));
        tx.send(ScanMessage::SshReady {
            vm: "rust".into(),
            project: Some(project),
            request,
        })
        .unwrap();
        drain_scan(&mut app, &rx);

        // The user moves to another project before the event loop attaches.
        let other = assigned_project(&app, "other");
        app.open_project = Some(other);
        app.refresh_project_entries();

        assert!(
            app.take_pending_attach().is_none(),
            "an attach for the old project must not run"
        );
        assert!(app.pending_attach.is_none());
        assert!(
            app.vm
                .note
                .as_deref()
                .is_some_and(|note| note.contains("target changed")),
            "the drop is explained to the user"
        );
    }

    #[test]
    fn drain_scan_tracks_provision_progress_ready_and_failure() {
        let (_dir, mut app) = test_app();
        let (tx, rx) = mpsc::channel();
        let plan = hegn_agent::provision::ProvisionPlan::new(None, &[]).unwrap();

        tx.send(ScanMessage::Provision(
            hegn_agent::provision::ProvisionProgress::new(&plan),
        ))
        .unwrap();
        drain_scan(&mut app, &rx);
        let progress = app.provision.as_ref().expect("provision progress");
        assert_eq!(progress.harness_label(), "none");

        tx.send(ScanMessage::ProvisionReady).unwrap();
        drain_scan(&mut app, &rx);
        assert!(app.provision.is_none());
        assert_eq!(toast(&app), ("harness preset ready", ToastLevel::Info));

        tx.send(ScanMessage::ProvisionFailed("no network".into()))
            .unwrap();
        drain_scan(&mut app, &rx);
        assert!(app.provision.is_none());
        assert_eq!(
            toast(&app),
            ("harness setup failed: no network", ToastLevel::Error)
        );
    }

    #[test]
    fn drain_scan_replaces_download_progress_with_the_doctor_report() {
        let (_dir, mut app) = test_app();
        let (tx, rx) = mpsc::channel();
        app.download = Some(DownloadProgress {
            asset: "kernel",
            received: 10,
            total: Some(100),
        });

        tx.send(ScanMessage::DownloadProgress(DownloadProgress {
            asset: "rootfs",
            received: 25,
            total: Some(200),
        }))
        .unwrap();
        drain_scan(&mut app, &rx);
        let download = app.download.as_ref().expect("download progress");
        assert_eq!(download.asset, "rootfs");
        assert_eq!(download.received, 25);

        tx.send(ScanMessage::Doctor {
            report: DoctorReport {
                ok: true,
                checks: Vec::new(),
                assets: Vec::new(),
                setup: hegn_diagnostics::doctor::SetupActions::default(),
            },
            note: Some("images verified".into()),
        })
        .unwrap();
        drain_scan(&mut app, &rx);

        assert!(app.download.is_none(), "the doctor replaces progress");
        assert!(matches!(app.modal, Some(Modal::Doctor(_))));
        assert_eq!(toast(&app), ("images verified", ToastLevel::Info));
    }

    #[test]
    fn drain_scan_clears_busy_jobs_on_job_finished() {
        let (_dir, mut app) = test_app();
        app.finish_project_scan();
        let (tx, rx) = mpsc::channel();
        let first = app.start_busy("restarting VM rust");
        let second = app.start_busy("stopping VM go");
        assert_eq!(app.wait_indicators().len(), 2);

        tx.send(ScanMessage::JobFinished(first)).unwrap();
        drain_scan(&mut app, &rx);
        let remaining: Vec<String> = app
            .wait_indicators()
            .into_iter()
            .map(|item| item.label)
            .collect();
        assert_eq!(remaining, vec!["stopping VM go"]);

        tx.send(ScanMessage::JobFinished(second)).unwrap();
        drain_scan(&mut app, &rx);
        assert!(app.wait_indicators().is_empty());
    }

    fn update_modal(vm: &str) -> hegn_tui_app::app::UpdateModalState {
        hegn_tui_app::app::UpdateModalState::from_state(
            vm,
            &hegn_agent::update::UpdateState::default(),
            false,
        )
    }

    #[test]
    fn drain_scan_update_progress_reaches_the_open_modal() {
        let (_dir, mut app) = test_app();
        let (tx, rx) = mpsc::channel();
        let mut modal = update_modal("demo");
        modal.checking = true;
        modal.loaded = false;
        app.modal = Some(Modal::Updates(modal));

        tx.send(ScanMessage::UpdateProgress {
            vm: "demo".into(),
            line: "  hegn-update: checking packages  ".into(),
        })
        .unwrap();
        let (_, effects, received) = drain_scan_tracking(&mut app, &rx);
        assert!(received);
        assert!(effects.is_empty(), "progress never emits effects");
        let Some(Modal::Updates(modal)) = &app.modal else {
            panic!("expected the update modal");
        };
        assert_eq!(
            modal.progress.as_deref(),
            Some("hegn-update: checking packages")
        );

        // Progress for another VM must not leak into this modal.
        tx.send(ScanMessage::UpdateProgress {
            vm: "other".into(),
            line: "other line".into(),
        })
        .unwrap();
        drain_scan_tracking(&mut app, &rx);
        let Some(Modal::Updates(modal)) = &app.modal else {
            panic!("expected the update modal");
        };
        assert_eq!(
            modal.progress.as_deref(),
            Some("hegn-update: checking packages")
        );
    }

    #[test]
    fn drain_scan_update_progress_without_modal_is_ignored() {
        let (_dir, mut app) = test_app();
        let (tx, rx) = mpsc::channel();
        tx.send(ScanMessage::UpdateProgress {
            vm: "demo".into(),
            line: "line".into(),
        })
        .unwrap();
        let (_, effects, received) = drain_scan_tracking(&mut app, &rx);
        assert!(received);
        assert!(effects.is_empty());
        assert!(app.modal.is_none());
    }

    #[test]
    fn drain_scan_update_check_finished_runs_the_handler_and_returns_effects() {
        let (_dir, mut app) = test_app();
        let (tx, rx) = mpsc::channel();
        let mut modal = update_modal("demo");
        modal.checking = true;
        modal.loaded = false;
        app.modal = Some(Modal::Updates(modal));
        app.pending_update_attach = Some(hegn_tui_app::app::PendingUpdateAttach {
            vm: "demo".into(),
            project: None,
            kind: hegn_tui_app::app::PendingAttachKind::Attach,
        });
        let state = hegn_agent::update::UpdateState {
            checked_at: Some(chrono::Utc::now()),
            ..hegn_agent::update::UpdateState::default()
        };

        tx.send(ScanMessage::UpdateCheckFinished {
            vm: "demo".into(),
            result: Ok(hegn_vm::manager::update::UpdateCheckOutcome {
                state: state.clone(),
                helper_ready: true,
                message: None,
            }),
        })
        .unwrap();
        let (_, effects, received) = drain_scan_tracking(&mut app, &rx);
        assert!(received);
        assert!(
            matches!(effects.as_slice(), [Effect::AttachVm { vm }] if vm == "demo"),
            "the handler's effects must reach effect dispatch: {effects:?}"
        );
        assert!(app.modal.is_none());
        assert_eq!(app.update_state_for("demo"), Some(&state));
    }

    #[test]
    fn drain_scan_update_apply_finished_refreshes_states() {
        let (_dir, mut app) = test_app();
        let (tx, rx) = mpsc::channel();
        let vm_cfg = hegn_config::vm::VmConfig {
            name: "demo".into(),
            ..hegn_config::vm::VmConfig::default()
        };
        hegn_config::vm::VmStore::new(&app.config)
            .save(&vm_cfg)
            .unwrap();
        let state = hegn_agent::update::UpdateState {
            checked_at: Some(chrono::Utc::now()),
            ..hegn_agent::update::UpdateState::default()
        };
        hegn_vm::manager::update_state::save(&app.config, &vm_cfg, &state).unwrap();

        let mut modal = update_modal("demo");
        modal.busy = true;
        app.modal = Some(Modal::Updates(modal));
        app.update_busy.insert("demo".into());

        tx.send(ScanMessage::UpdateApplyFinished {
            vm: "demo".into(),
            result: Ok(hegn_vm::manager::update::ApplyOutcome {
                vm: "demo".into(),
                dry_run: false,
                planned: Vec::new(),
                last_apply: None,
                backup: None,
                messages: vec!["updated 1 item".into()],
                rolled_back: false,
                ok: true,
                state: state.clone(),
            }),
        })
        .unwrap();
        let (_, effects, received) = drain_scan_tracking(&mut app, &rx);
        assert!(received);
        assert!(effects.is_empty());
        assert!(app.modal.is_none());
        assert!(!app.update_busy.contains("demo"));
        assert_eq!(
            app.update_state_for("demo"),
            Some(&state),
            "event loop refreshes persisted update states after an apply"
        );
        assert_eq!(
            toast(&app),
            ("updates applied to demo: updated 1 item", ToastLevel::Info)
        );
    }

    #[test]
    fn drain_scan_shell_dotfile_finished_reports_success_and_failure() {
        let (_dir, mut app) = test_app();
        let (tx, rx) = mpsc::channel();

        tx.send(ScanMessage::ShellDotfileFinished {
            vm: "rust".into(),
            result: Ok("/root/.bashrc (bash)".into()),
        })
        .unwrap();
        let (_, effects, received) = drain_scan_tracking(&mut app, &rx);
        assert!(received);
        assert!(effects.is_empty(), "no attach is held back: {effects:?}");
        let (text, level) = toast(&app);
        assert_eq!(level, ToastLevel::Info);
        assert!(text.contains("/root/.bashrc"), "{text}");

        let pending = hegn_tui_app::app::PendingUpdateAttach {
            vm: "rust".into(),
            project: None,
            kind: hegn_tui_app::app::PendingAttachKind::Attach,
        };
        app.pending_shell_dotfile_attach = Some(pending.clone());
        tx.send(ScanMessage::ShellDotfileFinished {
            vm: "rust".into(),
            result: Err("ssh upload failed".into()),
        })
        .unwrap();
        let (_, effects, received) = drain_scan_tracking(&mut app, &rx);
        assert!(received);
        assert!(
            effects.is_empty(),
            "the attach resumes on decision, never on the upload result: {effects:?}"
        );
        assert_eq!(app.pending_shell_dotfile_attach, Some(pending));
        let (text, level) = toast(&app);
        assert_eq!(level, ToastLevel::Error);
        assert!(text.contains("ssh upload failed"), "{text}");
    }

    #[test]
    fn drain_scan_queues_a_ready_file_manager_mount_for_the_event_loop() {
        let (_dir, mut app) = test_app();
        let (tx, rx) = mpsc::channel();
        tx.send(ScanMessage::FileManagerReady {
            vm: "rust".into(),
            mountpoint: PathBuf::from("/run/user/1000/hegn/mnt/rust"),
            target_path: PathBuf::from("/run/user/1000/hegn/mnt/rust/projects/demo"),
        })
        .unwrap();
        drain_scan(&mut app, &rx);
        let ready = app
            .take_pending_file_manager()
            .expect("a ready mount must be queued for the event loop");
        assert_eq!(ready.vm, "rust");
        assert_eq!(
            ready.mountpoint,
            PathBuf::from("/run/user/1000/hegn/mnt/rust")
        );
        assert_eq!(
            ready.target_path,
            PathBuf::from("/run/user/1000/hegn/mnt/rust/projects/demo")
        );
        assert!(app.take_pending_file_manager().is_none());
    }

    #[test]
    fn drain_scan_reports_a_file_manager_failure_with_an_error_modal() {
        let (_dir, mut app) = test_app();
        let (tx, rx) = mpsc::channel();
        tx.send(ScanMessage::FileManagerFailed {
            vm: "rust".into(),
            error: "sshfs failed to mount".into(),
        })
        .unwrap();
        drain_scan(&mut app, &rx);
        assert_eq!(
            toast(&app),
            (
                "file manager failed for rust: sshfs failed to mount",
                ToastLevel::Error
            )
        );
        assert!(matches!(
            app.modal,
            Some(Modal::Error { ref title, ref message, .. })
                if title == "File manager failed" && message.contains("sshfs failed to mount")
        ));
    }

    #[test]
    fn drain_scan_update_check_error_keeps_the_modal_open_with_the_error() {
        let (_dir, mut app) = test_app();
        let (tx, rx) = mpsc::channel();
        let mut modal = update_modal("demo");
        modal.checking = true;
        modal.loaded = false;
        app.modal = Some(Modal::Updates(modal));

        tx.send(ScanMessage::UpdateCheckFinished {
            vm: "demo".into(),
            result: Err("helper timeout".into()),
        })
        .unwrap();
        let (_, effects, received) = drain_scan_tracking(&mut app, &rx);
        assert!(received);
        assert!(effects.is_empty());
        let Some(Modal::Updates(modal)) = &app.modal else {
            panic!("expected the update modal to stay open");
        };
        assert!(!modal.checking);
        assert!(modal.loaded);
        assert_eq!(modal.error.as_deref(), Some("helper timeout"));
        assert_eq!(
            toast(&app),
            ("update check failed: helper timeout", ToastLevel::Error)
        );
    }

    #[test]
    fn drain_scan_update_apply_error_keeps_the_modal_open_with_the_error() {
        let (_dir, mut app) = test_app();
        let (tx, rx) = mpsc::channel();
        let mut modal = update_modal("demo");
        modal.busy = true;
        app.modal = Some(Modal::Updates(modal));
        app.update_busy.insert("demo".into());

        tx.send(ScanMessage::UpdateApplyFinished {
            vm: "demo".into(),
            result: Err("rollback failed".into()),
        })
        .unwrap();
        let (_, effects, received) = drain_scan_tracking(&mut app, &rx);
        assert!(received);
        assert!(effects.is_empty());
        assert!(!app.update_busy.contains("demo"));
        let Some(Modal::Updates(modal)) = &app.modal else {
            panic!("expected the update modal to stay open");
        };
        assert!(!modal.busy);
        assert_eq!(modal.error.as_deref(), Some("rollback failed"));
        assert_eq!(
            toast(&app),
            ("update apply failed: rollback failed", ToastLevel::Error)
        );
    }
}
