//! Execution of the state machine's [`Effect`]s against the host.
//!
//! This is the only place where the TUI performs blocking or privileged work
//! inline: everything long-running is delegated to [`super::jobs`]. Actions that
//! need the real terminal are wrapped in
//! [`with_suspended_terminal`](super::terminal::with_suspended_terminal) so raw
//! mode is restored even when they fail.
//!
//! Every host mutation goes through the same library APIs as the CLI
//! (`VmRegistry`, `VmManager`, `ProjectRegistry`, `WorkspaceService`,
//! `SnapshotStore`); the TUI never shells out to `hegn`.

use std::io::Stdout;
use std::path::Path;
use std::process::Command;
use std::sync::mpsc;

use anyhow::{Context, Result};
use ratatui::Terminal;
use ratatui::backend::CrosstermBackend;

use crate::App;
use crate::jobs::{
    CreateVmRequest, spawn_apply_shell_dotfile, spawn_apply_vm, spawn_assign_project,
    spawn_attach_ssh, spawn_attach_vm, spawn_clone, spawn_create_vm, spawn_delete_vm,
    spawn_fork_workspace, spawn_image_download, spawn_mount_vm, spawn_restore_snapshot, spawn_scan,
    spawn_set_primary, spawn_start_vm, spawn_stop_vm, spawn_suspend_vm, spawn_unassign_project,
    spawn_update_apply, spawn_update_check,
};
use crate::launch::launch_agent;
use crate::messages::ScanMessage;
use crate::terminal::with_suspended_terminal;
use hegn_config::Shell;
use hegn_config::vm::{SshUser, VmConfig, VmStore};
use hegn_project::{ProjectKind, ProjectRegistry};
use hegn_session::ssh::{SshIdentity, SshTarget, TitleGuard};
use hegn_tui_app::app::{Effect, PendingFileManager, ToastLevel};

/// Delete one dashboard project, routing registry-only External projects through
/// the domain helper and leaving clone/worktree removal to the VM surfaces.
pub(super) fn delete_project_entry(
    config: &hegn_config::Config,
    project: &Path,
    delete_files: bool,
) -> anyhow::Result<hegn_project::ProjectDeleteOutcome> {
    let canonical = project.canonicalize().ok();
    let registry = ProjectRegistry::load(&config.state_dir)?;
    let entry = canonical
        .as_deref()
        .and_then(|path| registry.find_by_path(path))
        .cloned();
    match entry {
        Some(entry) if entry.kind == ProjectKind::External => {
            hegn_project::delete_registered_project(config, &entry, delete_files)
        }
        Some(entry) => {
            anyhow::bail!(
                "project '{}' is a {}; delete it from the VM/workspace surface",
                entry.name,
                match entry.kind {
                    ProjectKind::Clone => "managed clone",
                    ProjectKind::Worktree => "worktree",
                    ProjectKind::External => unreachable!(),
                }
            )
        }
        None => hegn_project::delete_project(config, project, delete_files),
    }
}

/// One resolved interactive SSH session for the TUI.
#[derive(Debug)]
pub(super) struct SshSession {
    pub(super) target: SshTarget,
    pub(super) title: String,
    /// Login shell configured for the VM; drives shell-specific remote syntax.
    pub(super) shell: Shell,
}

/// Host terminal title for an external SSH session: `hegn: <vm> · <project>`.
pub(super) fn ssh_session_title(vm: &str, project: Option<&Path>) -> String {
    match project
        .and_then(Path::file_name)
        .and_then(|name| name.to_str())
    {
        Some(project) => format!("hegn: {vm} · {project}"),
        None => format!("hegn: {vm}"),
    }
}

/// Resolve a session record into an SSH target.
///
/// A record without the control address or the SSH user was written before
/// SSH support existed. The recorded endpoint is also checked against the VM's
/// current config, because a stale record could point at another VM's slot or
/// at an account the config no longer selects. Every mismatch is a hard error
/// with the serial recovery hint, never a silent fallback to the serial relay.
pub(super) fn ssh_session_from_record(
    config: &hegn_config::Config,
    vm: &str,
    record: &hegn_vm::manager::SessionRecord,
    project: Option<&Path>,
) -> Result<SshSession> {
    let vm_config = VmStore::new(config).load(vm).with_context(|| {
        format!(
            "cannot read the config for VM '{vm}'; {}",
            ssh_record_hint(vm)
        )
    })?;
    let (host, user) = validated_ssh_endpoint(config, &vm_config, record)?;

    let identity = SshIdentity::new(&config.vms_dir, vm);
    identity.load().with_context(|| {
        format!(
            "cannot open an SSH session to VM '{vm}'; use 'hegn attach --vm {vm} --serial' for the \
             serial console"
        )
    })?;

    let project = project
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or_else(|| {
            if record.project.as_os_str().is_empty() {
                record.workspace.as_path()
            } else {
                record.project.as_path()
            }
        });
    let env = hegn_session::ssh::GuestEnv {
        vm: vm.to_string(),
        project: project
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .filter(|name| !name.is_empty())
            .unwrap_or_default(),
        harness: record.harness,
        workspace: project.display().to_string(),
        herdr_bridge: config.launch.herdr_agent_bridge,
    };
    let target = SshTarget::new(
        vm,
        host,
        user,
        identity.key().to_path_buf(),
        identity.known_hosts().to_path_buf(),
    )?
    .with_env(env);
    Ok(SshSession {
        target,
        title: ssh_session_title(vm, Some(project)),
        shell: vm_config.shell,
    })
}

