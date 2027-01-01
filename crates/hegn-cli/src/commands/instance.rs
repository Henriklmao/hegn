//! Legacy `hegn instance` migration error plus the project-first `open`,
//! `attach` and `launch` handlers.
//!
//! `hegn instance` is kept in the clap tree only so existing scripts fail with
//! a readable mapping to `hegn vm`/`hegn project` instead of an unknown-command
//! usage error. No legacy lifecycle behaviour remains.

use std::process::Command;

use anyhow::{Context, Result, bail};

use hegn_agent::launch::{self, Integration, LaunchAction};
use hegn_agent::provision::ProvisionPlan;
use hegn_agent::shell_dotfiles::upload_approved_and_mark;
use hegn_config::Config;
use hegn_config::vm::VmConfig;
use hegn_project as project;
use hegn_vm::manager::{SuspendedRecord, suspended};
use hegn_vm::registry::VmRegistry;

use super::config::run_editor;
use super::shell::{
    handle_pending_dotfile, handle_pending_dotfile_best_effort, handle_pending_dotfile_with_target,
};
use super::update::attach_update_hint;
use super::vm::{
    SERIAL_CONSOLE_CWD, SSH_READY_TIMEOUT, TransportChoice, guest_cwd_command, guest_path_for,
    no_primary_member_warning, only_attachable_vm, only_running_vm, primary_guest_path,
    resolve_project_entry, run_ssh_session, running_session, ssh_ready_context,
    ssh_session_command, ssh_target, vm_for_entry, wait_for_provision,
    with_herdr_agent_from_command,
};
use crate::args::LegacyMappingCommands;

/// Withdrawn v1 command group. Any invocation exits non-zero after printing
/// the v2 equivalents so a stale script can be fixed mechanically.
pub(crate) fn legacy_mapping_command(
    _command: Option<LegacyMappingCommands>,
    _config: Config,
    _json: bool,
) -> Result<i32> {
    bail!("{}", legacy_mapping_message())
}

pub(crate) fn legacy_mapping_message() -> &'static str {
    "`hegn instance` was replaced by `hegn vm` and `hegn project`:\n\
     \n\
       hegn instance list|status      -> hegn vm list / hegn vm show <vm>\n\
       hegn instance create           -> hegn vm create <vm>; hegn project assign <project> --vm <vm>\n\
       hegn instance clone            -> hegn project fork <project> --name <name>\n\
       hegn instance start            -> hegn vm start <vm>\n\
       hegn instance stop             -> hegn vm stop <vm>\n\
       hegn instance pause|resume     -> hegn vm restart <vm>\n\
       hegn instance config           -> hegn vm config <vm>\n\
       hegn instance delete           -> hegn vm delete <vm>\n\
     \n\
     Membership is now project-first: assign projects to a VM, then start it."
}

pub(crate) fn snapshot_vm(registry: &VmRegistry, requested: Option<String>) -> Result<VmConfig> {
    match requested {
        Some(selector) => registry.resolve(&selector),
        None => only_running_vm(registry),
    }
}

/// Decide whether `hegn open` creates a session branch.
///
/// `auto_branch` comes from the configuration and defaults to `false`, so
/// agents work on the branch that is already checked out. Enabling it opts
/// into an isolated `agent/hegn-session-*` branch; `--no-branch` forces the
/// branch off for one run. There is no `--branch` flag.
fn should_create_session_branch(auto_branch: bool, no_branch: bool) -> bool {
    auto_branch && !no_branch
}

/// Decide whether `attach` may start a VM that is not running.
///
/// Only a VM that was suspended with a persisted marker is restored. An
/// ordinary stopped VM stays a hard error; attach never guesses or cold-boots
/// one.
fn should_restore_suspended(running: bool, marker: Option<&SuspendedRecord>) -> bool {
    !running && marker.is_some()
}

