//! Background workers for project scans, images, VM lifecycle and provisioning.
//!
//! Every `spawn_*` function moves blocking host work onto a named thread and
//! reports back over a [`ScanMessage`] channel. Keep the thread boundaries here:
//! the event loop must stay responsive while a scan, download, fork or VM start
//! is in flight, and a worker failure must never take the TUI down with it.
//!
//! Membership, VM and snapshot mutations go through the same library APIs the
//! CLI uses (`VmRegistry`, `VmManager`, `ProjectRegistry`, `WorkspaceService`);
//! the TUI never shells out to `hegn`.

use std::path::PathBuf;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use crate::messages::ScanMessage;
use hegn_agent::provision::{ProvisionEvent, ProvisionPlan, ProvisionWatcher};
use hegn_agent::update::{CheckSource, PackageScope, UpdateCategory};
use hegn_config::vm::{VmConfig, VmStore};
use hegn_config::{Config, Harness, Shell};
use hegn_project as project;
use hegn_project::{
    ClonePlan, ProjectKind, ProjectRegistry, assign_project_detailed, unassign_project,
};
use hegn_project::{ForkMode, WorkspaceService};
use hegn_session::snapshot::SnapshotMeta;
use hegn_tui_app::app::ToastLevel;
use hegn_vm::manager::update::ApplyOptions;
use hegn_vm::registry::VmRegistry;

/// Sends [`ScanMessage::JobFinished`] when a background worker exits or fails
/// to spawn, so the UI wait indicator never leaks on panics or early returns.
struct JobGuard {
    id: Option<u64>,
    tx: mpsc::Sender<ScanMessage>,
}

impl JobGuard {
    fn new(id: Option<u64>, tx: mpsc::Sender<ScanMessage>) -> Self {
        Self { id, tx }
    }
}

impl Drop for JobGuard {
    fn drop(&mut self) {
        if let Some(id) = self.id {
            let _ = self.tx.send(ScanMessage::JobFinished(id));
        }
    }
}

/// Sends a fallback failure message if a worker panics before reporting its
/// normal result. Workers that drive UI state directly (start, attach, clone)
/// use this so a panic cannot leave a wait indicator or half-started state
/// behind.
struct CompletionGuard {
    fallback: Option<ScanMessage>,
    tx: mpsc::Sender<ScanMessage>,
}

impl CompletionGuard {
    fn new(fallback: ScanMessage, tx: mpsc::Sender<ScanMessage>) -> Self {
        Self {
            fallback: Some(fallback),
            tx,
        }
    }

    /// Send the worker's real result and stop treating the exit as a panic.
    fn finish(&mut self, message: ScanMessage) {
        self.fallback = None;
        let _ = self.tx.send(message);
    }
}

impl Drop for CompletionGuard {
    fn drop(&mut self) {
        if let Some(message) = self.fallback.take() {
            let _ = self.tx.send(message);
        }
    }
}

pub(super) fn spawn_scan(config: Config, tx: mpsc::Sender<ScanMessage>) {
    let thread_tx = tx.clone();
    let spawned = std::thread::Builder::new()
        .name("hegn-project-scan".into())
        .spawn(move || {
            let protected = config.protected_paths();
            match project::discover_protected(&config.projects_root, &protected) {
                Ok(projects) => {
                    let _ = thread_tx.send(ScanMessage::Projects(projects));
                }
                Err(err) => {
                    let _ = thread_tx.send(ScanMessage::Error(err.to_string()));
                }
            }
        });
    if let Err(err) = spawned {
        let _ = tx.send(ScanMessage::Error(format!(
            "could not start project scanner: {err}"
        )));
    }
}

pub(super) fn spawn_clone(plan: ClonePlan, tx: mpsc::Sender<ScanMessage>) {
    let thread_tx = tx.clone();
    let spawned = std::thread::Builder::new()
        .name("hegn-clone".into())
        .spawn(move || {
            let mut result_guard = CompletionGuard::new(
                ScanMessage::CloneFailed(
                    "clone worker stopped unexpectedly before reporting a result".into(),
                ),
                thread_tx,
            );
            match project::execute_clone(&plan) {
                Ok(outcome) => {
                    result_guard.finish(ScanMessage::CloneReady {
                        path: outcome.path,
                        report: outcome.report,
                    });
                }
                Err(err) => {
                    result_guard.finish(ScanMessage::CloneFailed(format!("{err:#}")));
                }
            }
        });
    if let Err(err) = spawned {
        let _ = tx.send(ScanMessage::CloneFailed(format!(
            "could not start the clone worker: {err}"
        )));
    }
}

pub(super) fn spawn_image_download(
    config: Config,
    tx: mpsc::Sender<ScanMessage>,
    setup_notes: Vec<String>,
    job: Option<u64>,
) {
    let guard = JobGuard::new(job, tx.clone());
    let thread_tx = tx.clone();
    let spawned = std::thread::Builder::new()
        .name("hegn-images".into())
        .spawn(move || {
            let _guard = guard;
            let progress_tx = thread_tx.clone();
            let result =
                hegn_images::download_missing_with_progress(&config, false, &mut |progress| {
                    let _ = progress_tx.send(ScanMessage::DownloadProgress(progress));
                });
            let report = hegn_diagnostics::doctor::run(&config);
            let mut note = setup_notes;
            note.push(match result {
                Ok(_) => "VM images downloaded and verified".to_string(),
                Err(err) => format!("image download failed: {err:#}"),
            });
            let _ = thread_tx.send(ScanMessage::Doctor {
                report,
                note: Some(note.join("; ")),
            });
        });
    if let Err(err) = spawned {
        let _ = tx.send(ScanMessage::Error(format!(
            "could not start image download: {err}"
        )));
    }
}

pub(super) fn spawn_attach_vm(config: Config, vm: String, tx: mpsc::Sender<ScanMessage>) {
    let thread_tx = tx.clone();
    let spawned = std::thread::Builder::new()
        .name("hegn-attach-vm".into())
        .spawn(move || {
            let mut result_guard = CompletionGuard::new(
                ScanMessage::StartFailed(
                    "attach worker stopped unexpectedly before reporting a result".into(),
                ),
                thread_tx.clone(),
            );
            let registry = VmRegistry::new(config);
            let harness = registry
                .store()
                .load(&vm)
                .map(|config| config.harness)
                .unwrap_or_default();
            let warning = registry
                .manager_by_name(&vm)
                .ok()
                .and_then(|manager| manager.membership_warning());
            if let Some(warning) = warning {
                let _ = thread_tx.send(ScanMessage::VmsChanged {
                    note: warning,
                    level: ToastLevel::Warn,
                });
            }
            let result = registry
                .manager_by_name(&vm)
                .and_then(|manager| manager.ensure_console());
            match result {
                Ok(console) => {
                    result_guard.finish(ScanMessage::Started {
                        console: Box::new(console),
                        branch: None,
                        harness,
                        started: false,
                    });
                }
                Err(err) => {
                    result_guard.finish(ScanMessage::StartFailed(err.to_string()));
                }
            }
        });
    if let Err(err) = spawned {
        let _ = tx.send(ScanMessage::StartFailed(format!(
            "could not start the attach thread: {err}"
        )));
    }
}

