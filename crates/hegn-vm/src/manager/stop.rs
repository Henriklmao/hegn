//! VM shutdown: terminate the VMM, relay, every member virtiofsd, the profile
//! daemon, the autosave worker, the idle-suspend worker and the automatic update
//! worker, release runtime state and the guarded network reservation.
//!
//! Termination only happens after `process_matches` confirms that the recorded
//! PID still belongs to the expected executable. Workspaces are never removed.

use std::collections::BTreeSet;

use anyhow::{Result, bail};

use crate::hypervisor::{CloudHypervisorClient, VmState};
use hegn_network as network;
use hegn_session::snapshot::{AUTOSAVE_NOTE, SnapshotStore};

use super::VmManager;
use super::cleanup::{cleanup_files, indexed_pids};
use super::paths::VmPaths;
use super::process::{
    hegn_binary, read_pid, terminate, terminate_autosave, terminate_idle, terminate_relay,
    terminate_updatewatch,
};
use super::util::append_event_log;

/// How a stop treats the running guest state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StopOptions {
    /// Checkpoint a running VM before terminating it. The checkpoint is tagged
    /// [`AUTOSAVE_NOTE`] so the next start can auto-resume from it.
    pub snapshot: bool,
}

impl Default for StopOptions {
    fn default() -> Self {
        Self { snapshot: true }
    }
}

impl VmManager {
    /// Stop Cloud Hypervisor, the console relay, every member virtiofsd, the
    /// profile daemon and the autosave worker.
    ///
    /// Running SSH sessions end with the guest: the control TAP and its guest
    /// sshd disappear when the VMM exits. The per-VM keypair and `known_hosts`
    /// are intentionally kept so a later start can reuse the identity.
    ///
    /// By default a running guest is checkpointed first; [`Self::stop_with_options`]
    /// lets callers that immediately start or delete the VM skip that work.
    pub fn stop(&self) -> Result<()> {
        self.stop_with_options(StopOptions::default())
    }

    /// Stop the VM with explicit checkpoint behaviour.
    ///
    /// A failed checkpoint never aborts the stop: a dead VMM or a missing API
    /// socket must not leave hegn unable to terminate a VM.
    pub fn stop_with_options(&self, options: StopOptions) -> Result<()> {
        let paths = self.paths();
        if !paths.run_dir.is_dir() {
            bail!("no VM session found in {}", paths.run_dir.display());
        }
        let _lock = self.lock(&paths)?;
        // An explicit stop is not a suspend: a marker left by an earlier idle or
        // quit suspend must not make `hegn attach` auto-start an ordinary
        // stopped VM. `suspend()` calls `stop_locked` directly, so its own
        // marker survives the stop it performs.
        if let Err(err) = super::suspended::clear(&self.config, &self.vm) {
            append_event_log(
                &paths.event_log,
                &format!("warning: could not clear the suspended marker: {err:#}"),
            );
        }
        if self.unreadable_session() {
            super::repair::repair_unreadable_session_locked(&self.config, &self.vm, &paths)?;
            return Ok(());
        }
        if options.snapshot {
            self.checkpoint_before_stop(&paths);
        }
        self.stop_locked(&paths)
    }

    /// Checkpoint a running guest while the lifecycle lock is held.
    ///
    /// Best effort: every failure is logged and the stop continues, so a VMM
    /// that cannot answer the API can still be terminated.
    fn checkpoint_before_stop(&self, paths: &VmPaths) {
        let Some(session) = self.session() else {
            return;
        };
        // A zero pid means the session never recorded a live VMM (or a test
        // fixture); there is nothing to checkpoint.
        if session.vm_pid == 0 {
            return;
        }
        if super::update_lock::in_progress(paths) {
            append_event_log(
                &paths.event_log,
                "checkpoint before stop skipped while an update is in progress",
            );
            return;
        }
        // A deliberate pause must never be turned into a resume by stopping.
        // A missing or dead API socket is different: attempt the checkpoint so
        // the failure is visible in the log.
        if let Ok(info) = CloudHypervisorClient::new(&paths.api_socket).info_blocking()
            && info.state != VmState::Running
        {
            return;
        }
        let name = SnapshotStore::suggested_name("stop");
        let runtime = match tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
        {
            Ok(runtime) => runtime,
            Err(err) => {
                append_event_log(
                    &paths.event_log,
                    &format!("checkpoint before stop failed (continuing): {err:#}"),
                );
                return;
            }
        };
        match runtime.block_on(self.create_snapshot_tagged_locked(&name, Some(AUTOSAVE_NOTE))) {
            Ok(meta) => append_event_log(
                &paths.event_log,
                &format!("checkpoint before stop saved as {}", meta.name),
            ),
            Err(err) => append_event_log(
                &paths.event_log,
                &format!("checkpoint before stop failed (continuing): {err:#}"),
            ),
        }
    }