/// Trust a recorded endpoint only after it matches the VM's current config.
///
/// The control address must belong to the VM's TAP slot and the account must
/// be the one the config selects; otherwise the record is stale and must not
/// be used to reach a guest. This mirrors `session_ssh_endpoint` in the CLI;
/// keep the two rules in sync.
fn validated_ssh_endpoint(
    config: &hegn_config::Config,
    vm: &VmConfig,
    record: &hegn_vm::manager::SessionRecord,
) -> Result<(std::net::Ipv4Addr, String)> {
    let name = vm.name.as_str();
    let host = record.guest_ip.with_context(|| {
        format!(
            "VM '{name}' has no SSH address in its session record. {}",
            ssh_record_hint(name)
        )
    })?;
    let user = record
        .ssh_user
        .as_deref()
        .map(str::trim)
        .filter(|user| !user.is_empty())
        .with_context(|| {
            format!(
                "VM '{name}' has no SSH user in its session record. {}",
                ssh_record_hint(name)
            )
        })?;

    let recorded_user = SshUser::ALL
        .into_iter()
        .find(|candidate| candidate.as_str() == user)
        .with_context(|| {
            format!(
                "VM '{name}' records SSH user '{user}', which is not a hegn guest account. {}",
                ssh_record_hint(name)
            )
        })?;
    let expected_user = vm
        .effective_ssh_user(config.guest_credential_hardening)
        .with_context(|| {
            format!(
                "cannot resolve the SSH user for VM '{name}'. {}",
                ssh_record_hint(name)
            )
        })?;
    if recorded_user != expected_user {
        anyhow::bail!(
            "VM '{name}' records SSH user '{user}', but its config selects '{}'. {}",
            expected_user.as_str(),
            ssh_record_hint(name)
        );
    }

    let index = vm.network_index.with_context(|| {
        format!(
            "VM '{name}' has no control network slot in its config (network_index is unset). {}",
            ssh_record_hint(name)
        )
    })?;
    if index >= hegn_network::TAP_POOL {
        anyhow::bail!(
            "VM '{name}' has control network slot {index}, outside the {} slot pool. {}",
            hegn_network::TAP_POOL,
            ssh_record_hint(name)
        );
    }
    let expected_host = hegn_network::control_guest_ip(index);
    if host != expected_host {
        anyhow::bail!(
            "VM '{name}' records SSH address {host}, but control slot {index} owns \
             {expected_host}. {}",
            ssh_record_hint(name)
        );
    }
    Ok((host, user.to_string()))
}

fn ssh_record_hint(vm: &str) -> String {
    format!("Run 'hegn vm apply {vm}' and restart the VM, or use 'hegn attach --vm {vm} --serial'.")
}

/// Look up a running VM and resolve its interactive SSH target.
pub(super) fn prepare_ssh_session(
    config: &hegn_config::Config,
    vm: &str,
    project: Option<&Path>,
) -> Result<SshSession> {
    let registry = hegn_vm::registry::VmRegistry::new(config.clone());
    let manager = registry.manager_by_name(vm)?;
    if !manager.is_running() {
        anyhow::bail!(
            "VM '{vm}' is not running. Start it with 'hegn vm start {vm}', or attach the serial \
             console with 'hegn attach --vm {vm} --serial'."
        );
    }
    let record = manager.session().with_context(|| {
        format!(
            "VM '{vm}' has no session record. Run 'hegn vm apply {vm}' and restart the VM, or \
             use 'hegn attach --vm {vm} --serial'."
        )
    })?;
    ssh_session_from_record(config, vm, &record, project)
}

/// Return the remote command that starts an interactive shell in `guest_path`.
///
/// This mirrors the CLI's project-aware attach without pulling the CLI module
/// into the TUI. The shell-specific `cd` guard and `exec` syntax come from
/// `hegn_session::shell`, so bash, zsh and fish all get valid commands.
fn project_shell_command(shell: Shell, guest_path: &str) -> Option<String> {
    hegn_session::shell::session_command(shell, Some(guest_path), None)
}

/// Anchor a one-off SSH command in the guest project directory.
fn project_command(shell: Shell, guest_path: &str, command: &str) -> String {
    hegn_session::shell::cwd_command(shell, guest_path, Some(command))
}

/// Attach the Herdr agent hint implied by an unprefixed launch command.
///
/// Wrapped guest commands (`cd ... && <command>`) must be mapped before
/// wrapping, so the caller passes the raw launch command.
fn with_herdr_agent_hint(target: SshTarget, command: Option<&str>) -> SshTarget {
    let Some(agent) = command
        .map(str::trim)
        .filter(|command| !command.is_empty())
        .and_then(hegn_agent::launch::herdr_agent_for_command)
    else {
        return target;
    };
    target.with_herdr_agent(agent)
}

/// Hand the terminal to an external OpenSSH client and come back to the TUI.
///
/// This is the only external attach transport: the embedded TUI console stays
/// on the serial relay and is neither detached nor reattached here.
pub(super) fn attach_ssh_session(
    terminal: &mut Terminal<CrosstermBackend<Stdout>>,
    config: &hegn_config::Config,
    vm: &str,
    project: Option<&Path>,
    guest_path: Option<&str>,
    command: Option<&str>,
) -> Result<()> {
    let SshSession {
        target,
        title,
        shell,
    } = prepare_ssh_session(config, vm, project)?;
    let remote = match (
        guest_path,
        command.map(str::trim).filter(|command| !command.is_empty()),
    ) {
        (Some(path), Some(command)) => Some(project_command(shell, path, command)),
        (Some(path), None) => project_shell_command(shell, path),
        (None, Some(command)) => Some(command.to_string()),
        (None, None) => None,
    };
    let target = with_herdr_agent_hint(target, command);
    with_suspended_terminal(terminal, || {
        let _title = TitleGuard::set(&title)?;
        target.interactive_with_options(
            Path::new("ssh"),
            remote.as_deref(),
            config.launch.herdr_agent_bridge,
        )?;
        Ok(())
    })
}