pub(super) fn spawn_attach_ssh(
    config: Config,
    vm: String,
    project: Option<PathBuf>,
    request: u64,
    tx: mpsc::Sender<ScanMessage>,
) {
    let thread_tx = tx.clone();
    let thread_vm = vm.clone();
    let thread_project = project.clone();
    let spawned = std::thread::Builder::new()
        .name("hegn-attach-ssh".into())
        .spawn(move || {
            let mut result_guard = CompletionGuard::new(
                ScanMessage::SshFailed {
                    vm: thread_vm.clone(),
                    error: "SSH attach worker stopped unexpectedly before reporting a result"
                        .into(),
                    request,
                },
                thread_tx.clone(),
            );
            let registry = VmRegistry::new(config);
            let manager = match registry.manager_by_name(&thread_vm) {
                Ok(manager) => manager,
                Err(err) => {
                    result_guard.finish(ScanMessage::SshFailed {
                        vm: thread_vm.clone(),
                        error: err.to_string(),
                        request,
                    });
                    return;
                }
            };
            if let Some(warning) = manager.membership_warning() {
                let _ = thread_tx.send(ScanMessage::VmsChanged {
                    note: warning,
                    level: ToastLevel::Warn,
                });
            }
            match manager.ensure_ssh_ready() {
                Ok(()) => {
                    result_guard.finish(ScanMessage::SshReady {
                        vm: thread_vm,
                        project: thread_project,
                        request,
                    });
                }
                Err(err) => {
                    result_guard.finish(ScanMessage::SshFailed {
                        vm: thread_vm.clone(),
                        error: format!("{err:#}"),
                        request,
                    });
                }
            }
        });
    if let Err(err) = spawned {
        let _ = tx.send(ScanMessage::SshFailed {
            vm,
            error: format!("could not start the SSH attach thread: {err}"),
            request,
        });
    }
}

/// Mount a running VM's guest filesystem over SSHFS in a worker.
///
/// Reports [`ScanMessage::FileManagerReady`] with the resolved host target path
/// or [`ScanMessage::FileManagerFailed`] when the VM is stopped, not mounted or
/// the mount fails. The event loop owns launching the configured file manager
/// so terminal handoff never happens on a worker thread.
pub(super) fn spawn_mount_vm(
    config: Config,
    vm: String,
    guest_path: Option<String>,
    tx: mpsc::Sender<ScanMessage>,
) {
    let thread_tx = tx.clone();
    let thread_vm = vm.clone();
    let spawned = std::thread::Builder::new()
        .name("hegn-mount-vm".into())
        .spawn(move || {
            let mut guard = CompletionGuard::new(
                ScanMessage::FileManagerFailed {
                    vm: thread_vm.clone(),
                    error: "file manager worker stopped unexpectedly before reporting a result"
                        .into(),
                },
                thread_tx.clone(),
            );
            let result = (|| -> anyhow::Result<_> {
                let store = VmStore::new(&config);
                let vm_config = store.load(&thread_vm)?;
                let manager = VmRegistry::new(config.clone()).manager(vm_config.clone())?;
                if !manager.is_running() {
                    anyhow::bail!("VM '{thread_vm}' is not running; start it first");
                }
                let mountpoint = hegn_vm::manager::mount::mount_vm(&config, &vm_config)?;
                let target_path =
                    hegn_vm::manager::resolve_open_path(&mountpoint, guest_path.as_deref())?;
                Ok((mountpoint, target_path))
            })();
            match result {
                Ok((mountpoint, target_path)) => {
                    guard.finish(ScanMessage::FileManagerReady {
                        vm: thread_vm,
                        mountpoint,
                        target_path,
                    });
                }
                Err(err) => {
                    guard.finish(ScanMessage::FileManagerFailed {
                        vm: thread_vm,
                        error: format!("{err:#}"),
                    });
                }
            }
        });
    if let Err(err) = spawned {
        let _ = tx.send(ScanMessage::FileManagerFailed {
            vm,
            error: format!("could not start the file manager thread: {err}"),
        });
    }
}

/// Check `vm` for guest updates in a worker.
///
/// Progress lines are forwarded as [`ScanMessage::UpdateProgress`] and the
/// outcome (or a start/panic failure) is reported as
/// [`ScanMessage::UpdateCheckFinished`]. No global busy job is registered: the
/// update modal owns its spinner.
pub(super) fn spawn_update_check(config: Config, vm: String, tx: mpsc::Sender<ScanMessage>) {
    let thread_tx = tx.clone();
    let thread_vm = vm.clone();
    let spawned = std::thread::Builder::new()
        .name("hegn-update-check".into())
        .spawn(move || {
            let mut guard = CompletionGuard::new(
                ScanMessage::UpdateCheckFinished {
                    vm: thread_vm.clone(),
                    result: Err("update check worker stopped unexpectedly".into()),
                },
                thread_tx.clone(),
            );
            let result = (|| -> anyhow::Result<_> {
                let registry = VmRegistry::new(config);
                let manager = registry.manager_by_name(&thread_vm)?;
                let progress_tx = thread_tx.clone();
                let progress_vm = thread_vm.clone();
                manager.update_check_with_progress(CheckSource::Manual, &mut |line| {
                    let _ = progress_tx.send(ScanMessage::UpdateProgress {
                        vm: progress_vm.clone(),
                        line: line.to_string(),
                    });
                })
            })()
            .map_err(|err| format!("{err:#}"));
            guard.finish(ScanMessage::UpdateCheckFinished {
                vm: thread_vm,
                result,
            });
        });
    if let Err(err) = spawned {
        let _ = tx.send(ScanMessage::UpdateCheckFinished {
            vm,
            result: Err(format!("could not start the update check thread: {err}")),
        });
    }
}

/// Apply selected updates to `vm` in a worker.
///
/// Mirrors [`spawn_update_check`]: progress goes out as
/// [`ScanMessage::UpdateProgress`] and the result as
/// [`ScanMessage::UpdateApplyFinished`].
pub(super) fn spawn_update_apply(
    config: Config,
    vm: String,
    selection: Vec<UpdateCategory>,
    package_scope: PackageScope,
    allow_major: bool,
    tx: mpsc::Sender<ScanMessage>,
) {
    let thread_tx = tx.clone();
    let thread_vm = vm.clone();
    let spawned = std::thread::Builder::new()
        .name("hegn-update-apply".into())
        .spawn(move || {
            let mut guard = CompletionGuard::new(
                ScanMessage::UpdateApplyFinished {
                    vm: thread_vm.clone(),
                    result: Err("update apply worker stopped unexpectedly".into()),
                },
                thread_tx.clone(),
            );
            let options = ApplyOptions {
                selection,
                package_scope,
                allow_major,
                dry_run: false,
            };
            let result = (|| -> anyhow::Result<_> {
                let registry = VmRegistry::new(config);
                let manager = registry.manager_by_name(&thread_vm)?;
                let progress_tx = thread_tx.clone();
                let progress_vm = thread_vm.clone();
                manager.update_apply_with_progress(options, &mut |line| {
                    let _ = progress_tx.send(ScanMessage::UpdateProgress {
                        vm: progress_vm.clone(),
                        line: line.to_string(),
                    });
                })
            })()
            .map_err(|err| format!("{err:#}"));
            guard.finish(ScanMessage::UpdateApplyFinished {
                vm: thread_vm,
                result,
            });
        });
    if let Err(err) = spawned {
        let _ = tx.send(ScanMessage::UpdateApplyFinished {
            vm,
            result: Err(format!("could not start the update apply thread: {err}")),
        });
    }
}

