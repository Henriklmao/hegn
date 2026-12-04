//! Checkpoint-only work for a host shutdown.
//!
//! The systemd hook re-executes hegn with a private first argument. This path
//! never stops or boots a VM: it takes an automatic checkpoint of every running
//! guest, writes a `suspended.json` marker with reason `shutdown`, and leaves
//! the guest to die with the host so the next `hegn attach`/`start` can resume
//! instead of cold-booting. A VM that cannot be checkpointed is logged and
//! skipped, never cold-booted.

use std::time::Duration;

use crate::config::Config;
use crate::session::snapshot::{AUTOSAVE_NOTE, SnapshotStore};
use crate::vm::config::VmStore;
use crate::vm::hypervisor::{CloudHypervisorClient, VmState};
use anyhow::{Context, Result};

use super::VmManager;
use super::paths::VmPaths;
use super::suspended::{self, SuspendedRecord};
use super::util::append_event_log;

/// Hidden first argument used by the host-shutdown hook.
pub const INTERNAL_ARG: &str = "__shutdown-checkpoint";

/// Is this process the internal shutdown checkpoint worker?
pub fn requested() -> bool {
    requested_in(std::env::args_os())
}

fn requested_in(args: impl Iterator<Item = std::ffi::OsString>) -> bool {
    args.into_iter()
        .nth(1)
        .is_some_and(|arg| arg == INTERNAL_ARG)
}

/// Pure matcher, split out so the hidden argument can be tested without process
/// environment manipulation.
pub fn is_shutdown_arg(arg: &str) -> bool {
    arg == INTERNAL_ARG
}

/// Entry point for the shutdown worker, called from `main`.
pub fn run_from_current_args() -> Result<()> {
    let config = Config::load()?;
    checkpoint_all_on_shutdown(&config)
}

/// Checkpoint every running VM once, without stopping or booting anything.
///
/// Individual VM failures are logged and do not fail the run: a shutdown must
/// still complete when one guest is wedged or its lock is held.
pub fn checkpoint_all_on_shutdown(config: &Config) -> Result<()> {
    let vms = VmStore::new(config).list()?;
    if vms.is_empty() {
        return Ok(());
    }
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .context("failed to build the shutdown checkpoint runtime")?;

    for vm in vms {
        let paths = VmPaths::from_vm(config, &vm);
        if !paths.run_dir.is_dir() {
            continue;
        }
        let manager = match VmManager::new(config.clone(), vm.clone()) {
            Ok(manager) => manager,
            Err(err) => {
                log_shutdown(
                    &paths,
                    &format!("shutdown-checkpoint: cannot load VM '{}': {err:#}", vm.name),
                );
                continue;
            }
        };
        // A lifecycle command may still hold the lock; do not stall shutdown for
        // long enough to hit the systemd timeout.
        let _lock = match manager.lock_wait(&paths, Duration::from_secs(5)) {
            Ok(lock) => lock,
            Err(err) => {
                log_shutdown(
                    &paths,
                    &format!(
                        "shutdown-checkpoint: skipping VM '{}': {err:#}",
                        manager.vm().name
                    ),
                );
                continue;
            }
        };
        let Some(session) = manager.session() else {
            continue;
        };
        if session.vm_pid == 0 {
            continue;
        }
        // Only a running guest can be paused and written out. A paused VM is a
        // deliberate state, and a dead VMM has no state left to capture.
        let info = match CloudHypervisorClient::new(&paths.api_socket).info_blocking() {
            Ok(info) => info,
            Err(_) => continue,
        };
        if info.state != VmState::Running {
            continue;
        }

        let name = SnapshotStore::suggested_name("shutdown");
        match runtime.block_on(manager.create_snapshot_tagged_locked(&name, Some(AUTOSAVE_NOTE))) {
            Ok(meta) => {
                log_shutdown(
                    &paths,
                    &format!(
                        "shutdown-checkpoint: saved VM '{}' as {}",
                        manager.vm().name,
                        meta.name
                    ),
                );
                // The marker makes `hegn attach` restore the checkpoint after
                // the reboot instead of reporting "no running VM". Write it
                // while the lifecycle lock is still held so a concurrent start
                // cannot observe a checkpoint without its marker.
                if let Err(err) = suspended::write(
                    config,
                    manager.vm(),
                    &SuspendedRecord::shutdown(meta.name.clone()),
                ) {
                    log_shutdown(
                        &paths,
                        &format!(
                            "shutdown-checkpoint: VM '{}' was checkpointed as '{}' but its \
                             suspended marker could not be written: {err:#}",
                            manager.vm().name,
                            meta.name
                        ),
                    );
                }
            }
            Err(err) => log_shutdown(
                &paths,
                &format!(
                    "shutdown-checkpoint: VM '{}' could not be checkpointed: {err:#}",
                    manager.vm().name
                ),
            ),
        }
    }
    Ok(())
}

fn log_shutdown(paths: &VmPaths, message: &str) {
    append_event_log(&paths.event_log, message);
    eprintln!("hegn: {message}");
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::vm::manager::test_support::config_with_assets;

    #[test]
    fn only_the_private_argument_requests_a_shutdown_checkpoint() {
        assert!(is_shutdown_arg(INTERNAL_ARG));
        assert!(is_shutdown_arg("__shutdown-checkpoint"));
        assert!(!is_shutdown_arg("__autosnapshot"));
        assert!(!is_shutdown_arg(""));
    }

    fn args_from(values: &[&str]) -> Vec<std::ffi::OsString> {
        values.iter().map(std::ffi::OsString::from).collect()
    }

    #[test]
    fn requested_in_matches_only_the_second_argument() {
        assert!(requested_in(
            args_from(&["/usr/bin/hegn", INTERNAL_ARG]).into_iter()
        ));
        assert!(!requested_in(
            args_from(&["/usr/bin/hegn", "__autosnapshot"]).into_iter()
        ));
        assert!(!requested_in(args_from(&["/usr/bin/hegn"]).into_iter()));
        assert!(!requested_in(args_from(&[INTERNAL_ARG]).into_iter()));
    }

    #[test]
    fn a_non_utf8_argument_does_not_match_and_does_not_panic() {
        use std::os::unix::ffi::OsStringExt;

        let mut args = args_from(&["/usr/bin/hegn"]);
        args.push(std::ffi::OsString::from_vec(vec![0xff, 0xfe]));
        assert!(!requested_in(args.into_iter()));
    }

    #[test]
    fn checkpointing_an_empty_store_is_ok() {
        let dir = tempfile::tempdir().unwrap();
        let config = config_with_assets(dir.path());
        checkpoint_all_on_shutdown(&config).unwrap();
    }

    #[test]
    fn a_vm_without_a_run_directory_is_skipped() {
        let dir = tempfile::tempdir().unwrap();
        let config = config_with_assets(dir.path());
        let manager = crate::vm::manager::test_support::manager(config.clone(), dir.path());
        assert!(!manager.paths().run_dir.exists());

        checkpoint_all_on_shutdown(&config).unwrap();
        assert!(!manager.paths().run_dir.exists(), "shutdown must not boot");
    }
}