pub(super) fn handle_effects(
    terminal: &mut Terminal<CrosstermBackend<Stdout>>,
    app: &mut App,
    effects: Vec<Effect>,
    scan_tx: &mpsc::Sender<ScanMessage>,
    _runtime: &tokio::runtime::Runtime,
    install_completions: crate::CompletionInstaller,
) -> Result<()> {
    for effect in effects {
        match effect {
            Effect::Quit => app.should_quit = true,
            Effect::RefreshProjects => {
                app.start_project_scan();
                spawn_scan(app.config.clone(), scan_tx.clone());
            }
            Effect::RefreshVms => app.refresh_vms(),
            Effect::DownloadImages => {
                let job = app.start_busy_download("downloading VM images");
                spawn_image_download(app.config.clone(), scan_tx.clone(), Vec::new(), Some(job));
            }
            Effect::SetupEnvironment => {
                let actions = hegn_diagnostics::doctor::setup_actions(&app.config);
                let mut notes = Vec::new();
                let mut failed = false;
                let mut modal =
                    hegn_tui_app::app::DoctorModal::new(hegn_diagnostics::doctor::run(&app.config));
                modal.setting_up = true;
                modal.downloading = actions.download_images;
                app.modal = Some(hegn_tui_app::app::Modal::Doctor(modal));
                app.toast("setting up hegn…", ToastLevel::Info);

                if actions.repair_permissions {
                    app.toast("repairing file permissions…", ToastLevel::Info);
                    match with_suspended_terminal(terminal, || {
                        hegn_diagnostics::doctor::repair_permissions(&app.config)
                    }) {
                        Ok(report) => notes.push(format!("permissions: {}", report.summary())),
                        Err(err) => {
                            failed = true;
                            notes.push(format!("permission repair failed: {err:#}"));
                        }
                    }
                }
                if actions.create_dirs {
                    match app.config.ensure_dirs() {
                        Ok(()) => notes.push("directories created".to_string()),
                        Err(err) => {
                            failed = true;
                            notes.push(format!("directory setup failed: {err:#}"));
                        }
                    }
                }
                if actions.init_config {
                    match app.config.write_default_if_missing() {
                        Ok(true) => notes.push("default config written".to_string()),
                        Ok(false) => {}
                        Err(err) => {
                            failed = true;
                            notes.push(format!("config setup failed: {err:#}"));
                        }
                    }
                }
                if actions.init_profiles {
                    match hegn_agent::profile::ProfileStore::new(&app.config).write_templates() {
                        Ok(paths) if !paths.is_empty() => {
                            notes.push(format!("{} profile template(s) written", paths.len()))
                        }
                        Ok(_) => {}
                        Err(err) => {
                            failed = true;
                            notes.push(format!("profile setup failed: {err:#}"));
                        }
                    }
                }
                if actions.configure_network {
                    app.toast("configuring the guarded network…", ToastLevel::Info);
                    let ports = app.config.endpoint_ports();
                    match with_suspended_terminal(terminal, || setup_network(&ports)) {
                        Ok(()) => notes
                            .push("guarded network configured; boot service enabled".to_string()),
                        Err(err) => {
                            failed = true;
                            notes.push(format!("network setup failed: {err:#}"));
                        }
                    }
                }
                if actions.install_shutdown_hook {
                    match hegn_diagnostics::doctor::install_shutdown_hook() {
                        Ok(report) => {
                            notes.push(format!(
                                "shutdown checkpoint installed at {}",
                                report.unit_path.display()
                            ));
                            notes.extend(report.warnings);
                        }
                        Err(err) => {
                            failed = true;
                            notes.push(format!("shutdown checkpoint setup failed: {err:#}"));
                        }
                    }
                }
                if actions.download_images {
                    let job = app.start_busy_download("downloading VM images");
                    spawn_image_download(app.config.clone(), scan_tx.clone(), notes, Some(job));
                } else {
                    let note = if notes.is_empty() {
                        "nothing to set up".to_string()
                    } else {
                        notes.join("; ")
                    };
                    app.show_doctor(hegn_diagnostics::doctor::run(&app.config), Some(note));
                }
                if failed && actions.download_images {
                    app.toast("some setup steps failed; see the doctor", ToastLevel::Error);
                }
            }
            Effect::OpenEditor(path) => {
                match with_suspended_terminal(terminal, || open_editor(&path)) {
                    Ok(()) => {
                        app.reload_after_edit();
                        app.toast("returned from editor", ToastLevel::Info);
                    }
                    Err(err) => app.toast(format!("editor failed: {err}"), ToastLevel::Error),
                }
            }
            Effect::OpenProfileEditor(harness) => {
                let store = hegn_agent::profile::ProfileStore::new(&app.config);
                let path = store.path(harness);
                if !path.is_file()
                    && let Err(err) = store.write_templates()
                {
                    app.toast(
                        format!("could not create profile template: {err:#}"),
                        ToastLevel::Error,
                    );
                    continue;
                }
                match with_suspended_terminal(terminal, || open_editor(&path)) {
                    Ok(()) => {
                        app.reload_after_edit();
                        app.reopen_global_config(
                            hegn_tui_app::form::ConfigPage::Profiles,
                            Some(format!("{} profile edited", harness.label())),
                        );
                    }
                    Err(err) => app.toast(format!("editor failed: {err}"), ToastLevel::Error),
                }
            }
            Effect::OpenLazygit(path) => {
                if let Err(err) = with_suspended_terminal(terminal, || open_lazygit(&path)) {
                    app.toast(format!("lazygit failed: {err}"), ToastLevel::Error);
                }
            }
            Effect::OpenVmFileManager { vm, guest_path } => {
                spawn_mount_vm(app.config.clone(), vm, guest_path, scan_tx.clone());
            }
            Effect::StartVm { vm, project } => {
                spawn_start_vm(app.config.clone(), vm, project, scan_tx.clone());
            }
            Effect::AttachVm { vm } => {
                spawn_attach_vm(app.config.clone(), vm, scan_tx.clone());
            }
            Effect::AttachSsh {
                vm,
                project,
                request,
            } => {
                app.pending_launch = None;
                spawn_attach_ssh(app.config.clone(), vm, project, request, scan_tx.clone());
            }
            Effect::ApplyVm { vm } => {
                let job = app.start_busy(format!("restarting VM {vm}"));
                spawn_apply_vm(app.config.clone(), vm, scan_tx.clone(), Some(job));
            }
            Effect::ApplyShellDotfile { vm, approved } => {
                app.toast(
                    format!("uploading shell dotfile to {vm}…"),
                    ToastLevel::Info,
                );
                spawn_apply_shell_dotfile(app.config.clone(), vm, approved, scan_tx.clone());
            }
            Effect::StopVm { vm } => {
                let job = app.start_busy(format!("stopping VM {vm}"));
                spawn_stop_vm(app.config.clone(), vm, scan_tx.clone(), Some(job));
            }
            Effect::SuspendVm { vm } => {
                let job = app.start_busy(format!("suspending VM {vm}"));
                spawn_suspend_vm(app.config.clone(), vm, scan_tx.clone(), Some(job));
            }
            Effect::DeleteVm { vm, delete_files } => {
                let job = app.start_busy(format!("deleting VM {vm}"));
                spawn_delete_vm(
                    app.config.clone(),
                    vm,
                    delete_files,
                    scan_tx.clone(),
                    Some(job),
                );
            }
            Effect::CreateVm {
                name,
                harness,
                shell,
                vcpus,
                memory_mib,
                profiles,
            } => {
                let job = app.start_busy(format!("creating VM {name}"));
                spawn_create_vm(
                    app.config.clone(),
                    CreateVmRequest {
                        name,
                        harness,
                        shell,
                        vcpus,
                        memory_mib,
                        profiles,
                    },
                    scan_tx.clone(),
                    Some(job),
                );
            }
            Effect::AssignProject {
                project,
                path,
                vm,
                read_only,
            } => {
                let job = app.start_busy(format!("assigning {project} to {vm}"));
                spawn_assign_project(
                    app.config.clone(),
                    project,
                    path,
                    vm,
                    read_only,
                    scan_tx.clone(),
                    Some(job),
                );
            }
            Effect::UnassignProject { project } => {
                let job = app.start_busy(format!("detaching {project}"));
                spawn_unassign_project(app.config.clone(), project, scan_tx.clone(), Some(job));
            }
            Effect::SetVmPrimary { vm, project } => {
                let job = app.start_busy(format!("setting {project} as primary"));
                spawn_set_primary(app.config.clone(), vm, project, scan_tx.clone(), Some(job));
            }
            Effect::ForkWorkspace { parent, name, mode } => {
                let job = app.start_busy(format!("forking {parent}"));
                spawn_fork_workspace(
                    app.config.clone(),
                    parent,
                    name,
                    mode,
                    scan_tx.clone(),
                    Some(job),
                );
            }
            Effect::CloneProject(plan) => {
                spawn_clone(plan, scan_tx.clone());
            }
            Effect::LaunchAgent { spec, vm, project } => {
                launch_agent(terminal, app, spec, vm, project)?;
            }
            Effect::AttachConsole { vm, project } => {
                app.pending_launch = None;
                let guest_path = project
                    .as_deref()
                    .and_then(|project| app.project_guest_path(project));
                let integration = app.config.launch.integration.resolve();
                let multiplexed = match integration {
                    hegn_config::launch::Integration::Herdr => {
                        if hegn_agent::launch::herdr_available() {
                            true
                        } else {
                            app.toast(
                                "herdr not found – attaching in this terminal",
                                ToastLevel::Warn,
                            );
                            false
                        }
                    }
                    hegn_config::launch::Integration::Tmux => true,
                    _ => false,
                };
                if multiplexed {
                    // The TUI keeps running; the tab/window owns the session.
                    // Validate the recorded SSH endpoint again right before
                    // opening a pane, so a VM that stopped meanwhile cannot
                    // leave a host shell in the project directory.
                    if let Err(err) = prepare_ssh_session(&app.config, &vm, project.as_deref()) {
                        let message = format!("attach to {vm} failed: {err:#}");
                        app.vm.note = None;
                        app.toast(message.clone(), ToastLevel::Error);
                        app.show_error("Attach failed", message);
                        continue;
                    }
                    match super::launch::attach_multiplexed(app, &vm, project.as_deref()) {
                        Ok(message) => app.toast(message, ToastLevel::Info),
                        Err(err) => {
                            let message = format!("attach to {vm} failed: {err:#}");
                            app.vm.note = None;
                            app.toast(message.clone(), ToastLevel::Error);
                            app.show_error("Attach failed", message);
                        }
                    }
                    continue;
                }
                // External sessions are SSH over the control TAP. The embedded
                // serial console is a separate transport and stays untouched;
                // there is no `ensure_console()` or reattach on this path.
                let config = app.config.clone();
                let result = attach_ssh_session(
                    terminal,
                    &config,
                    &vm,
                    project.as_deref(),
                    guest_path.as_deref(),
                    None,
                );
                // The event loop only writes the window title when it changes,
                // so restore it after the session cleared it.
                let _ = super::terminal::set_title(terminal, &app.window_title());
                match result {
                    Ok(()) => app.toast(
                        format!("returned from SSH session to {vm}"),
                        ToastLevel::Info,
                    ),
                    Err(err) => {
                        let message = format!("SSH attach to {vm} failed: {err:#}");
                        app.vm.note = None;
                        app.toast(message.clone(), ToastLevel::Error);
                        app.show_error("SSH attach failed", message);
                    }
                }
            }
            Effect::DeleteProject {
                project,
                delete_files,
            } => match delete_project_entry(&app.config, &project, delete_files) {
                Ok(outcome) => {
                    app.reload_state();
                    app.forget_project_locally(&project);
                    app.refresh_vms();
                    let files = if outcome.files_deleted {
                        "files deleted"
                    } else {
                        "files kept"
                    };
                    let vms = if outcome.vms.is_empty() {
                        String::new()
                    } else {
                        format!(" · removed {}", outcome.vms.join(", "))
                    };
                    app.toast(
                        format!("project {} deleted ({files}){vms}", project.display()),
                        ToastLevel::Info,
                    );
                }
                Err(err) => app.toast(format!("delete project failed: {err:#}"), ToastLevel::Error),
            },
            Effect::RestoreSnapshot(snapshot) => {
                let job = app.start_busy(format!("restoring {}", snapshot.name));
                spawn_restore_snapshot(app.config.clone(), snapshot, scan_tx.clone(), Some(job));
            }
            Effect::CheckUpdates { vm } => {
                spawn_update_check(app.config.clone(), vm, scan_tx.clone());
            }
            Effect::ApplyUpdates {
                vm,
                selection,
                package_scope,
                allow_major,
            } => {
                spawn_update_apply(
                    app.config.clone(),
                    vm,
                    selection,
                    package_scope,
                    allow_major,
                    scan_tx.clone(),
                );
            }
            Effect::InstallCompletions(shell) => match install_completions(shell) {
                Ok(report) => {
                    let target = hegn_shared::paths::contract_home(&report.path);
                    let message = match report.note {
                        Some(note) if report.shell == "zsh" => {
                            format!("installed zsh completions to {target} — {note}")
                        }
                        _ => format!("installed {} completions to {target}", report.shell),
                    };
                    app.toast(message, ToastLevel::Info);
                }
                Err(err) => app.show_error(
                    "Completion install failed",
                    format!("Could not install {} completions: {err:#}", shell.as_str()),
                ),
            },
        }
    }
    Ok(())
}