/// How long the shell dotfile upload worker waits for the attach-started VM to
/// reach the running state.
///
/// The resumed attach may wait up to two minutes for a competing start lock
/// (`START_LOCK_TIMEOUT`) and then restore a snapshot or cold-boot the VM, so
/// 300 s covers the lock wait plus a slow start. Once running, a cold boot may
/// wait up to 180 s for cloud-init and the manager's SSH probe adds its own
/// 120 s deadline, so the whole wait is bounded at roughly 600 s.
const SHELL_DOTFILE_BOOT_TIMEOUT: Duration = Duration::from_secs(300);

/// Upload the host shell dotfile to `vm` and record it as applied.
///
/// The resumed attach owns booting a stopped VM (so its provisioning progress
/// and auto-launch still happen); this worker never starts a VM itself. It
/// waits up to [`SHELL_DOTFILE_BOOT_TIMEOUT`] for the attach-started VM to be
/// running, then for SSH to accept connections, and uploads in the background.
/// The result (or a failure to start the worker) is reported as
/// [`ScanMessage::ShellDotfileFinished`].
pub(super) fn spawn_apply_shell_dotfile(
    config: Config,
    vm: String,
    approved: hegn_agent::shell_dotfiles::PendingShellDotfile,
    tx: mpsc::Sender<ScanMessage>,
) {
    let thread_tx = tx.clone();
    let thread_vm = vm.clone();
    let spawned = std::thread::Builder::new()
        .name("hegn-shell-dotfile".into())
        .spawn(move || {
            let mut guard = CompletionGuard::new(
                ScanMessage::ShellDotfileFinished {
                    vm: thread_vm.clone(),
                    result: Err(
                        "shell dotfile upload worker stopped unexpectedly before reporting a result"
                            .into(),
                    ),
                },
                thread_tx.clone(),
            );
            let result = (|| -> anyhow::Result<String> {
                let vm_config = VmStore::new(&config).load(&thread_vm)?;
                let manager = VmRegistry::new(config.clone()).manager(vm_config)?;
                // The attach effect resumed together with this upload starts a
                // stopped VM. Never boot the VM here: that would race the
                // attach and bypass provisioning progress and auto-launch.
                manager
                    .wait_for_ssh_running(SHELL_DOTFILE_BOOT_TIMEOUT)
                    .map_err(|err| {
                        anyhow::anyhow!("{err:#}; attach the VM and apply the shell dotfile again")
                    })?;
                let record = manager
                    .session()
                    .ok_or_else(|| anyhow::anyhow!("VM '{}' has no session record", thread_vm))?;
                let session =
                    crate::effects::ssh_session_from_record(&config, &thread_vm, &record, None)?;
                // Reload the VM config after the wait so the approved shell,
                // user and target are verified against the current vm.toml.
                let vm_config = VmStore::new(&config).load(&thread_vm)?;
                let change = hegn_agent::shell_dotfiles::upload_approved_and_mark(
                    &config,
                    &vm_config,
                    &session.target,
                    &approved,
                )?;
                Ok(format!("{} ({})", change.target, change.shell.label()))
            })()
            .map_err(|err| format!("{err:#}"));
            guard.finish(ScanMessage::ShellDotfileFinished {
                vm: thread_vm,
                result,
            });
        });
    if let Err(err) = spawned {
        let _ = tx.send(ScanMessage::ShellDotfileFinished {
            vm,
            result: Err(format!("could not start the shell dotfile thread: {err}")),
        });
    }
}

/// Restore a snapshot in a worker and report the reattached console back.
///
/// `VmManager::restore_snapshot` is async and can take a while; it must never
/// run on the UI thread.
pub(super) fn spawn_restore_snapshot(
    config: Config,
    snapshot: SnapshotMeta,
    tx: mpsc::Sender<ScanMessage>,
    job: Option<u64>,
) {
    let guard = JobGuard::new(job, tx.clone());
    let thread_tx = tx.clone();
    let snapshot_name = snapshot.name.clone();
    let spawned = std::thread::Builder::new()
        .name("hegn-restore-snapshot".into())
        .spawn(move || {
            let _guard = guard;
            let failed = |error: String| {
                let _ = thread_tx.send(ScanMessage::SnapshotRestoreFailed(error));
            };
            let registry = VmRegistry::new(config.clone());
            let Some(vm_name) = snapshot.vm().map(str::to_string) else {
                failed(format!("snapshot {} has no VM", snapshot.name));
                return;
            };
            let vm = match registry.store().load(&vm_name) {
                Ok(vm) => vm,
                Err(err) => {
                    failed(format!("{err:#}"));
                    return;
                }
            };
            let manager = match registry.manager(vm) {
                Ok(manager) => manager,
                Err(err) => {
                    failed(format!("{err:#}"));
                    return;
                }
            };
            let runtime = match tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            {
                Ok(runtime) => runtime,
                Err(err) => {
                    failed(format!("could not build the restore runtime: {err}"));
                    return;
                }
            };
            match runtime.block_on(manager.restore_snapshot(&snapshot)) {
                Ok(()) => match manager.attach_console() {
                    Ok(console) => {
                        let _ = thread_tx.send(ScanMessage::SnapshotRestored {
                            console: Box::new(console),
                            snapshot: snapshot_name,
                        });
                    }
                    Err(err) => failed(format!(
                        "snapshot {snapshot_name} restored, but console attach failed: {err}"
                    )),
                },
                Err(err) => failed(format!("{err:#}")),
            }
        });
    if let Err(err) = spawned {
        let _ = tx.send(ScanMessage::SnapshotRestoreFailed(format!(
            "could not start the snapshot restore worker: {err}"
        )));
    }
}

pub(super) fn spawn_start_vm(
    config: Config,
    vm: String,
    project: Option<PathBuf>,
    tx: mpsc::Sender<ScanMessage>,
) {
    let thread_tx = tx.clone();
    let spawned = std::thread::Builder::new()
        .name("hegn-start-vm".into())
        .spawn(move || {
            let mut result_guard = CompletionGuard::new(
                ScanMessage::StartFailed(format!(
                    "VM {vm} start worker stopped unexpectedly before reporting a result"
                )),
                thread_tx.clone(),
            );
            let registry = VmRegistry::new(config.clone());
            let manager = match registry.manager_by_name(&vm) {
                Ok(manager) => manager,
                Err(err) => {
                    result_guard.finish(ScanMessage::StartFailed(err.to_string()));
                    return;
                }
            };
            let harness = manager.vm().harness;
            let plan = ProvisionPlan::for_vm(&config, manager.vm()).ok();
            let was_running = manager.is_running();
            let started = if was_running {
                manager.status().ok()
            } else {
                match manager.start() {
                    Ok(report) => Some(report),
                    Err(err) => {
                        result_guard.finish(ScanMessage::StartFailed(err.to_string()));
                        return;
                    }
                }
            };
            let warning = manager.membership_warning();
            if let Some(warning) = warning {
                let _ = thread_tx.send(ScanMessage::VmsChanged {
                    note: warning,
                    level: ToastLevel::Warn,
                });
            }
            if let (Some(report), Some(plan)) = (&started, plan)
                && let Some(log) = &report.serial_log
            {
                spawn_provision_watch(log.clone(), plan, thread_tx.clone());
            }
            match manager.attach_console() {
                Ok(console) => {
                    let branch = project.as_ref().and_then(|project| {
                        (config.auto_branch && project::read_git_summary(project).is_repo).then(
                            || {
                                project::create_session_branch(project)
                                    .map_err(|err| err.to_string())
                            },
                        )
                    });
                    result_guard.finish(ScanMessage::Started {
                        console: Box::new(console),
                        branch,
                        harness,
                        started: !was_running,
                    });
                }
                Err(err) => {
                    result_guard.finish(ScanMessage::StartFailed(err.to_string()));
                }
            }
        });
    if let Err(err) = spawned {
        let _ = tx.send(ScanMessage::StartFailed(format!(
            "could not start the VM start thread: {err}"
        )));
    }
}