    /// Terminate a VM whose lifecycle lock the caller already holds.
    ///
    /// [`Self::stop_with_options`] and [`Self::suspend`] share this body so a
    /// checkpoint can be taken under the same lock without re-acquiring it.
    pub(super) fn stop_locked(&self, paths: &VmPaths) -> Result<()> {
        let hegn = hegn_binary()?;
        let session = self.session();
        let vm_pid = session
            .as_ref()
            .map(|session| session.vm_pid)
            .or_else(|| read_pid(&paths.vm_pid));
        let relay_pid = session
            .as_ref()
            .map(|session| session.relay_pid)
            .filter(|pid| *pid != 0)
            .or_else(|| read_pid(&paths.relay_pid));
        let profile_virtiofs_pid = session
            .as_ref()
            .map(|session| session.profile_virtiofs_pid)
            .filter(|pid| *pid != 0)
            .or_else(|| read_pid(&paths.profile_virtiofs_pid));
        let autosave_pid = read_pid(&paths.autosave_pid);
        let idle_pid = read_pid(&paths.idle_pid);
        let updatewatch_pid = read_pid(&paths.updatewatch_pid);

        // Members are recorded in both the session and the run directory. The
        // union covers a crash between spawning a daemon and writing the
        // session record; deduplication prevents double signals.
        let mut member_pids = BTreeSet::new();
        if let Some(session) = &session {
            member_pids.extend(
                session
                    .virtiofs_pids
                    .iter()
                    .copied()
                    .filter(|pid| *pid != 0),
            );
        }
        member_pids.extend(indexed_pids(paths).into_iter().map(|(_, pid)| pid));

        if vm_pid.is_none()
            && relay_pid.is_none()
            && member_pids.is_empty()
            && profile_virtiofs_pid.is_none()
            && autosave_pid.is_none()
            && idle_pid.is_none()
            && updatewatch_pid.is_none()
        {
            bail!("no VM session found in {}", paths.run_dir.display());
        }
        let vm_binary = self.trusted_vm_binary(session.as_ref().and_then(|s| s.vm_binary.as_ref()));
        let virtiofsd_bin = super::process::resolved_virtiofsd_bin(&self.config);

        unmount_sshfs_for_stop(
            &self.config,
            &self.vm.name,
            &paths.event_log,
            super::mount::unmount_vm,
        );

        if let Some(pid) = vm_pid {
            terminate(pid, &vm_binary);
        }
        if let Some(pid) = relay_pid {
            terminate_relay(pid, &hegn);
        }
        for pid in member_pids {
            terminate(pid, &virtiofsd_bin);
        }
        if let Some(pid) = profile_virtiofs_pid {
            terminate(pid, &virtiofsd_bin);
        }
        if let Some(pid) = autosave_pid {
            terminate_autosave(pid, &hegn);
        }
        if let Some(pid) = idle_pid {
            // `terminate_idle` refuses our own pid: the worker itself reaches
            // this path through `suspend`.
            terminate_idle(pid, &hegn);
        }
        if let Some(pid) = updatewatch_pid {
            // `terminate_updatewatch` refuses our own pid: a rollback reaches
            // this path from inside the update worker.
            terminate_updatewatch(pid, &hegn);
        }
        cleanup_files(paths);
        network::release(&self.config, &self.vm.name);
        Ok(())
    }
}