/// Open an already mounted VM path in the configured file manager.
///
/// Terminal file managers take over the terminal inside
/// [`with_suspended_terminal`] and always restore it afterwards; GUI managers
/// are spawned detached. Both outcomes surface as a toast, and failures also
/// open the error modal with the full chain.
pub(super) fn launch_vm_file_manager(
    terminal: &mut Terminal<CrosstermBackend<Stdout>>,
    app: &mut App,
    ready: PendingFileManager,
) {
    let manager = match hegn_vm::file_manager::FileManager::resolve(&app.config) {
        Ok(manager) => manager,
        Err(err) => {
            let message = format!("file manager failed for {}: {err:#}", ready.vm);
            app.toast(message.clone(), ToastLevel::Error);
            app.show_error("File manager failed", message);
            return;
        }
    };
    let result = if manager.is_tui {
        with_suspended_terminal(terminal, || manager.open(&ready.target_path))
    } else {
        manager.open(&ready.target_path)
    };
    match result {
        Ok(()) => app.toast(
            format!("opened {} in the file manager", ready.vm),
            ToastLevel::Info,
        ),
        Err(err) => {
            let message = format!("file manager failed for {}: {err:#}", ready.vm);
            app.toast(message.clone(), ToastLevel::Error);
            app.show_error("File manager failed", message);
        }
    }
}