pub(super) fn spawn_stop_vm(
    config: Config,
    vm: String,
    tx: mpsc::Sender<ScanMessage>,
    job: Option<u64>,
) {
    spawn_lifecycle(config, vm, Lifecycle::Stop, tx, job);
}

/// Checkpoint, stop and record `suspended.json` so `hegn attach` can restore
/// the VM. Used when the user quits the TUI with a snapshot.
pub(super) fn spawn_suspend_vm(
    config: Config,
    vm: String,
    tx: mpsc::Sender<ScanMessage>,
    job: Option<u64>,
) {
    spawn_lifecycle(config, vm, Lifecycle::Suspend, tx, job);
}

pub(super) fn spawn_apply_vm(
    config: Config,
    vm: String,
    tx: mpsc::Sender<ScanMessage>,
    job: Option<u64>,
) {
    spawn_lifecycle(config, vm, Lifecycle::Apply, tx, job);
}

#[derive(Clone, Copy)]
enum Lifecycle {
    Stop,
    Suspend,
    Apply,
}

fn spawn_lifecycle(
    config: Config,
    vm: String,
    operation: Lifecycle,
    tx: mpsc::Sender<ScanMessage>,
    job: Option<u64>,
) {
    let guard = JobGuard::new(job, tx.clone());
    let thread_tx = tx.clone();
    let spawn_vm = vm.clone();
    let spawned = std::thread::Builder::new()
        .name("hegn-vm-lifecycle".into())
        .spawn(move || {
            let _guard = guard;
            let registry = VmRegistry::new(config);
            match operation {
                Lifecycle::Stop | Lifecycle::Suspend => {
                    let result = match operation {
                        Lifecycle::Stop => registry.stop(&vm),
                        _ => registry.manager_by_name(&vm).and_then(|manager| {
                            manager
                                .suspend_blocking(hegn_vm::manager::suspended::SuspendReason::Quit)
                        }),
                    };
                    match result {
                        Ok(()) => {
                            let note = match operation {
                                Lifecycle::Stop => format!("VM {vm} stopped"),
                                _ => format!("VM {vm} suspended"),
                            };
                            let _ = thread_tx.send(ScanMessage::VmStopped { vm, note });
                        }
                        Err(err) => {
                            let _ = thread_tx.send(ScanMessage::VmStopFailed {
                                vm,
                                error: format!("{err:#}"),
                            });
                        }
                    }
                }
                Lifecycle::Apply => {
                    let manager = match registry.manager_by_name(&vm) {
                        Ok(manager) => manager,
                        Err(err) => {
                            let _ = thread_tx.send(ScanMessage::VmApplyFailed {
                                vm,
                                error: format!("{err:#}"),
                                restarted: false,
                            });
                            return;
                        }
                    };
                    let plan = ProvisionPlan::for_vm(registry.config(), manager.vm()).ok();
                    let before = manager
                        .session()
                        .map(|session| (session.started_at, session.vm_pid));
                    match manager.apply() {
                        Ok(report) => {
                            if let (Some(log), Some(plan)) = (report.serial_log.clone(), plan) {
                                spawn_provision_watch(log, plan, thread_tx.clone());
                            }
                            let note = format!("VM {vm} restarted with the current config");
                            let _ = thread_tx.send(ScanMessage::VmApplied { vm, note });
                        }
                        Err(err) => {
                            let current = manager
                                .session()
                                .map(|session| (session.started_at, session.vm_pid));
                            let restarted =
                                manager.is_running() && current.is_some() && current != before;
                            let _ = thread_tx.send(ScanMessage::VmApplyFailed {
                                vm,
                                error: format!("{err:#}"),
                                restarted,
                            });
                        }
                    }
                }
            }
        });
    if let Err(err) = spawned {
        let message = match operation {
            Lifecycle::Stop | Lifecycle::Suspend => ScanMessage::VmStopFailed {
                vm: spawn_vm,
                error: format!("could not start the VM thread: {err}"),
            },
            Lifecycle::Apply => ScanMessage::VmApplyFailed {
                vm: spawn_vm,
                error: format!("could not start the VM thread: {err}"),
                restarted: false,
            },
        };
        let _ = tx.send(message);
    }
}

pub(super) struct CreateVmRequest {
    pub name: String,
    pub harness: Option<Harness>,
    pub shell: Shell,
    pub vcpus: u8,
    pub memory_mib: u32,
    pub profiles: Vec<String>,
}

pub(super) fn spawn_create_vm(
    config: Config,
    request: CreateVmRequest,
    tx: mpsc::Sender<ScanMessage>,
    job: Option<u64>,
) {
    let guard = JobGuard::new(job, tx.clone());
    let thread_tx = tx.clone();
    let spawned = std::thread::Builder::new()
        .name("hegn-create-vm".into())
        .spawn(move || {
            let _guard = guard;
            let CreateVmRequest {
                name,
                harness,
                shell,
                vcpus,
                memory_mib,
                profiles,
            } = request;
            let result = (|| -> anyhow::Result<()> {
                let store = VmStore::new(&config);
                if store.dir(&name)?.exists() {
                    anyhow::bail!("VM '{name}' already exists; choose another name");
                }
                let mut vm = VmConfig::from_config(&config, &name, harness);
                vm.shell = shell;
                vm.vcpus = vcpus;
                vm.memory_mib = memory_mib;
                vm.profiles = profiles;
                vm.validate()?;
                // Resolve once so an unknown config fails with the available
                // list before the VM directory is written.
                hegn_agent::profile::ProfileStore::new(&config).resolve(&vm)?;
                store.save(&vm)?;
                Ok(())
            })();
            let (note, level) = match result {
                Ok(()) => (
                    format!("created VM {name} — assign projects from its VM screen (v)"),
                    ToastLevel::Info,
                ),
                Err(err) => (format!("create VM failed: {err:#}"), ToastLevel::Error),
            };
            let _ = thread_tx.send(ScanMessage::VmsChanged { note, level });
        });
    if let Err(err) = spawned {
        let _ = tx.send(ScanMessage::VmsChanged {
            note: format!("could not start the VM create thread: {err}"),
            level: ToastLevel::Error,
        });
    }
}