/// Best-effort unmount of a VM's SSHFS guest mount before stop tears it down.
///
/// A normal unmount that fails (for example because a file manager still holds
/// the mount open) falls back to a lazy unmount. Errors are logged and never
/// fail the VM stop; a VM that was never mounted is a cheap no-op.
fn unmount_sshfs_for_stop(
    config: &hegn_config::Config,
    vm: &str,
    event_log: &std::path::Path,
    unmount: impl Fn(&hegn_config::Config, &str, bool) -> Result<()>,
) {
    match unmount(config, vm, false) {
        Ok(()) => {}
        Err(err) => match unmount(config, vm, true) {
            Ok(()) => append_event_log(
                event_log,
                &format!("sshfs unmount for VM '{vm}' failed ({err:#}); fell back to lazy unmount"),
            ),
            Err(lazy_err) => append_event_log(
                event_log,
                &format!(
                    "warning: could not unmount sshfs for VM '{vm}': {err:#}; lazy unmount also \
                     failed: {lazy_err:#}"
                ),
            ),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::{StopOptions, unmount_sshfs_for_stop};
    use crate::manager::test_support::{config_with_assets, manager};

    #[test]
    fn stop_options_snapshot_by_default() {
        assert!(StopOptions::default().snapshot);
    }

    #[test]
    fn stop_logs_a_busy_unmount_and_falls_back_to_lazy() {
        let dir = tempfile::tempdir().unwrap();
        let config = config_with_assets(dir.path());
        let log_path = dir.path().join("hegn.log");
        let calls = std::cell::RefCell::new(Vec::new());

        unmount_sshfs_for_stop(&config, "demo", &log_path, |_, vm, lazy| {
            calls.borrow_mut().push((vm.to_string(), lazy));
            if lazy {
                Ok(())
            } else {
                Err(anyhow::anyhow!("Device or resource busy"))
            }
        });

        assert_eq!(
            *calls.borrow(),
            vec![("demo".to_string(), false), ("demo".to_string(), true)]
        );
        let log = std::fs::read_to_string(&log_path).unwrap();
        assert!(log.contains("fell back to lazy unmount"), "{log}");
        assert!(log.contains("Device or resource busy"), "{log}");
    }

    #[test]
    fn stop_ignores_total_unmount_failure_and_logs_it() {
        let dir = tempfile::tempdir().unwrap();
        let config = config_with_assets(dir.path());
        let log_path = dir.path().join("hegn.log");
        let calls = std::cell::RefCell::new(0);

        unmount_sshfs_for_stop(&config, "demo", &log_path, |_, _, _| {
            *calls.borrow_mut() += 1;
            Err(anyhow::anyhow!("unmount failed"))
        });

        assert_eq!(*calls.borrow(), 2);
        let log = std::fs::read_to_string(&log_path).unwrap();
        assert!(log.contains("could not unmount sshfs"), "{log}");
        assert!(log.contains("lazy unmount also failed"), "{log}");
    }

    #[test]
    fn successful_stop_unmount_does_not_write_an_event_log_line() {
        let dir = tempfile::tempdir().unwrap();
        let config = config_with_assets(dir.path());
        let log_path = dir.path().join("hegn.log");

        unmount_sshfs_for_stop(&config, "demo", &log_path, |_, _, _| Ok(()));

        assert!(!log_path.exists());
    }

    #[test]
    fn stop_archives_an_unreadable_session() {
        let dir = tempfile::tempdir().unwrap();
        let manager = manager(config_with_assets(dir.path()), dir.path());
        let paths = manager.paths();
        paths.ensure().unwrap();
        std::fs::write(&paths.session, b"{not json").unwrap();

        manager.stop().unwrap();
        assert!(!paths.session.exists());
        let archive = std::fs::read_dir(&paths.run_dir)
            .unwrap()
            .flatten()
            .find(|entry| entry.file_name().to_string_lossy().starts_with("stale-"))
            .expect("archive directory");
        assert_eq!(
            std::fs::read(archive.path().join("session.json")).unwrap(),
            b"{not json"
        );
    }

    #[test]
    fn stop_without_session_errors() {
        let dir = tempfile::tempdir().unwrap();
        let manager = manager(config_with_assets(dir.path()), dir.path());
        assert!(manager.stop().is_err());
        assert!(!manager.is_running());
    }

    #[test]
    fn explicit_stop_clears_a_stale_suspended_marker() {
        use crate::manager::{SuspendedRecord, suspended};

        let dir = tempfile::tempdir().unwrap();
        let manager = manager(config_with_assets(dir.path()), dir.path());
        let paths = manager.paths();
        paths.ensure().unwrap();
        suspended::write(
            manager.config(),
            manager.vm(),
            &SuspendedRecord::shutdown("shutdown-20261204-120000"),
        )
        .unwrap();
        assert!(
            suspended::marker_path(manager.config(), manager.vm()).is_file(),
            "test setup must create the marker"
        );

        // No session and no pid files: the stop fails, but clearing the marker
        // happens first so `attach` can never auto-start this VM.
        assert!(manager.stop().is_err());
        assert!(
            !suspended::marker_path(manager.config(), manager.vm()).exists(),
            "an explicit stop must clear a stale suspend marker"
        );
    }

    #[test]
    fn stop_without_a_run_directory_names_the_missing_session() {
        let dir = tempfile::tempdir().unwrap();
        let manager = manager(config_with_assets(dir.path()), dir.path());
        let paths = manager.paths();
        let err = manager.stop().unwrap_err().to_string();
        assert!(err.contains("no VM session found"), "{err}");
        assert!(err.contains(&paths.run_dir.display().to_string()), "{err}");
        assert!(!paths.run_dir.exists(), "stop must not create state");
    }

    #[test]
    fn stop_removes_runtime_state_but_keeps_the_workspace() {
        use chrono::Utc;

        use crate::manager::SessionRecord;
        use hegn_config::Harness;

        let dir = tempfile::tempdir().unwrap();
        let config = config_with_assets(dir.path());
        let project = dir.path().join("project");
        std::fs::create_dir_all(&project).unwrap();
        std::fs::write(project.join("README.md"), b"hello\n").unwrap();
        let manager = manager(config, dir.path());
        let paths = manager.paths();
        paths.ensure().unwrap();
        let record = SessionRecord {
            project: project.clone(),
            workspace: project.clone(),
            vm: "demo".into(),
            harness: Harness::Shell,
            started_at: Utc::now(),
            // Zero disables termination; this test exercises cleanup only.
            vm_pid: 0,
            vm_binary: None,
            relay_pid: 0,
            virtiofs_pids: vec![0, 0],
            profile_virtiofs_pid: 0,
            boot_args: String::new(),
            serial_log: None,
            membership: Vec::new(),
            guest_ip: None,
            ssh_user: None,
        };
        std::fs::write(&paths.session, serde_json::to_string(&record).unwrap()).unwrap();
        std::fs::write(&paths.vm_pid, b"0").unwrap();
        std::fs::write(&paths.cloud_init, b"seed").unwrap();
        std::fs::write(&paths.membership, b"{}").unwrap();
        std::fs::write(paths.virtiofs_pid(0), b"0").unwrap();

        manager
            .stop_with_options(StopOptions { snapshot: false })
            .unwrap();

        assert!(!paths.session.exists());
        assert!(!paths.vm_pid.exists());
        assert!(!paths.cloud_init.exists());
        assert!(!paths.membership.exists());
        assert!(!paths.virtiofs_pid(0).exists());
        assert!(
            !paths.run_dir.join("mnt").exists(),
            "stop must not create a mountpoint for a VM that was never mounted"
        );
        assert!(project.join("README.md").is_file());
    }

    #[test]
    fn a_failed_checkpoint_does_not_block_stop() {
        use chrono::Utc;

        use crate::manager::SessionRecord;
        use hegn_config::Harness;

        let dir = tempfile::tempdir().unwrap();
        let manager = manager(config_with_assets(dir.path()), dir.path());
        let paths = manager.paths();
        paths.ensure().unwrap();
        let pid = std::process::id();
        let record = SessionRecord {
            project: dir.path().join("project"),
            workspace: dir.path().join("project"),
            vm: "demo".into(),
            harness: Harness::Shell,
            started_at: Utc::now(),
            // A recorded pid without an API socket: the checkpoint cannot
            // succeed, but the stop must still remove the runtime state.
            vm_pid: pid,
            vm_binary: None,
            relay_pid: 0,
            virtiofs_pids: Vec::new(),
            profile_virtiofs_pid: 0,
            boot_args: String::new(),
            serial_log: None,
            membership: Vec::new(),
            guest_ip: None,
            ssh_user: None,
        };
        std::fs::write(&paths.session, serde_json::to_string(&record).unwrap()).unwrap();
        std::fs::write(&paths.vm_pid, pid.to_string()).unwrap();

        manager
            .stop_with_options(StopOptions { snapshot: true })
            .unwrap();

        assert!(!paths.session.exists());
        assert!(!paths.vm_pid.exists());
        let log = std::fs::read_to_string(&paths.event_log).unwrap();
        assert!(log.contains("checkpoint before stop failed"), "{log}");
    }

    #[test]
    fn stop_ignores_pid_files_that_are_out_of_range() {
        let dir = tempfile::tempdir().unwrap();
        let manager = manager(config_with_assets(dir.path()), dir.path());
        let paths = manager.paths();
        paths.ensure().unwrap();
        // Parses as a u32 but is not a valid positive pid_t, so termination is
        // skipped and only stale runtime files are removed.
        std::fs::write(&paths.vm_pid, b"4000000000").unwrap();

        manager.stop().unwrap();
        assert!(!paths.vm_pid.exists());
    }

    #[test]
    fn stop_kills_every_indexed_member_daemon() {
        let dir = tempfile::tempdir().unwrap();
        let mut config = config_with_assets(dir.path());
        // Use a real host process as the "virtiofsd" and point the trusted
        // binary at the same executable; the identity check then permits the
        // signal instead of refusing an unrelated process.
        config.virtiofsd_bin = std::path::PathBuf::from("/bin/sleep");
        let manager = manager(config, dir.path());
        let paths = manager.paths();
        paths.ensure().unwrap();

        let mut children: Vec<std::process::Child> = (0..3)
            .map(|_| {
                std::process::Command::new("/bin/sleep")
                    .arg("30")
                    .spawn()
                    .expect("sleep must be available")
            })
            .collect();
        for (index, child) in children.iter().enumerate() {
            std::fs::write(paths.virtiofs_pid(index), child.id().to_string()).unwrap();
        }

        manager.stop().unwrap();
        for (index, child) in children.iter_mut().enumerate() {
            let status = child.wait().unwrap();
            assert!(
                !status.success(),
                "member {index} should have been terminated: {status}"
            );
            assert!(!paths.virtiofs_pid(index).exists());
        }
    }

    #[test]
    fn checkpoint_before_stop_is_skipped_while_an_update_holds_the_lock() {
        use chrono::Utc;

        use crate::manager::{SessionRecord, update_lock};
        use hegn_config::Harness;

        let dir = tempfile::tempdir().unwrap();
        let manager = manager(config_with_assets(dir.path()), dir.path());
        let paths = manager.paths();
        paths.ensure().unwrap();
        let pid = std::process::id();
        let record = SessionRecord {
            project: dir.path().join("project"),
            workspace: dir.path().join("project"),
            vm: "demo".into(),
            harness: Harness::Shell,
            started_at: Utc::now(),
            vm_pid: pid,
            vm_binary: None,
            relay_pid: 0,
            virtiofs_pids: Vec::new(),
            profile_virtiofs_pid: 0,
            boot_args: String::new(),
            serial_log: None,
            membership: Vec::new(),
            guest_ip: None,
            ssh_user: None,
        };
        std::fs::write(&paths.session, serde_json::to_string(&record).unwrap()).unwrap();
        std::fs::write(&paths.vm_pid, pid.to_string()).unwrap();

        let update_guard = update_lock::acquire(&paths).unwrap();
        manager
            .stop_with_options(StopOptions { snapshot: true })
            .unwrap();
        drop(update_guard);

        let log = std::fs::read_to_string(&paths.event_log).unwrap();
        assert!(
            log.contains("checkpoint before stop skipped while an update is in progress"),
            "{log}"
        );
    }
}