/// One-line stderr status printed before an attach restores a suspended VM.
fn restore_status_line(vm: &VmConfig, record: &SuspendedRecord) -> String {
    format!(
        "hegn: restoring VM '{}' (suspended: {} at {}) from snapshot '{}'",
        vm.name,
        record.reason.label(),
        record.suspended_at.to_rfc3339(),
        record.snapshot
    )
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn open(
    project: String,
    editor: bool,
    lazygit: bool,
    no_branch: bool,
    serial: bool,
    no_bar: bool,
    command: Option<String>,
    config: Config,
    json: bool,
) -> Result<i32> {
    let transport = TransportChoice::from_serial(serial);
    let entry = resolve_project_entry(&config, &project)?;
    if editor {
        return run_editor(&entry.path);
    }
    if lazygit {
        let status = Command::new("lazygit")
            .current_dir(&entry.path)
            .status()
            .context("failed to launch lazygit (is it installed?)")?;
        return Ok(status.code().unwrap_or(1));
    }

    let vm = vm_for_entry(&config, &entry)?;
    attach_update_hint(&config, &vm.name, json);
    let guest_path = guest_path_for(&config, &vm, &entry.name)?;
    let registry = VmRegistry::new(config.clone());
    let plan = ProvisionPlan::for_vm(&config, &vm).ok();
    let manager = registry.manager(vm.clone())?;
    let report = if manager.is_running() {
        manager.status().ok()
    } else {
        Some(manager.start()?)
    };
    if config.cloud_init
        && let (Some(report), Some(plan)) = (&report, plan)
    {
        wait_for_provision(report.serial_log.as_deref(), &plan);
    }
    if let Some(warning) = manager.membership_warning() {
        eprintln!("warning: {warning}");
    }

    // Only mutate the workspace repository once a VM is actually available.
    if should_create_session_branch(config.auto_branch, no_branch) {
        let git = project::read_git_summary(&entry.path);
        if git.is_repo {
            match project::create_session_branch(&entry.path) {
                Ok(branch) => println!("Session branch: {branch}"),
                Err(err) => eprintln!("warning: could not create session branch: {err}"),
            }
        }
    }

    println!("Guest path: {guest_path}");
    match transport {
        TransportChoice::Serial => {
            handle_pending_dotfile_best_effort(&config, &vm, &manager, json);
            let typed = command
                .as_deref()
                .map(|command| guest_cwd_command(vm.shell, &guest_path, Some(command)));
            let console = manager.attach_console()?;
            hegn_vm::console::run_interactive_with_command(console, !no_bar, typed.as_deref())?;
            Ok(0)
        }
        TransportChoice::Ssh => {
            let session = running_session(&manager, &vm)?;
            let target = ssh_target(&config, &vm, &session)?;
            ssh_ready_context(&vm.name, target.wait_ready(SSH_READY_TIMEOUT))?;
            handle_pending_dotfile_with_target(&config, &vm, &target, json);
            let remote = ssh_session_command(vm.shell, Some(&guest_path), command.as_deref());
            let target = with_herdr_agent_from_command(target, command.as_deref());
            run_ssh_session(&target, remote.as_deref(), config.launch.herdr_agent_bridge)
        }
    }
}

/// Guest path `attach` should enter for a whole VM.
///
/// Attaching is read-only, so a member whose host directory is gone is skipped
/// with one warning instead of failing the attach the way it fails a boot.
fn attach_guest_path(registry: &VmRegistry, vm: &VmConfig) -> Result<Option<String>> {
    let membership = registry.manager(vm.clone())?.attach_membership()?;
    for skipped in &membership.skipped {
        eprintln!("{}", skipped.warning());
    }
    Ok(membership.guest_path)
}

pub(crate) fn attach(
    project: Option<String>,
    requested_vm: Option<String>,
    serial: bool,
    no_bar: bool,
    command: Option<String>,
    config: Config,
    json: bool,
) -> Result<i32> {
    let transport = TransportChoice::from_serial(serial);
    let registry = VmRegistry::new(config.clone());
    let (vm, guest_path) = match (project.as_deref(), requested_vm.as_deref()) {
        (Some(project), _) => {
            let entry = match resolve_project_entry(&config, project) {
                Ok(entry) => entry,
                Err(err) if registry.store().load(project).is_ok() => {
                    return Err(err.context(format!(
                        "'{project}' is a VM, not a project; use `hegn attach --vm {project}`"
                    )));
                }
                Err(err) => return Err(err),
            };
            let vm = vm_for_entry(&config, &entry)?;
            let guest = Some(guest_path_for(&config, &vm, &entry.name)?);
            (vm, guest)
        }
        (None, Some(vm)) => {
            let vm = registry.resolve(vm)?;
            let guest = attach_guest_path(&registry, &vm)?;
            (vm, guest)
        }
        (None, None) => {
            let vm = only_attachable_vm(&registry)?;
            let guest = attach_guest_path(&registry, &vm)?;
            (vm, guest)
        }
    };
    attach_update_hint(&config, &vm.name, json);
    // VmConsole::attach re-verifies the recorded pid, VM binary and relay.
    let manager = registry.manager(vm.clone())?;
    if let Some(warning) = manager.membership_warning() {
        eprintln!("warning: {warning}");
    }
    let running = manager.is_running();
    let marker = if running {
        None
    } else {
        let record = suspended::read_optional(&config, &vm);
        if record.is_none()
            && let Err(err) = suspended::read(&config, &vm)
        {
            eprintln!(
                "warning: ignoring unreadable suspended marker for VM '{}': {err:#}",
                vm.name
            );
        }
        record
    };
    if should_restore_suspended(running, marker.as_ref())
        && let Some(record) = marker.as_ref()
    {
        eprintln!("{}", restore_status_line(&vm, record));
        manager.start().with_context(|| {
            format!(
                "failed to restore suspended VM '{}' from snapshot '{}'",
                vm.name, record.snapshot
            )
        })?;
    }
    match transport {
        TransportChoice::Serial => {
            handle_pending_dotfile_best_effort(&config, &vm, &manager, json);
            // The guest login snippet enters the primary member, which is a
            // project view. A serial console is the boot and recovery channel
            // instead, so it lands at the filesystem root.
            let typed = guest_cwd_command(vm.shell, SERIAL_CONSOLE_CWD, None);
            let console = manager.attach_console()?;
            hegn_vm::console::run_interactive_with_command(console, !no_bar, Some(&typed))?;
            Ok(0)
        }
        TransportChoice::Ssh => {
            let session = running_session(&manager, &vm)?;
            let target = ssh_target(&config, &vm, &session)?;
            if guest_path.is_none() {
                eprintln!("{}", no_primary_member_warning(&vm.name));
            }
            handle_pending_dotfile_with_target(&config, &vm, &target, json);
            let remote = ssh_session_command(vm.shell, guest_path.as_deref(), command.as_deref());
            let target = with_herdr_agent_from_command(target, command.as_deref());
            run_ssh_session(&target, remote.as_deref(), config.launch.herdr_agent_bridge)
        }
    }
}

pub(crate) fn launch_command(
    selector: Option<String>,
    command: Option<String>,
    integration: Option<Integration>,
    serial: bool,
    no_bar: bool,
    config: Config,
    json: bool,
) -> Result<i32> {
    let transport = TransportChoice::from_serial(serial);
    let registry = VmRegistry::new(config.clone());
    let (vm, entry) = match selector {
        Some(selector) => match registry.store().load(&selector) {
            Ok(vm) => (vm, None),
            Err(_) => {
                let entry = resolve_project_entry(&config, &selector)?;
                let vm = vm_for_entry(&config, &entry)?;
                (vm, Some(entry))
            }
        },
        None => (only_attachable_vm(&registry)?, None),
    };
    attach_update_hint(&config, &vm.name, json);

    let manager = registry.manager(vm.clone())?;
    let started_now = !manager.is_running();
    let report = if started_now {
        Some(manager.start()?)
    } else {
        manager.status().ok()
    };
    if config.cloud_init {
        let plan = ProvisionPlan::for_vm(&config, &vm).ok();
        if let (Some(report), Some(plan)) = (&report, plan) {
            wait_for_provision(report.serial_log.as_deref(), &plan);
        }
    }
    if let Some(warning) = manager.membership_warning() {
        eprintln!("warning: {warning}");
    }
    handle_pending_dotfile(&config, &vm, json, |approved| {
        let session = running_session(&manager, &vm)?;
        let target = ssh_target(&config, &vm, &session)?;
        if started_now && !transport.is_serial() {
            ssh_ready_context(&vm.name, target.wait_ready(SSH_READY_TIMEOUT))?;
        }
        upload_approved_and_mark(&config, &vm, &target, approved)
    });

    let guest_path = match &entry {
        Some(entry) => Some(guest_path_for(&config, &vm, &entry.name)?),
        None => primary_guest_path(&config, &vm)?,
    };
    let host_path = entry
        .as_ref()
        .map(|entry| entry.path.clone())
        .or_else(|| {
            let summary = registry.summary(vm.clone());
            (!summary.project.as_os_str().is_empty()).then_some(summary.project)
        })
        .unwrap_or_default();
    let meta = project::read_meta(&host_path);
    let mut spec = launch::resolve(
        &config,
        vm.harness,
        command.as_deref().or(meta.launch.as_deref()),
        integration.or(meta.integration),
    )?;
    if no_bar {
        spec.bar = false;
    }
    // Resolve the SSH command before the serial path prefixes the command with
    // its own `cd`; the SSH path starts an interactive shell instead of typing
    // a bare `cd` into a remote non-interactive shell.
    let original_command = (!spec.is_shell()).then(|| spec.command.clone());
    let ssh_command =
        ssh_session_command(vm.shell, guest_path.as_deref(), original_command.as_deref());
    if let Some(guest_path) = &guest_path {
        let original = (!spec.is_shell()).then_some(spec.command.as_str());
        spec.command = guest_cwd_command(vm.shell, guest_path, original);
    }
    let hegn =
        hegn_shared::process::current_exe().context("failed to locate the hegn executable")?;
    let action = launch::action(&spec, &vm.name, &host_path, &hegn, None, None)?;
    let action = with_herdr_agent_hint(action, original_command.as_deref());
    let action = forward_serial_transport(action, transport.is_serial());
    match action {
        LaunchAction::Embedded { command } => match transport {
            TransportChoice::Serial => {
                let console = manager.attach_console()?;
                hegn_vm::console::run_interactive_with_command(console, spec.bar, Some(&command))?;
                Ok(0)
            }
            TransportChoice::Ssh => {
                if guest_path.is_none() {
                    eprintln!("{}", no_primary_member_warning(&vm.name));
                }
                ssh_launch(
                    &config,
                    &vm,
                    &manager,
                    started_now,
                    ssh_command.as_deref(),
                    original_command.as_deref(),
                )
            }
        },
        LaunchAction::External {
            vm: external,
            command,
            bar,
        } => match transport {
            TransportChoice::Serial => {
                let console = registry.manager_by_name(&external)?.attach_console()?;
                hegn_vm::console::run_interactive_with_command(console, bar, command.as_deref())?;
                Ok(0)
            }
            TransportChoice::Ssh => {
                if guest_path.is_none() {
                    eprintln!("{}", no_primary_member_warning(&vm.name));
                }
                ssh_launch(
                    &config,
                    &vm,
                    &manager,
                    started_now,
                    ssh_command.as_deref(),
                    original_command.as_deref(),
                )
            }
        },
        LaunchAction::Spawn { program, args } => {
            let status = Command::new(&program)
                .args(&args)
                .status()
                .with_context(|| format!("failed to run {program}"))?;
            if !status.success() {
                bail!("{program} launch integration failed");
            }
            Ok(0)
        }
        LaunchAction::HerdrTab {
            command,
            cwd,
            label,
            herdr_agent,
        } => {
            launch::spawn_herdr_tab(&command, &cwd, &label, herdr_agent.as_deref())?;
            Ok(0)
        }
    }
}

/// Attach the Herdr agent hint detected from the unprefixed launch command.
///
/// The guest cwd wrapper prefixes the command with a `cd ...;` line, which
/// hides the wrapped executable from [`launch::herdr_agent_for_command`]. The
/// CLI already has the bare command, so restore the hint for herdr tabs.
fn with_herdr_agent_hint(action: LaunchAction, launch_command: Option<&str>) -> LaunchAction {
    let Some(agent) = launch_command.and_then(launch::herdr_agent_for_command) else {
        return action;
    };
    match action {
        LaunchAction::HerdrTab {
            command,
            cwd,
            label,
            herdr_agent: None,
        } => LaunchAction::HerdrTab {
            command,
            cwd,
            label,
            herdr_agent: Some(agent.to_string()),
        },
        other => other,
    }
}

/// Open the SSH session for a CLI launch, waiting for a freshly booted guest.
fn ssh_launch(
    config: &Config,
    vm: &VmConfig,
    manager: &hegn_vm::manager::VmManager,
    started_now: bool,
    command: Option<&str>,
    herdr_agent_command: Option<&str>,
) -> Result<i32> {
    let session = running_session(manager, vm)?;
    let target = ssh_target(config, vm, &session)?;
    if started_now {
        ssh_ready_context(&vm.name, target.wait_ready(SSH_READY_TIMEOUT))?;
    }
    let target = with_herdr_agent_from_command(target, herdr_agent_command);
    run_ssh_session(&target, command, config.launch.herdr_agent_bridge)
}

/// Forward `--serial` to the `hegn attach` command a spawn integration runs.
///
/// tmux keeps the pane command as its last argument and herdr stores the whole
/// command; the attach CLI accepts flags in any position.
fn forward_serial_transport(action: LaunchAction, serial: bool) -> LaunchAction {
    if !serial {
        return action;
    }
    match action {
        LaunchAction::Spawn { program, mut args } => {
            if let Some(pane) = args.last_mut() {
                pane.push_str(" --serial");
            }
            LaunchAction::Spawn { program, args }
        }
        LaunchAction::HerdrTab {
            mut command,
            cwd,
            label,
            herdr_agent,
        } => {
            command.push_str(" --serial");
            LaunchAction::HerdrTab {
                command,
                cwd,
                label,
                herdr_agent,
            }
        }
        other => other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::args::LegacyMappingCommands;
    use crate::test_support::config;

    #[test]
    fn every_legacy_mapping_invocation_is_a_migration_error() {
        let (_dir, config) = config();
        for command in [
            None,
            Some(LegacyMappingCommands::List),
            Some(LegacyMappingCommands::Create {
                project: "demo".into(),
                name: None,
                harness: None,
                clone: false,
            }),
            Some(LegacyMappingCommands::Clone {
                source: "demo".into(),
                name: None,
                count: 1,
                harness: None,
                no_start: true,
            }),
        ] {
            let err = legacy_mapping_command(command, config.clone(), true)
                .unwrap_err()
                .to_string();
            assert!(err.contains("hegn vm"), "{err}");
            assert!(err.contains("hegn project"), "{err}");
        }
    }

    #[test]
    fn migration_message_names_the_project_first_equivalents() {
        let message = legacy_mapping_message();
        assert!(message.contains("hegn vm start"), "{message}");
        assert!(message.contains("hegn project assign"), "{message}");
        assert!(message.contains("hegn project fork"), "{message}");
    }

    #[test]
    fn attach_without_a_session_is_a_hard_error() {
        let (_dir, config) = config();
        let err = attach(None, None, false, false, None, config, false)
            .unwrap_err()
            .to_string();
        assert!(err.contains("no running or suspended VM"), "{err}");
    }

    #[test]
    fn bare_attach_selects_the_only_suspended_vm() {
        use hegn_vm::manager::suspended;
        use hegn_vm::manager::test_support::{config_with_assets, manager_for};

        let dir = tempfile::tempdir().unwrap();
        let config = config_with_assets(dir.path());
        let manager = manager_for(config.clone(), &dir.path().join("project"));
        suspended::write(
            &config,
            manager.vm(),
            &SuspendedRecord {
                reason: hegn_vm::manager::SuspendReason::Idle,
                suspended_at: chrono::Utc::now(),
                snapshot: "suspended-20261204-120000".into(),
            },
        )
        .unwrap();

        let err = attach(None, None, false, false, None, config, false)
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("failed to restore suspended VM 'demo'"),
            "{err}"
        );
        assert!(err.contains("suspended-20261204-120000"), "{err}");
    }

    #[test]
    fn bare_attach_rejects_multiple_candidates() {
        use hegn_config::vm::{VmConfig, VmStore};
        use hegn_vm::manager::suspended;
        use hegn_vm::manager::test_support::{config_with_assets, manager_for};

        let dir = tempfile::tempdir().unwrap();
        let config = config_with_assets(dir.path());
        let demo = manager_for(config.clone(), &dir.path().join("project"));
        let other = VmConfig {
            name: "other".into(),
            ..VmConfig::default()
        };
        VmStore::new(&config).save(&other).unwrap();
        for vm in [demo.vm(), &other] {
            suspended::write(
                &config,
                vm,
                &SuspendedRecord {
                    reason: hegn_vm::manager::SuspendReason::Shutdown,
                    suspended_at: chrono::Utc::now(),
                    snapshot: "shutdown-20261204-120000".into(),
                },
            )
            .unwrap();
        }

        let err = attach(None, None, false, false, None, config, false)
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("multiple VMs are running or suspended"),
            "{err}"
        );
        assert!(err.contains("demo"), "{err}");
        assert!(err.contains("other"), "{err}");
    }

    #[test]
    fn bare_attach_does_not_boot_an_ordinary_stopped_vm() {
        use hegn_vm::manager::test_support::{config_with_assets, manager_for};

        let dir = tempfile::tempdir().unwrap();
        let config = config_with_assets(dir.path());
        let _manager = manager_for(config.clone(), &dir.path().join("project"));

        let err = attach(None, None, false, false, None, config, false)
            .unwrap_err()
            .to_string();
        assert!(err.contains("no running or suspended VM"), "{err}");
        assert!(!err.contains("failed to restore"), "{err}");
    }

    #[test]
    fn only_a_stopped_vm_with_a_marker_is_restored() {
        use chrono::Utc;
        use hegn_vm::manager::{SuspendReason, SuspendedRecord};

        let record = SuspendedRecord {
            reason: SuspendReason::Idle,
            suspended_at: Utc::now(),
            snapshot: "suspended-20261204-120000".into(),
        };
        assert!(should_restore_suspended(false, Some(&record)));
        assert!(!should_restore_suspended(true, Some(&record)));
        assert!(!should_restore_suspended(false, None));
        assert!(!should_restore_suspended(true, None));
    }

    #[test]
    fn a_suspended_marker_triggers_a_restore_instead_of_a_hard_error() {
        use hegn_vm::manager::suspended;
        use hegn_vm::manager::test_support::{config_with_assets, manager_for};

        let dir = tempfile::tempdir().unwrap();
        let config = config_with_assets(dir.path());
        let manager = manager_for(config.clone(), &dir.path().join("project"));
        suspended::write(
            &config,
            manager.vm(),
            &SuspendedRecord {
                reason: hegn_vm::manager::SuspendReason::Quit,
                suspended_at: chrono::Utc::now(),
                snapshot: "suspended-20261204-120000".into(),
            },
        )
        .unwrap();

        let err = attach(None, Some("demo".into()), false, false, None, config, false)
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("failed to restore suspended VM 'demo'"),
            "{err}"
        );
        assert!(err.contains("suspended-20261204-120000"), "{err}");
    }

    #[test]
    fn a_corrupt_marker_is_ignored_and_does_not_trigger_a_restore() {
        use hegn_vm::manager::suspended;
        use hegn_vm::manager::test_support::{config_with_assets, manager_for};

        let dir = tempfile::tempdir().unwrap();
        let config = config_with_assets(dir.path());
        let manager = manager_for(config.clone(), &dir.path().join("project"));
        let path = suspended::marker_path(&config, manager.vm());
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, b"{not json").unwrap();

        let err = attach(None, Some("demo".into()), false, false, None, config, false)
            .unwrap_err()
            .to_string();
        assert!(
            !err.contains("failed to restore suspended VM"),
            "a corrupt marker must not start a restore: {err}"
        );
        assert!(err.contains("is not running"), "{err}");
    }

    #[test]
    fn a_stopped_vm_without_a_marker_keeps_the_hard_error() {
        use hegn_vm::manager::test_support::{config_with_assets, manager_for};

        let dir = tempfile::tempdir().unwrap();
        let config = config_with_assets(dir.path());
        manager_for(config.clone(), &dir.path().join("project"));

        let err = attach(None, Some("demo".into()), false, false, None, config, false)
            .unwrap_err()
            .to_string();
        assert!(err.contains("is not running"), "{err}");
        assert!(err.contains("hegn vm start demo"), "{err}");
    }

    #[test]
    fn attaching_a_vm_name_as_a_project_points_at_the_vm_flag() {
        let (_dir, config) = config();
        hegn_config::vm::VmStore::new(&config)
            .save(&VmConfig::from_config(&config, "rust", None))
            .unwrap();
        let err = attach(Some("rust".into()), None, false, false, None, config, false)
            .unwrap_err()
            .to_string();
        assert!(err.contains("is a VM, not a project"), "{err}");
        assert!(err.contains("hegn attach --vm rust"), "{err}");
    }

    #[test]
    fn serial_attach_lands_at_the_filesystem_root() {
        use hegn_config::Shell;

        assert_eq!(SERIAL_CONSOLE_CWD, "/");
        let typed = guest_cwd_command(Shell::Bash, SERIAL_CONSOLE_CWD, None);
        assert!(typed.starts_with("cd / "), "{typed}");
        assert!(!typed.contains("&&"), "{typed}");
        let fish = guest_cwd_command(Shell::Fish, SERIAL_CONSOLE_CWD, None);
        assert!(fish.starts_with("cd / "), "{fish}");
        assert!(fish.contains("; or printf"), "{fish}");
    }

    #[test]
    fn attach_skips_gone_members_instead_of_failing() {
        use chrono::Utc;
        use hegn_project::{ProjectEntry, ProjectKind, ProjectRegistry};

        let (dir, config) = config();
        let store = hegn_config::vm::VmStore::new(&config);
        let mut vm = VmConfig::from_config(&config, "rust", None);
        vm.primary = Some("parser".into());
        store.save(&vm).unwrap();

        let mut registry = ProjectRegistry::load(&config.state_dir).unwrap();
        let mut members = Vec::new();
        for name in ["parser", "cli"] {
            let path = dir.path().join("projects").join(name);
            std::fs::create_dir_all(&path).unwrap();
            let entry = ProjectEntry {
                name: name.into(),
                path: path.canonicalize().unwrap(),
                vm: None,
                read_only: false,
                kind: ProjectKind::External,
                parent: None,
                managed: false,
                hidden: false,
                created_at: Utc::now(),
            };
            registry.upsert(entry).unwrap();
            registry.assign(name, "rust", false).unwrap();
            members.push(path);
        }

        let vms = VmRegistry::new(config.clone());
        assert_eq!(
            attach_guest_path(&vms, &vm).unwrap().as_deref(),
            Some("/projects/parser")
        );

        // A gone primary must not fail the attach: the first present member is
        // used instead and the skipped one is only warned about.
        std::fs::remove_dir_all(&members[0]).unwrap();
        assert_eq!(
            attach_guest_path(&vms, &vm).unwrap().as_deref(),
            Some("/projects/cli")
        );

        std::fs::remove_dir_all(&members[1]).unwrap();
        assert_eq!(attach_guest_path(&vms, &vm).unwrap(), None);
    }

    #[test]
    fn auto_branch_and_no_branch_decide_the_session_branch() {
        assert!(should_create_session_branch(true, false));
        assert!(
            !should_create_session_branch(false, false),
            "auto_branch = false disables the branch"
        );
        assert!(
            !should_create_session_branch(true, true),
            "--no-branch always forces off"
        );
        assert!(!should_create_session_branch(false, true));
    }

    #[test]
    fn serial_is_forwarded_to_spawned_tmux_and_herdr_attaches() {
        let tmux = LaunchAction::Spawn {
            program: "tmux".into(),
            args: vec!["new-window".into(), "hegn attach --vm demo --no-bar".into()],
        };
        let LaunchAction::Spawn { args, .. } = forward_serial_transport(tmux, true) else {
            panic!("expected a spawn action");
        };
        assert!(args.last().unwrap().ends_with(" --serial"));
        assert!(args.last().unwrap().contains("--no-bar"));

        let herdr = LaunchAction::HerdrTab {
            command: "hegn attach --vm demo".into(),
            cwd: std::path::PathBuf::from("/tmp/demo"),
            label: "hegn-demo".into(),
            herdr_agent: Some("opencode".into()),
        };
        let LaunchAction::HerdrTab {
            command,
            herdr_agent,
            ..
        } = forward_serial_transport(herdr, true)
        else {
            panic!("expected a herdr action");
        };
        assert_eq!(command, "hegn attach --vm demo --serial");
        assert_eq!(herdr_agent.as_deref(), Some("opencode"));

        let ssh = LaunchAction::Spawn {
            program: "tmux".into(),
            args: vec!["new-window".into(), "hegn attach --vm demo".into()],
        };
        let LaunchAction::Spawn { args, .. } = forward_serial_transport(ssh, false) else {
            panic!("expected a spawn action");
        };
        assert_eq!(args.last().unwrap(), "hegn attach --vm demo");
    }

    #[test]
    fn herdr_agent_hint_comes_from_the_unprefixed_launch_command() {
        let action = LaunchAction::HerdrTab {
            command: "hegn attach --vm demo --command 'cd /projects/demo; opencode'".into(),
            cwd: std::path::PathBuf::from("/tmp/demo"),
            label: "hegn-demo".into(),
            herdr_agent: None,
        };
        let LaunchAction::HerdrTab { herdr_agent, .. } =
            with_herdr_agent_hint(action, Some("FOO=1 opencode --model x"))
        else {
            panic!("expected a herdr action");
        };
        assert_eq!(herdr_agent.as_deref(), Some("opencode"));

        let shell = LaunchAction::HerdrTab {
            command: "hegn attach --vm demo".into(),
            cwd: std::path::PathBuf::from("/tmp/demo"),
            label: "hegn-demo".into(),
            herdr_agent: None,
        };
        let LaunchAction::HerdrTab { herdr_agent, .. } = with_herdr_agent_hint(shell, None) else {
            panic!("expected a herdr action");
        };
        assert_eq!(herdr_agent, None);
    }
}