pub(super) fn spawn_assign_project(
    config: Config,
    project: String,
    path: PathBuf,
    vm: String,
    read_only: bool,
    tx: mpsc::Sender<ScanMessage>,
    job: Option<u64>,
) {
    let guard = JobGuard::new(job, tx.clone());
    let thread_tx = tx.clone();
    let spawned = std::thread::Builder::new()
        .name("hegn-assign-project".into())
        .spawn(move || {
            let _guard = guard;
            let result = (|| -> anyhow::Result<bool> {
                // Prefer the picker name so an imported symlink keeps its
                // registered name; fall back to the path for outside-root
                // projects that are not under the projects root.
                let registered = ProjectRegistry::load(&config.state_dir)?
                    .get(&project)
                    .is_some();
                let under_root = config.projects_root.join(&project).is_dir();
                let selector = if registered || under_root {
                    project.clone()
                } else {
                    path.display().to_string()
                };
                let outcome = assign_project_detailed(&config, &selector, &vm, read_only)?;
                Ok(outcome.first)
            })();
            match result {
                Ok(first) => {
                    let _ = thread_tx.send(ScanMessage::ProjectAssigned {
                        note: format!("assigned {project} to VM {vm}"),
                        vm,
                        first,
                    });
                }
                Err(err) => {
                    let _ = thread_tx.send(ScanMessage::VmsChanged {
                        note: format!("assign failed: {err:#}"),
                        level: ToastLevel::Error,
                    });
                }
            }
        });
    if let Err(err) = spawned {
        let _ = tx.send(ScanMessage::VmsChanged {
            note: format!("could not start the assign thread: {err}"),
            level: ToastLevel::Error,
        });
    }
}

pub(super) fn spawn_unassign_project(
    config: Config,
    project: String,
    tx: mpsc::Sender<ScanMessage>,
    job: Option<u64>,
) {
    let guard = JobGuard::new(job, tx.clone());
    let thread_tx = tx.clone();
    let spawned = std::thread::Builder::new()
        .name("hegn-unassign-project".into())
        .spawn(move || {
            let _guard = guard;
            let result = unassign_project(&config, &project);
            let (note, level) = match result {
                Ok(Some(outcome)) if outcome.was_primary => {
                    let next = match &outcome.primary {
                        Some(next) => format!("; primary → {next}"),
                        None => "; no exported members remain".to_string(),
                    };
                    (
                        format!(
                            "detached {} from VM {}; files untouched{next}",
                            outcome.project, outcome.vm
                        ),
                        ToastLevel::Info,
                    )
                }
                Ok(Some(outcome)) => (
                    format!(
                        "detached {} from VM {}; files untouched",
                        outcome.project, outcome.vm
                    ),
                    ToastLevel::Info,
                ),
                Ok(None) => (
                    format!("{project} is not assigned to a VM"),
                    ToastLevel::Warn,
                ),
                Err(err) => (format!("detach failed: {err:#}"), ToastLevel::Error),
            };
            let _ = thread_tx.send(ScanMessage::VmsChanged { note, level });
        });
    if let Err(err) = spawned {
        let _ = tx.send(ScanMessage::VmsChanged {
            note: format!("could not start the detach thread: {err}"),
            level: ToastLevel::Error,
        });
    }
}

pub(super) fn spawn_set_primary(
    config: Config,
    vm: String,
    project: String,
    tx: mpsc::Sender<ScanMessage>,
    job: Option<u64>,
) {
    let guard = JobGuard::new(job, tx.clone());
    let thread_tx = tx.clone();
    let spawned = std::thread::Builder::new()
        .name("hegn-vm-primary".into())
        .spawn(move || {
            let _guard = guard;
            let result = (|| -> anyhow::Result<()> {
                let store = VmStore::new(&config);
                let mut config_vm = store.load(&vm)?;
                let registry = ProjectRegistry::load(&config.state_dir)?;
                let entry = registry
                    .get(&project)
                    .ok_or_else(|| anyhow::anyhow!("unknown project '{project}'"))?;
                if entry.vm.as_deref() != Some(vm.as_str()) {
                    anyhow::bail!("project '{project}' is not assigned to VM '{vm}'");
                }
                if entry.kind == ProjectKind::Worktree {
                    anyhow::bail!("project '{project}' is a worktree and rides its parent's share");
                }
                config_vm.primary = Some(project.clone());
                store.save(&config_vm)?;
                Ok(())
            })();
            let (note, level) = match result {
                Ok(()) => (
                    format!("VM {vm} primary is now {project}; apply to restart"),
                    ToastLevel::Info,
                ),
                Err(err) => (format!("set primary failed: {err:#}"), ToastLevel::Error),
            };
            let _ = thread_tx.send(ScanMessage::VmsChanged { note, level });
        });
    if let Err(err) = spawned {
        let _ = tx.send(ScanMessage::VmsChanged {
            note: format!("could not start the primary thread: {err}"),
            level: ToastLevel::Error,
        });
    }
}

pub(super) fn spawn_fork_workspace(
    config: Config,
    parent: String,
    name: String,
    mode: ForkMode,
    tx: mpsc::Sender<ScanMessage>,
    job: Option<u64>,
) {
    let guard = JobGuard::new(job, tx.clone());
    let thread_tx = tx.clone();
    let spawned = std::thread::Builder::new()
        .name("hegn-fork-workspace".into())
        .spawn(move || {
            let _guard = guard;
            let result = (|| -> anyhow::Result<String> {
                let store = VmStore::new(&config);
                let mut registry = ProjectRegistry::load(&config.state_dir)?;
                let service = WorkspaceService::new(&config, &store);
                let entry = service.fork(&mut registry, &parent, &name, mode, None)?;
                Ok(entry.path.display().to_string())
            })();
            let (note, level) = match result {
                Ok(path) => {
                    let verb = match mode {
                        ForkMode::Clone => "clone",
                        ForkMode::Worktree => "worktree",
                    };
                    (format!("created {verb} {name} at {path}"), ToastLevel::Info)
                }
                Err(err) => (format!("fork failed: {err:#}"), ToastLevel::Error),
            };
            let _ = thread_tx.send(ScanMessage::VmsChanged { note, level });
        });
    if let Err(err) = spawned {
        let _ = tx.send(ScanMessage::VmsChanged {
            note: format!("could not start the fork thread: {err}"),
            level: ToastLevel::Error,
        });
    }
}

pub(super) fn spawn_delete_vm(
    config: Config,
    vm: String,
    delete_files: bool,
    tx: mpsc::Sender<ScanMessage>,
    job: Option<u64>,
) {
    let guard = JobGuard::new(job, tx.clone());
    let thread_tx = tx.clone();
    let spawned = std::thread::Builder::new()
        .name("hegn-delete-vm".into())
        .spawn(move || {
            let _guard = guard;
            let result = (|| -> anyhow::Result<String> {
                let registry = VmRegistry::new(config.clone());
                let (worktrees, clones) = vm_workspace_entries(&config, &vm)?;
                let outcome = registry.delete(&vm, delete_files)?;
                let mut projects = ProjectRegistry::load(&config.state_dir)?;
                for name in worktrees.iter().chain(clones.iter()) {
                    projects.remove(name)?;
                }
                Ok(match (&outcome.kept_workspace, delete_files) {
                    (Some(path), _) => {
                        format!("VM {vm} removed; workspaces kept at {}", path.display())
                    }
                    (None, true) => format!("VM {vm} and its managed workspaces deleted"),
                    (None, false) => format!("VM {vm} removed; files kept"),
                })
            })();
            let (note, level) = match result {
                Ok(note) => (note, ToastLevel::Info),
                Err(err) => (format!("delete VM failed: {err:#}"), ToastLevel::Error),
            };
            let _ = thread_tx.send(ScanMessage::VmsChanged { note, level });
        });
    if let Err(err) = spawned {
        let _ = tx.send(ScanMessage::VmsChanged {
            note: format!("could not start the VM delete thread: {err}"),
            level: ToastLevel::Error,
        });
    }
}