fn open_editor(path: &Path) -> Result<()> {
    let editor = std::env::var("VISUAL")
        .or_else(|_| std::env::var("EDITOR"))
        .unwrap_or_else(|_| "vi".to_string());
    let status = editor_command(&editor, path)
        .with_context(|| format!("failed to launch editor '{editor}'"))?
        .status()
        .with_context(|| format!("failed to launch editor '{editor}'"))?;
    if !status.success() {
        anyhow::bail!("editor exited with {status}");
    }
    Ok(())
}

/// Build an editor invocation without going through a shell.
///
/// `$VISUAL`/`$EDITOR` conventionally hold a program plus optional arguments
/// (`code -w`). Splitting on ASCII whitespace and appending the path as the
/// last argument keeps shell metacharacters inert: they can only end up in an
/// argument or an unresolved program name, never as `/bin/sh` syntax.
fn editor_command(editor: &str, path: &Path) -> Result<Command> {
    let mut parts = editor.split_ascii_whitespace();
    let program = parts
        .next()
        .context("$VISUAL/$EDITOR does not name an editor")?;
    let mut command = Command::new(program);
    command.args(parts);
    command.arg(path);
    Ok(command)
}

fn setup_network(ports: &[u16]) -> Result<()> {
    let user = hegn_network::invoking_user()
        .context("could not determine the current user for TAP ownership")?;
    hegn_network::setup_with_privilege_and_persist(&user, ports, true)
}

fn open_lazygit(path: &Path) -> Result<()> {
    let status = Command::new("lazygit")
        .current_dir(path)
        .status()
        .context("failed to launch lazygit (is it installed?)")?;
    if !status.success() {
        anyhow::bail!("lazygit exited with {status}");
    }
    Ok(())
}

#[cfg(test)]
#[allow(clippy::field_reassign_with_default)]
mod tests {
    use super::*;
    use hegn_config::Config;
    use hegn_project::{ProjectEntry, ProjectKind, ProjectRegistry};

    fn config(dir: &Path) -> Config {
        let mut config = Config::default();
        config.projects_root = dir.join("projects");
        config.state_dir = dir.join("state");
        config.snapshots_dir = dir.join("snapshots");
        config.vms_dir = dir.join("vms");
        config.templates_dir = dir.join("templates");
        config.profiles_dir = dir.join("profiles");
        std::fs::create_dir_all(&config.projects_root).unwrap();
        config
    }

    fn write_vm_config(
        config: &Config,
        index: Option<u8>,
        user: Option<SshUser>,
    ) -> hegn_config::vm::VmConfig {
        let mut vm = hegn_config::vm::VmConfig::from_config(
            config,
            "rust",
            Some(hegn_config::Harness::Opencode),
        );
        vm.network_index = index;
        vm.ssh_user = user;
        VmStore::new(config).save(&vm).unwrap();
        vm
    }

    fn keygen_available() -> bool {
        std::process::Command::new("ssh-keygen")
            .arg("-V")
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .output()
            .is_ok()
    }