/// Managed clone and worktree entries of a VM, in removal order.
fn vm_workspace_entries(config: &Config, vm: &str) -> anyhow::Result<(Vec<String>, Vec<String>)> {
    let registry = ProjectRegistry::load(&config.state_dir)?;
    let mut worktrees = Vec::new();
    let mut clones = Vec::new();
    for entry in registry.entries() {
        if entry.vm.as_deref() != Some(vm) {
            continue;
        }
        match entry.kind {
            ProjectKind::Worktree => worktrees.push(entry.name.clone()),
            ProjectKind::Clone => clones.push(entry.name.clone()),
            ProjectKind::External => {}
        }
    }
    Ok((worktrees, clones))
}

/// Follow the session log while cloud-init installs the harness preset.
///
/// The watcher never owns the console socket; it only reads the relay's log, so
/// the user can attach immediately and still see the progress notification.
fn spawn_provision_watch(log: PathBuf, plan: ProvisionPlan, tx: mpsc::Sender<ScanMessage>) {
    let spawned = std::thread::Builder::new()
        .name("hegn-provision-watch".into())
        .spawn(move || {
            let Ok(mut watcher) = ProvisionWatcher::open(&log, &plan) else {
                return;
            };
            let started = Instant::now();
            let mut announced = false;
            loop {
                let events = match watcher.poll() {
                    Ok(events) => events,
                    Err(err) => {
                        if announced {
                            let _ = tx.send(ScanMessage::ProvisionFailed(format!(
                                "could not read the provisioning log: {err}"
                            )));
                        }
                        return;
                    }
                };
                if !events.is_empty() {
                    announced = true;
                    if tx
                        .send(ScanMessage::Provision(watcher.progress().clone()))
                        .is_err()
                    {
                        return;
                    }
                }
                for event in events {
                    match event {
                        ProvisionEvent::Stage(_) => {}
                        ProvisionEvent::Ready => {
                            let _ = tx.send(ScanMessage::ProvisionReady);
                            return;
                        }
                        ProvisionEvent::Failed { code, message } => {
                            let detail = message.unwrap_or_else(|| {
                                code.map_or_else(
                                    || "the guest provisioner failed".to_string(),
                                    |code| format!("exit status {code}"),
                                )
                            });
                            let _ = tx.send(ScanMessage::ProvisionFailed(detail));
                            return;
                        }
                    }
                }
                if watcher.finished() {
                    return;
                }
                // A pre-provisioned image (or `cloud_init = false`) never emits
                // progress. Keep the watcher long enough to cover a slow boot,
                // then stop quietly instead of leaving a thread behind.
                if !announced && started.elapsed() > Duration::from_secs(5 * 60) {
                    return;
                }
                if started.elapsed() > Duration::from_secs(60 * 60) {
                    let _ = tx.send(ScanMessage::ProvisionFailed(
                        "timed out waiting for the harness preset".into(),
                    ));
                    return;
                }
                std::thread::sleep(Duration::from_millis(250));
            }
        });
    // The VM is already running. Progress is best-effort; never turn a
    // watcher failure into a start failure.
    let _ = spawned;
}

#[cfg(test)]
#[allow(clippy::field_reassign_with_default)]
mod tests {
    use super::*;

    fn config(dir: &std::path::Path) -> Config {
        let mut config = Config::default();
        config.projects_root = dir.join("projects");
        config.state_dir = dir.join("state");
        config.snapshots_dir = dir.join("snapshots");
        config.templates_dir = dir.join("templates");
        config.vms_dir = dir.join("vms");
        config.profiles_dir = dir.join("profiles");
        config.kernel_image = dir.join("missing-kernel");
        config.rootfs_image = dir.join("missing-rootfs");
        std::fs::create_dir_all(&config.projects_root).unwrap();
        config
    }

    #[test]
    fn suspend_reports_a_stop_failure_for_a_missing_vm() {
        let dir = tempfile::tempdir().unwrap();
        let config = config(dir.path());
        let (tx, rx) = mpsc::channel();
        spawn_suspend_vm(config, "missing".into(), tx, None);
        let message = rx
            .recv_timeout(Duration::from_secs(2))
            .expect("worker did not report a result");
        assert!(
            matches!(message, ScanMessage::VmStopFailed { ref vm, .. } if vm == "missing"),
            "a failed suspend must clear the pending quit like a failed stop"
        );
    }

    #[test]
    fn mount_vm_reports_a_failure_for_a_missing_vm() {
        let dir = tempfile::tempdir().unwrap();
        let config = config(dir.path());
        let (tx, rx) = mpsc::channel();
        spawn_mount_vm(config, "missing".into(), None, tx);
        let message = rx
            .recv_timeout(Duration::from_secs(2))
            .expect("worker did not report a result");
        let ScanMessage::FileManagerFailed { vm, error } = message else {
            panic!("expected FileManagerFailed");
        };
        assert_eq!(vm, "missing");
        assert!(!error.is_empty(), "a missing VM must report an error");
    }

    #[test]
    fn mount_vm_requires_a_running_vm_before_mounting() {
        let dir = tempfile::tempdir().unwrap();
        let config = config(dir.path());
        save_vm(&config, "rust", None);
        let (tx, rx) = mpsc::channel();
        spawn_mount_vm(config, "rust".into(), None, tx);
        let message = rx
            .recv_timeout(Duration::from_secs(2))
            .expect("worker did not report a result");
        let ScanMessage::FileManagerFailed { vm, error } = message else {
            panic!("expected FileManagerFailed");
        };
        assert_eq!(vm, "rust");
        assert!(error.contains("is not running"), "{error}");
    }

    #[test]
    fn vm_start_runs_off_the_ui_thread_and_reports_failure() {
        let dir = tempfile::tempdir().unwrap();
        let config = config(dir.path());
        let project = config.projects_root.join("demo");
        std::fs::create_dir_all(&project).unwrap();

        let (tx, rx) = mpsc::channel();
        spawn_start_vm(config, "missing".into(), Some(project), tx);
        let message = rx
            .recv_timeout(Duration::from_secs(2))
            .expect("worker did not report a result");
        assert!(matches!(message, ScanMessage::StartFailed(_)));
    }

    #[test]
    fn create_vm_reports_success_and_duplicate_names() {
        let dir = tempfile::tempdir().unwrap();
        let config = config(dir.path());
        let (tx, rx) = mpsc::channel();
        spawn_create_vm(
            config.clone(),
            CreateVmRequest {
                name: "rust".into(),
                harness: Some(Harness::Opencode),
                shell: Shell::Fish,
                vcpus: 2,
                memory_mib: 2048,
                profiles: vec!["rust".into()],
            },
            tx,
            None,
        );
        let ScanMessage::VmsChanged { note, level } = rx
            .recv_timeout(Duration::from_secs(2))
            .expect("worker did not report")
        else {
            panic!("expected VmsChanged");
        };
        assert_eq!(level, ToastLevel::Info, "{note}");
        let vm = VmStore::new(&config).load("rust").unwrap();
        assert_eq!(vm.harness, Some(Harness::Opencode));
        assert_eq!(vm.shell, Shell::Fish);
        assert_eq!(vm.vcpus, 2);
        assert_eq!(vm.profiles, vec!["rust".to_string()]);

        let (tx, rx) = mpsc::channel();
        spawn_create_vm(
            config,
            CreateVmRequest {
                name: "rust".into(),
                harness: None,
                shell: Shell::Bash,
                vcpus: 2,
                memory_mib: 2048,
                profiles: Vec::new(),
            },
            tx,
            None,
        );
        let ScanMessage::VmsChanged { level, .. } =
            rx.recv_timeout(Duration::from_secs(2)).unwrap()
        else {
            panic!("expected VmsChanged");
        };
        assert_eq!(level, ToastLevel::Error);
    }

    #[test]
    fn apply_shell_dotfile_reports_a_failure_for_a_missing_vm() {
        let dir = tempfile::tempdir().unwrap();
        let config = config(dir.path());
        let approved = hegn_agent::shell_dotfiles::PendingShellDotfile {
            shell: Shell::Bash,
            source: dir.path().join("bashrc"),
            hash: "0".repeat(64),
            user: hegn_config::vm::SshUser::Root,
            target: "/root/.bashrc".into(),
        };
        let (tx, rx) = mpsc::channel();
        spawn_apply_shell_dotfile(config, "missing".into(), approved, tx);
        let message = rx
            .recv_timeout(Duration::from_secs(2))
            .expect("worker did not report a result");
        let ScanMessage::ShellDotfileFinished { vm, result } = message else {
            panic!("expected ShellDotfileFinished");
        };
        assert_eq!(vm, "missing");
        assert!(result.is_err(), "a missing VM must report an error");
    }

    #[test]
    fn restoring_a_snapshot_without_a_vm_reports_a_failure() {
        let dir = tempfile::tempdir().unwrap();
        let config = config(dir.path());
        let snapshot = hegn_session::snapshot::SnapshotMeta {
            name: "before-upgrade".into(),
            vm: None,
            ..hegn_session::snapshot::SnapshotMeta::default()
        };
        let (tx, rx) = mpsc::channel();
        spawn_restore_snapshot(config, snapshot, tx, None);
        let ScanMessage::SnapshotRestoreFailed(error) = rx
            .recv_timeout(Duration::from_secs(2))
            .expect("worker did not report a result")
        else {
            panic!("expected SnapshotRestoreFailed");
        };
        assert!(error.contains("no VM"), "{error}");
    }

    #[test]
    fn assign_and_unassign_project_round_trip_through_the_registry() {
        let dir = tempfile::tempdir().unwrap();
        let config = config(dir.path());
        let project = config.projects_root.join("demo");
        std::fs::create_dir_all(&project).unwrap();
        VmStore::new(&config)
            .save(&VmConfig::from_config(&config, "rust", None))
            .unwrap();

        let (tx, rx) = mpsc::channel();
        spawn_assign_project(
            config.clone(),
            "demo".into(),
            project.clone(),
            "rust".into(),
            false,
            tx,
            None,
        );
        let ScanMessage::ProjectAssigned { vm, note, first } =
            rx.recv_timeout(Duration::from_secs(2)).unwrap()
        else {
            panic!("expected ProjectAssigned");
        };
        assert_eq!(vm, "rust");
        assert!(note.contains("assigned demo"));
        assert!(first, "the VM had no projects before the assignment");
        assert_eq!(
            ProjectRegistry::load(&config.state_dir)
                .unwrap()
                .get("demo")
                .unwrap()
                .vm
                .as_deref(),
            Some("rust")
        );

        let (tx, rx) = mpsc::channel();
        spawn_unassign_project(config.clone(), "demo".into(), tx, None);
        let ScanMessage::VmsChanged { level, note } =
            rx.recv_timeout(Duration::from_secs(2)).unwrap()
        else {
            panic!("expected VmsChanged");
        };
        assert_eq!(level, ToastLevel::Info, "{note}");
        assert!(
            ProjectRegistry::load(&config.state_dir)
                .unwrap()
                .get("demo")
                .unwrap()
                .vm
                .is_none()
        );
    }

    fn register(app_config: &Config, name: &str, path: &std::path::Path, vm: Option<&str>) {
        let mut registry = ProjectRegistry::load(&app_config.state_dir).unwrap();
        registry
            .upsert(hegn_project::ProjectEntry {
                name: name.into(),
                path: path.canonicalize().unwrap(),
                vm: None,
                read_only: false,
                kind: ProjectKind::External,
                parent: None,
                managed: false,
                hidden: false,
                created_at: chrono::Utc::now(),
            })
            .unwrap();
        if let Some(vm) = vm {
            registry.assign(name, vm, false).unwrap();
        }
    }

    fn save_vm(config: &Config, name: &str, primary: Option<&str>) {
        let mut vm = VmConfig::from_config(config, name, None);
        vm.primary = primary.map(str::to_string);
        VmStore::new(config).save(&vm).unwrap();
    }

    #[test]
    fn failed_assign_keeps_the_previous_vm_and_primary() {
        let dir = tempfile::tempdir().unwrap();
        let mut config = config(dir.path());
        config.max_projects_per_vm = 1;
        save_vm(&config, "one", Some("alpha"));
        save_vm(&config, "full", Some("beta"));
        for name in ["alpha", "beta"] {
            let path = config.projects_root.join(name);
            std::fs::create_dir_all(&path).unwrap();
        }
        register(
            &config,
            "alpha",
            &config.projects_root.join("alpha"),
            Some("one"),
        );
        register(
            &config,
            "beta",
            &config.projects_root.join("beta"),
            Some("full"),
        );

        let (tx, rx) = mpsc::channel();
        spawn_assign_project(
            config.clone(),
            "alpha".into(),
            config.projects_root.join("alpha"),
            "full".into(),
            false,
            tx,
            None,
        );
        let ScanMessage::VmsChanged { level, note } =
            rx.recv_timeout(Duration::from_secs(2)).unwrap()
        else {
            panic!("expected VmsChanged");
        };
        assert_eq!(level, ToastLevel::Error, "{note}");
        let registry = ProjectRegistry::load(&config.state_dir).unwrap();
        assert_eq!(
            registry.get("alpha").unwrap().vm.as_deref(),
            Some("one"),
            "the failed move must keep the previous VM"
        );
        assert_eq!(
            VmStore::new(&config)
                .load("one")
                .unwrap()
                .primary
                .as_deref(),
            Some("alpha")
        );
        assert_eq!(
            VmStore::new(&config)
                .load("full")
                .unwrap()
                .primary
                .as_deref(),
            Some("beta")
        );
    }