    fn session_record(
        project: &Path,
        guest_ip: Option<std::net::Ipv4Addr>,
        ssh_user: Option<&str>,
    ) -> hegn_vm::manager::SessionRecord {
        hegn_vm::manager::SessionRecord {
            project: project.to_path_buf(),
            workspace: project.to_path_buf(),
            vm: "rust".into(),
            harness: Some(hegn_config::Harness::Opencode),
            started_at: chrono::Utc::now(),
            vm_pid: 1,
            vm_binary: None,
            relay_pid: 0,
            virtiofs_pids: Vec::new(),
            profile_virtiofs_pid: 0,
            boot_args: String::new(),
            serial_log: None,
            membership: Vec::new(),
            guest_ip,
            ssh_user: ssh_user.map(str::to_string),
            resumed: false,
        }
    }

    #[test]
    fn ssh_session_title_uses_vm_and_project() {
        assert_eq!(
            ssh_session_title("rust", Some(Path::new("/projects/demo"))),
            "hegn: rust · demo"
        );
        assert_eq!(ssh_session_title("rust", None), "hegn: rust");
        assert_eq!(
            ssh_session_title("rust", Some(Path::new(""))),
            "hegn: rust",
            "an empty record project must not produce a dangling separator"
        );
    }

    #[test]
    fn editor_commands_are_split_without_a_shell() {
        let path = Path::new("/tmp/note.md");

        let command = editor_command("vi", path).unwrap();
        assert_eq!(command.get_program().to_string_lossy(), "vi");
        let args: Vec<String> = command
            .get_args()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect();
        assert_eq!(args, ["/tmp/note.md"]);

        let command = editor_command("code -w", path).unwrap();
        assert_eq!(command.get_program().to_string_lossy(), "code");
        let args: Vec<String> = command
            .get_args()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect();
        assert_eq!(args, ["-w", "/tmp/note.md"]);

        let command = editor_command("vi; rm -rf /", path).unwrap();
        assert_eq!(
            command.get_program().to_string_lossy(),
            "vi;",
            "shell metacharacters must stay inert parts of the program name"
        );

        assert!(editor_command("", path).is_err());
        assert!(editor_command("  \t", path).is_err());
    }

    #[test]
    fn project_commands_follow_the_configured_shell_syntax() {
        assert_eq!(
            project_command(Shell::Bash, "/projects/a b", "opencode"),
            "cd '/projects/a b' 2>/dev/null || { printf '%s\\n' 'hegn: /projects/a b is not available' >&2; }; opencode"
        );
        assert_eq!(
            project_shell_command(Shell::Bash, "/projects/demo").unwrap(),
            "cd /projects/demo 2>/dev/null || { printf '%s\\n' 'hegn: /projects/demo is not available' >&2; }; exec \"${SHELL:-/bin/sh}\" -l"
        );
        assert_eq!(
            project_command(Shell::Fish, "/projects/a b", "opencode"),
            "cd '/projects/a b' 2>/dev/null; or printf '%s\\n' 'hegn: /projects/a b is not available' >&2; opencode"
        );
        assert_eq!(
            project_shell_command(Shell::Fish, "/projects/demo").unwrap(),
            "cd /projects/demo 2>/dev/null; or printf '%s\\n' 'hegn: /projects/demo is not available' >&2; exec $SHELL -l"
        );
        assert_eq!(
            project_command(Shell::Zsh, "/projects/demo", "opencode"),
            project_command(Shell::Bash, "/projects/demo", "opencode")
        );
    }

    #[test]
    fn a_complete_record_resolves_to_an_ssh_target() {
        if !keygen_available() {
            eprintln!("skipping: ssh-keygen is not installed");
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let config = config(dir.path());
        write_vm_config(&config, Some(0), Some(SshUser::Hegn));
        SshIdentity::new(&config.vms_dir, "rust").ensure().unwrap();
        let record = session_record(
            Path::new("/projects/demo"),
            Some(std::net::Ipv4Addr::new(10, 214, 0, 2)),
            Some("hegn"),
        );

        let session = ssh_session_from_record(&config, "rust", &record, None).unwrap();

        assert_eq!(session.target.host, std::net::Ipv4Addr::new(10, 214, 0, 2));
        assert_eq!(session.target.user, "hegn");
        assert_eq!(
            session.target.key,
            config.vms_dir.join("rust/ssh/id_ed25519")
        );
        assert_eq!(
            session.target.known_hosts,
            config.vms_dir.join("rust/ssh/known_hosts")
        );
        assert!(session.target.env.herdr_bridge);
        assert_eq!(session.shell, Shell::Bash);
        assert_eq!(
            session.target.env.harness,
            Some(hegn_config::Harness::Opencode)
        );
        assert_eq!(session.title, "hegn: rust · demo");
    }

    #[test]
    fn ssh_session_carries_the_vm_configured_shell() {
        if !keygen_available() {
            eprintln!("skipping: ssh-keygen is not installed");
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let config = config(dir.path());
        let mut vm = write_vm_config(&config, Some(0), Some(SshUser::Hegn));
        vm.shell = Shell::Fish;
        VmStore::new(&config).save(&vm).unwrap();
        SshIdentity::new(&config.vms_dir, "rust").ensure().unwrap();
        let record = session_record(
            Path::new("/projects/demo"),
            Some(std::net::Ipv4Addr::new(10, 214, 0, 2)),
            Some("hegn"),
        );

        let session = ssh_session_from_record(&config, "rust", &record, None).unwrap();

        assert_eq!(session.shell, Shell::Fish);
    }

    #[test]
    fn ssh_session_bridge_flag_follows_config() {
        if !keygen_available() {
            eprintln!("skipping: ssh-keygen is not installed");
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let mut config = config(dir.path());
        config.launch.herdr_agent_bridge = false;
        write_vm_config(&config, Some(0), Some(SshUser::Hegn));
        SshIdentity::new(&config.vms_dir, "rust").ensure().unwrap();
        let record = session_record(
            Path::new("/projects/demo"),
            Some(std::net::Ipv4Addr::new(10, 214, 0, 2)),
            Some("hegn"),
        );

        let session = ssh_session_from_record(&config, "rust", &record, None).unwrap();

        assert!(!session.target.env.herdr_bridge);
    }

    #[test]
    fn launch_command_herdr_agent_comes_from_the_unprefixed_command() {
        let base = || {
            SshTarget::new(
                "rust",
                std::net::Ipv4Addr::new(10, 214, 0, 2),
                "root",
                std::path::PathBuf::from("/tmp/key"),
                std::path::PathBuf::from("/tmp/known_hosts"),
            )
            .unwrap()
        };

        assert_eq!(
            with_herdr_agent_hint(base(), Some("FOO=1 opencode --model x"))
                .herdr_agent
                .as_deref(),
            Some("opencode")
        );
        assert_eq!(
            with_herdr_agent_hint(base(), Some("claude -p"))
                .herdr_agent
                .as_deref(),
            Some("claude")
        );
        assert_eq!(
            with_herdr_agent_hint(base(), Some("cd /projects/demo && opencode")).herdr_agent,
            None,
            "wrapped guest commands must not be mapped"
        );
        assert_eq!(
            with_herdr_agent_hint(base(), Some("/bin/bash -l")).herdr_agent,
            None
        );
        assert_eq!(with_herdr_agent_hint(base(), None).herdr_agent, None);
    }

    #[test]
    fn a_selected_project_overrides_the_record_project() {
        if !keygen_available() {
            eprintln!("skipping: ssh-keygen is not installed");
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let config = config(dir.path());
        write_vm_config(&config, Some(0), Some(SshUser::Hegn));
        SshIdentity::new(&config.vms_dir, "rust").ensure().unwrap();
        let record = session_record(
            Path::new("/projects/disp"),
            Some(std::net::Ipv4Addr::new(10, 214, 0, 2)),
            Some("hegn"),
        );
        let selected = Path::new("/projects/q3link");

        let session = ssh_session_from_record(&config, "rust", &record, Some(selected)).unwrap();

        assert_eq!(session.title, "hegn: rust · q3link");
        assert_eq!(session.target.env.project, "q3link");
        assert_eq!(session.target.env.workspace, "/projects/q3link");
    }

    #[test]
    fn a_record_without_a_control_ip_is_a_hard_error_with_the_serial_hint() {
        let dir = tempfile::tempdir().unwrap();
        let config = config(dir.path());
        write_vm_config(&config, Some(0), None);
        let record = session_record(Path::new("/projects/demo"), None, Some("hegn"));

        let error = format!(
            "{:#}",
            ssh_session_from_record(&config, "rust", &record, None).unwrap_err()
        );

        assert!(error.contains("hegn attach --vm rust --serial"), "{error}");
        assert!(error.contains("hegn vm apply rust"), "{error}");
    }

    #[test]
    fn a_record_without_an_ssh_user_is_a_hard_error_with_the_serial_hint() {
        let dir = tempfile::tempdir().unwrap();
        let config = config(dir.path());
        write_vm_config(&config, Some(0), None);
        let record = session_record(
            Path::new("/projects/demo"),
            Some(std::net::Ipv4Addr::new(10, 214, 0, 2)),
            None,
        );

        let error = format!(
            "{:#}",
            ssh_session_from_record(&config, "rust", &record, None).unwrap_err()
        );

        assert!(error.contains("no SSH user"), "{error}");
        assert!(error.contains("hegn attach --vm rust --serial"), "{error}");
        assert!(error.contains("hegn vm apply rust"), "{error}");
    }

    #[test]
    fn a_missing_identity_points_at_apply_and_the_serial_console() {
        let dir = tempfile::tempdir().unwrap();
        let config = config(dir.path());
        write_vm_config(&config, Some(0), None);
        let record = session_record(
            Path::new("/projects/demo"),
            Some(std::net::Ipv4Addr::new(10, 214, 0, 2)),
            Some("root"),
        );

        let error = format!(
            "{:#}",
            ssh_session_from_record(&config, "rust", &record, None).unwrap_err()
        );

        assert!(error.contains("hegn attach --vm rust --serial"), "{error}");
        assert!(error.contains("hegn vm apply rust"), "{error}");
        assert!(!config.vms_dir.join("rust/ssh").exists());
    }

    #[test]
    fn legacy_projects_fall_back_to_the_workspace_title() {
        if !keygen_available() {
            eprintln!("skipping: ssh-keygen is not installed");
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let config = config(dir.path());
        write_vm_config(&config, Some(0), None);
        SshIdentity::new(&config.vms_dir, "rust").ensure().unwrap();
        let mut record = session_record(
            Path::new(""),
            Some(std::net::Ipv4Addr::new(10, 214, 0, 2)),
            Some("root"),
        );
        record.workspace = std::path::PathBuf::from("/projects/legacy");

        let session = ssh_session_from_record(&config, "rust", &record, None).unwrap();

        assert_eq!(session.title, "hegn: rust · legacy");
    }

    #[test]
    fn a_stale_control_address_is_a_hard_error_with_the_serial_hint() {
        let dir = tempfile::tempdir().unwrap();
        let config = config(dir.path());
        write_vm_config(&config, Some(0), None);
        let record = session_record(
            Path::new("/projects/demo"),
            Some(std::net::Ipv4Addr::new(10, 214, 0, 6)),
            Some("root"),
        );

        let error = format!(
            "{:#}",
            ssh_session_from_record(&config, "rust", &record, None).unwrap_err()
        );

        assert!(error.contains("control slot 0"), "{error}");
        assert!(error.contains("owns 10.214.0.2"), "{error}");
        assert!(error.contains("hegn attach --vm rust --serial"), "{error}");
        assert!(error.contains("hegn vm apply rust"), "{error}");
    }

    #[test]
    fn a_stale_ssh_user_is_a_hard_error_with_the_serial_hint() {
        let dir = tempfile::tempdir().unwrap();
        let config = config(dir.path());
        write_vm_config(&config, Some(0), Some(SshUser::Hegn));
        let record = session_record(
            Path::new("/projects/demo"),
            Some(std::net::Ipv4Addr::new(10, 214, 0, 2)),
            Some("root"),
        );

        let error = format!(
            "{:#}",
            ssh_session_from_record(&config, "rust", &record, None).unwrap_err()
        );

        assert!(error.contains("selects 'hegn'"), "{error}");
        assert!(error.contains("hegn attach --vm rust --serial"), "{error}");
        assert!(error.contains("hegn vm apply rust"), "{error}");
    }

    #[test]
    fn an_unknown_recorded_ssh_user_is_a_hard_error() {
        let dir = tempfile::tempdir().unwrap();
        let config = config(dir.path());
        write_vm_config(&config, Some(0), None);
        let record = session_record(
            Path::new("/projects/demo"),
            Some(std::net::Ipv4Addr::new(10, 214, 0, 2)),
            Some("nobody"),
        );

        let error = format!(
            "{:#}",
            ssh_session_from_record(&config, "rust", &record, None).unwrap_err()
        );

        assert!(error.contains("not a hegn guest account"), "{error}");
        assert!(error.contains("hegn attach --vm rust --serial"), "{error}");
    }

    #[test]
    fn a_vm_without_a_control_slot_is_a_hard_error_with_the_serial_hint() {
        let dir = tempfile::tempdir().unwrap();
        let config = config(dir.path());
        write_vm_config(&config, None, None);
        let record = session_record(
            Path::new("/projects/demo"),
            Some(std::net::Ipv4Addr::new(10, 214, 0, 2)),
            Some("root"),
        );

        let error = format!(
            "{:#}",
            ssh_session_from_record(&config, "rust", &record, None).unwrap_err()
        );

        assert!(error.contains("network_index is unset"), "{error}");
        assert!(error.contains("hegn attach --vm rust --serial"), "{error}");
        assert!(error.contains("hegn vm apply rust"), "{error}");
    }

    fn register(config: &Config, name: &str, path: &Path, kind: ProjectKind) -> ProjectEntry {
        let entry = ProjectEntry {
            name: name.into(),
            path: path.canonicalize().unwrap(),
            vm: None,
            read_only: false,
            kind,
            parent: None,
            managed: matches!(kind, ProjectKind::Clone),
            hidden: false,
            created_at: chrono::Utc::now(),
        };
        ProjectRegistry::load(&config.state_dir)
            .unwrap()
            .upsert(entry.clone())
            .unwrap();
        entry
    }

    #[test]
    fn outside_keep_files_unregisters_without_touching_files() {
        let dir = tempfile::tempdir().unwrap();
        let config = config(dir.path());
        let outside = dir.path().join("code/parser");
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(outside.join("README.md"), b"keep").unwrap();
        register(&config, "parser", &outside, ProjectKind::External);

        let outcome = delete_project_entry(&config, &outside, false).unwrap();

        assert!(!outcome.files_deleted);
        assert!(outside.join("README.md").is_file());
        assert!(
            ProjectRegistry::load(&config.state_dir)
                .unwrap()
                .get("parser")
                .is_none()
        );
    }

    #[test]
    fn outside_delete_files_removes_the_canonical_directory() {
        let dir = tempfile::tempdir().unwrap();
        let config = config(dir.path());
        let outside = dir.path().join("code/parser");
        std::fs::create_dir_all(&outside).unwrap();
        let canonical = outside.canonicalize().unwrap();
        register(&config, "parser", &outside, ProjectKind::External);

        let outcome = delete_project_entry(&config, &outside, true).unwrap();

        assert!(outcome.files_deleted);
        assert!(!canonical.exists());
        assert!(
            ProjectRegistry::load(&config.state_dir)
                .unwrap()
                .get("parser")
                .is_none()
        );
    }

    #[test]
    fn unsafe_registry_path_is_refused_and_stays_registered() {
        let dir = tempfile::tempdir().unwrap();
        let config = config(dir.path());
        register(&config, "root", Path::new("/"), ProjectKind::External);

        let err = delete_project_entry(&config, Path::new("/"), true)
            .unwrap_err()
            .to_string();

        assert!(err.contains("refusing"), "{err}");
        assert!(
            ProjectRegistry::load(&config.state_dir)
                .unwrap()
                .get("root")
                .is_some(),
            "a refused delete must keep the registry entry"
        );
        assert!(Path::new("/").is_dir());
    }

    #[test]
    fn picker_delete_keeps_the_existing_keep_files_behaviour() {
        let dir = tempfile::tempdir().unwrap();
        let config = config(dir.path());
        let picker = config.projects_root.join("demo");
        std::fs::create_dir_all(&picker).unwrap();
        std::fs::write(picker.join("README.md"), b"keep").unwrap();
        register(&config, "demo", &picker, ProjectKind::External);

        let outcome = delete_project_entry(&config, &picker, false).unwrap();

        assert!(!outcome.files_deleted);
        assert!(picker.join("README.md").is_file());
        assert!(
            ProjectRegistry::load(&config.state_dir)
                .unwrap()
                .get("demo")
                .is_none()
        );
    }

    #[test]
    fn clone_registered_paths_are_left_to_the_workspace_surfaces() {
        let dir = tempfile::tempdir().unwrap();
        let config = config(dir.path());
        let clone = config.vms_dir.join("rust/workspaces/parser-fix");
        std::fs::create_dir_all(&clone).unwrap();
        register(&config, "parser-fix", &clone, ProjectKind::Clone);

        let err = delete_project_entry(&config, &clone, false)
            .unwrap_err()
            .to_string();

        assert!(err.contains("VM/workspace surface"), "{err}");
        assert!(clone.is_dir());
        assert!(
            ProjectRegistry::load(&config.state_dir)
                .unwrap()
                .get("parser-fix")
                .is_some()
        );
    }
}