    #[test]
    fn detaching_the_primary_hands_primary_to_the_next_exported_member() {
        let dir = tempfile::tempdir().unwrap();
        let config = config(dir.path());
        save_vm(&config, "rust", Some("alpha"));
        for name in ["alpha", "beta"] {
            let path = config.projects_root.join(name);
            std::fs::create_dir_all(&path).unwrap();
            register(&config, name, &path, Some("rust"));
        }

        let (tx, rx) = mpsc::channel();
        spawn_unassign_project(config.clone(), "alpha".into(), tx, None);
        let ScanMessage::VmsChanged { level, note } =
            rx.recv_timeout(Duration::from_secs(2)).unwrap()
        else {
            panic!("expected VmsChanged");
        };
        assert_eq!(level, ToastLevel::Info, "{note}");
        assert!(note.contains("beta"), "{note}");
        assert_eq!(
            VmStore::new(&config)
                .load("rust")
                .unwrap()
                .primary
                .as_deref(),
            Some("beta")
        );
        assert!(
            ProjectRegistry::load(&config.state_dir)
                .unwrap()
                .get("alpha")
                .unwrap()
                .vm
                .is_none()
        );
    }

    #[test]
    fn detaching_the_last_member_clears_the_primary() {
        let dir = tempfile::tempdir().unwrap();
        let config = config(dir.path());
        save_vm(&config, "rust", Some("alpha"));
        let path = config.projects_root.join("alpha");
        std::fs::create_dir_all(&path).unwrap();
        register(&config, "alpha", &path, Some("rust"));

        let (tx, rx) = mpsc::channel();
        spawn_unassign_project(config.clone(), "alpha".into(), tx, None);
        let ScanMessage::VmsChanged { level, note } =
            rx.recv_timeout(Duration::from_secs(2)).unwrap()
        else {
            panic!("expected VmsChanged");
        };
        assert_eq!(level, ToastLevel::Info, "{note}");
        assert!(note.contains("no exported members"), "{note}");
        assert!(
            VmStore::new(&config)
                .load("rust")
                .unwrap()
                .primary
                .is_none()
        );
    }

    #[test]
    fn detaching_a_worktree_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let config = config(dir.path());
        save_vm(&config, "rust", None);
        let parent = config.projects_root.join("parser");
        let worktree = parent.join(".hegn/worktrees/experiment");
        std::fs::create_dir_all(&worktree).unwrap();
        register(&config, "parser", &parent, Some("rust"));
        let mut registry = ProjectRegistry::load(&config.state_dir).unwrap();
        registry
            .upsert(hegn_project::ProjectEntry {
                name: "experiment".into(),
                path: worktree.canonicalize().unwrap(),
                vm: Some("rust".into()),
                read_only: false,
                kind: ProjectKind::Worktree,
                parent: Some("parser".into()),
                managed: false,
                hidden: false,
                created_at: chrono::Utc::now(),
            })
            .unwrap();

        let (tx, rx) = mpsc::channel();
        spawn_unassign_project(config.clone(), "experiment".into(), tx, None);
        let ScanMessage::VmsChanged { level, note } =
            rx.recv_timeout(Duration::from_secs(2)).unwrap()
        else {
            panic!("expected VmsChanged");
        };
        assert_eq!(level, ToastLevel::Error, "{note}");
        assert!(note.contains("worktree"), "{note}");
        assert_eq!(
            ProjectRegistry::load(&config.state_dir)
                .unwrap()
                .get("experiment")
                .unwrap()
                .vm
                .as_deref(),
            Some("rust")
        );
    }

    #[test]
    fn delete_vm_never_deletes_external_projects() {
        let dir = tempfile::tempdir().unwrap();
        let config = config(dir.path());
        let project = config.projects_root.join("demo");
        std::fs::create_dir_all(&project).unwrap();
        let registry = VmRegistry::new(config.clone());
        registry.ensure_for_project(&project, None).unwrap();

        let (tx, rx) = mpsc::channel();
        spawn_delete_vm(config.clone(), "demo".into(), true, tx, None);
        let ScanMessage::VmsChanged { level, note } =
            rx.recv_timeout(Duration::from_secs(3)).unwrap()
        else {
            panic!("expected VmsChanged");
        };
        assert_eq!(level, ToastLevel::Info, "{note}");
        assert!(project.is_dir(), "external projects must survive");
        assert!(!config.vms_dir.join("demo").exists());
        assert!(
            ProjectRegistry::load(&config.state_dir)
                .unwrap()
                .get("demo")
                .unwrap()
                .vm
                .is_none()
        );
    }

    #[test]
    fn job_guard_reports_the_job_id_when_a_worker_unwinds() {
        let (tx, rx) = mpsc::channel();
        let worker = std::thread::spawn(move || {
            let _guard = JobGuard::new(Some(7), tx);
            panic!("simulated worker panic");
        });
        assert!(worker.join().is_err());
        assert!(matches!(
            rx.recv_timeout(Duration::from_secs(2)),
            Ok(ScanMessage::JobFinished(7))
        ));
    }

    #[test]
    fn completion_guard_reports_a_fallback_when_a_worker_unwinds() {
        let (tx, rx) = mpsc::channel();
        let worker = std::thread::spawn(move || {
            let _guard =
                CompletionGuard::new(ScanMessage::CloneFailed("clone worker panicked".into()), tx);
            panic!("simulated worker panic");
        });
        assert!(worker.join().is_err());
        assert!(matches!(
            rx.recv_timeout(Duration::from_secs(2)),
            Ok(ScanMessage::CloneFailed(message)) if message == "clone worker panicked"
        ));
    }

    #[test]
    fn completion_guard_sends_only_the_real_result() {
        let (tx, rx) = mpsc::channel();
        let mut guard = CompletionGuard::new(ScanMessage::CloneFailed("fallback".into()), tx);
        guard.finish(ScanMessage::CloneFailed("real failure".into()));
        drop(guard);
        assert!(matches!(
            rx.try_recv(),
            Ok(ScanMessage::CloneFailed(message)) if message == "real failure"
        ));
        assert!(
            rx.try_recv().is_err(),
            "the fallback must not follow a reported result"
        );
    }

    #[test]
    fn update_check_reports_an_unknown_vm_failure() {
        let dir = tempfile::tempdir().unwrap();
        let config = config(dir.path());
        let (tx, rx) = mpsc::channel();
        spawn_update_check(config, "missing".into(), tx);
        let message = rx
            .recv_timeout(Duration::from_secs(6))
            .expect("worker did not report a result");
        let ScanMessage::UpdateCheckFinished { vm, result } = message else {
            panic!("expected UpdateCheckFinished");
        };
        assert_eq!(vm, "missing");
        assert!(result.is_err(), "unknown VM must fail: {result:?}");
    }

    #[test]
    fn update_apply_reports_an_unknown_vm_failure() {
        let dir = tempfile::tempdir().unwrap();
        let config = config(dir.path());
        let (tx, rx) = mpsc::channel();
        spawn_update_apply(
            config,
            "missing".into(),
            vec![UpdateCategory::Packages],
            PackageScope::All,
            false,
            tx,
        );
        let message = rx
            .recv_timeout(Duration::from_secs(6))
            .expect("worker did not report a result");
        let ScanMessage::UpdateApplyFinished { vm, result } = message else {
            panic!("expected UpdateApplyFinished");
        };
        assert_eq!(vm, "missing");
        assert!(result.is_err(), "unknown VM must fail: {result:?}");
    }
}
