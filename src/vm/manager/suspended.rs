//! Persisted marker for an idle-suspended VM.
//!
//! A suspend checkpoints the guest and then stops the VMM. The marker records
//! why the VM was stopped and which checkpoint should be restored on the next
//! attach. It lives next to `vm.toml` instead of under `run/`, because stopping
//! the VM removes the run-time state that the marker has to outlive.

use std::fs;
use std::path::PathBuf;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::config::Config;
use crate::session::snapshot::{AUTOSAVE_NOTE, SnapshotStore};
use crate::shared::fs::{read_to_string_bounded, write_private_atomic};
use crate::vm::config::VmConfig;
use crate::vm::hypervisor::VmState;

use super::VmManager;

const MARKER_FILE: &str = "suspended.json";

/// Maximum size of the suspended marker. It only carries a timestamp, a reason
/// and one snapshot name, so anything larger is corrupt.
const MAX_MARKER_BYTES: u64 = 64 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SuspendReason {
    Idle,
    Quit,
    Shutdown,
}

impl SuspendReason {
    /// Stable lowercase label, matching the serialized marker value.
    pub fn label(self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Quit => "quit",
            Self::Shutdown => "shutdown",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SuspendedRecord {
    pub reason: SuspendReason,
    pub suspended_at: DateTime<Utc>,
    pub snapshot: String,
}

impl SuspendedRecord {
    /// Marker for a checkpoint taken by the host-shutdown hook.
    pub fn shutdown(snapshot: impl Into<String>) -> Self {
        Self {
            reason: SuspendReason::Shutdown,
            suspended_at: Utc::now(),
            snapshot: snapshot.into(),
        }
    }
}

/// `<vms_dir>/<vm>/suspended.json`, deliberately outside `run/`.
pub fn marker_path(config: &Config, vm: &VmConfig) -> PathBuf {
    vm.dir(&config.vms_dir).join(MARKER_FILE)
}

/// Write the marker with private (`0600`) permissions.
///
/// The write is atomic: a crash leaves either the previous marker or the
/// complete new one, never a torn file that would make `attach` fail.
pub fn write(config: &Config, vm: &VmConfig, record: &SuspendedRecord) -> Result<()> {
    let path = marker_path(config, vm);
    let raw = serde_json::to_vec_pretty(record)
        .with_context(|| format!("failed to serialize {}", path.display()))?;
    write_private_atomic(&path, raw).with_context(|| format!("failed to write {}", path.display()))
}

/// Read the marker, or `None` when the VM is not suspended.
pub fn read(config: &Config, vm: &VmConfig) -> Result<Option<SuspendedRecord>> {
    let path = marker_path(config, vm);
    let raw = match read_to_string_bounded(&path, MAX_MARKER_BYTES) {
        Ok(raw) => raw,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(err) => {
            return Err(err).with_context(|| format!("failed to read {}", path.display()));
        }
    };
    let record = serde_json::from_str(&raw)
        .with_context(|| format!("failed to parse {}", path.display()))?;
    Ok(Some(record))
}

/// Best-effort marker read for control paths such as `attach` and `vm list`.
///
/// A torn or corrupt marker is treated as no marker, so a crash cannot turn a
/// stopped VM into an attach failure. Diagnostics such as `vm show` use the
/// strict [`read`] so corruption is still visible where it matters.
pub fn read_optional(config: &Config, vm: &VmConfig) -> Option<SuspendedRecord> {
    read(config, vm).unwrap_or_default()
}

/// Remove the marker. A missing marker is not an error.
pub fn clear(config: &Config, vm: &VmConfig) -> Result<()> {
    let path = marker_path(config, vm);
    match fs::remove_file(&path) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(err).with_context(|| format!("failed to remove {}", path.display())),
    }
}

impl VmManager {
    /// Checkpoint a running VM, then stop it and leave a marker for attach.
    ///
    /// The marker is written only after the checkpoint succeeded, so an attach
    /// can never try to restore a snapshot that does not exist.
    pub async fn suspend(&self, reason: SuspendReason) -> Result<()> {
        let paths = self.paths();
        if !paths.run_dir.is_dir() {
            bail!("no VM session found in {}", paths.run_dir.display());
        }
        let _lock = self.lock_wait(&paths, Duration::from_secs(60))?;
        if self.session().is_none() {
            bail!("no VM session found in {}", paths.run_dir.display());
        }
        let info = self.vm_info().await.with_context(|| {
            format!(
                "cannot suspend VM '{}': its VMM did not answer the API",
                self.vm.name
            )
        })?;
        if info.state != VmState::Running {
            bail!(
                "cannot suspend VM '{}' in state '{}': only a running VM can be suspended",
                self.vm.name,
                info.state.label()
            );
        }

        let snapshot_name = SnapshotStore::suggested_name("suspended");
        let meta = match self
            .create_snapshot_tagged_locked(&snapshot_name, Some(AUTOSAVE_NOTE))
            .await
        {
            Ok(meta) => meta,
            Err(err) => {
                // A marker from an earlier suspend must never point at a
                // checkpoint that this attempt failed to create.
                let _ = clear(&self.config, &self.vm);
                return Err(err);
            }
        };
        let record = SuspendedRecord {
            reason,
            suspended_at: Utc::now(),
            snapshot: meta.name.clone(),
        };
        // The marker intentionally outlives `run/`, so write it before the
        // stop removes that directory's contents.
        if let Err(err) = write(&self.config, &self.vm, &record) {
            return Err(err).context(format!(
                "VM '{}' was checkpointed as '{}' but its suspended marker could not be written",
                self.vm.name, meta.name
            ));
        }
        if let Err(err) = self.stop_locked(&paths) {
            // A marker that points at a still-running VM would make a later
            // attach restore an old checkpoint over the live guest.
            let _ = clear(&self.config, &self.vm);
            return Err(err).context(format!(
                "VM '{}' was checkpointed as '{}' but could not be stopped",
                self.vm.name, meta.name
            ));
        }
        Ok(())
    }

    /// Blocking entry point for synchronous callers such as host shutdown.
    pub fn suspend_blocking(&self, reason: SuspendReason) -> Result<()> {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .context("failed to build the suspend runtime")?;
        runtime.block_on(self.suspend(reason))
    }
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt;

    use super::*;
    use crate::vm::manager::test_support::{config_with_assets, manager};

    fn record() -> SuspendedRecord {
        SuspendedRecord {
            reason: SuspendReason::Idle,
            suspended_at: Utc::now(),
            snapshot: "suspended-20261204-120000".into(),
        }
    }

    #[test]
    fn record_round_trips_and_serializes_the_reason_lowercase() {
        let record = record();
        let json = serde_json::to_string(&record).unwrap();
        assert!(json.contains("\"reason\":\"idle\""), "{json}");
        let loaded: SuspendedRecord = serde_json::from_str(&json).unwrap();
        assert_eq!(loaded.reason, SuspendReason::Idle);
        assert_eq!(loaded.snapshot, record.snapshot);
        assert_eq!(loaded.suspended_at, record.suspended_at);
    }

    #[test]
    fn reason_labels_match_the_serialized_names() {
        assert_eq!(SuspendReason::Idle.label(), "idle");
        assert_eq!(SuspendReason::Quit.label(), "quit");
        assert_eq!(SuspendReason::Shutdown.label(), "shutdown");
    }

    #[test]
    fn shutdown_reason_serializes_as_lowercase() {
        let record = SuspendedRecord::shutdown("shutdown-20261204-120000");
        let json = serde_json::to_string(&record).unwrap();
        assert!(json.contains("\"reason\":\"shutdown\""), "{json}");
        let loaded: SuspendedRecord = serde_json::from_str(&json).unwrap();
        assert_eq!(loaded.reason, SuspendReason::Shutdown);
    }

    #[test]
    fn shutdown_record_names_the_checkpoint() {
        let before = Utc::now();
        let record = SuspendedRecord::shutdown("shutdown-20261204-120000");
        assert_eq!(record.reason, SuspendReason::Shutdown);
        assert_eq!(record.snapshot, "shutdown-20261204-120000");
        assert!(record.suspended_at >= before);
    }

    #[test]
    fn marker_lives_outside_the_run_directory() {
        let dir = tempfile::tempdir().unwrap();
        let manager = manager(config_with_assets(dir.path()), dir.path());
        let path = marker_path(manager.config(), manager.vm());
        assert_eq!(
            path,
            manager
                .config()
                .vms_dir
                .join(manager.vm().name.as_str())
                .join("suspended.json")
        );
        assert!(!path.starts_with(&manager.paths().run_dir));
    }

    #[test]
    fn marker_is_private_and_clear_ignores_a_missing_file() {
        let dir = tempfile::tempdir().unwrap();
        let manager = manager(config_with_assets(dir.path()), dir.path());
        let record = record();
        write(manager.config(), manager.vm(), &record).unwrap();

        let path = marker_path(manager.config(), manager.vm());
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600,
            "the marker records VM state and must stay private"
        );
        let loaded = read(manager.config(), manager.vm()).unwrap().unwrap();
        assert_eq!(loaded.reason, record.reason);
        assert_eq!(loaded.snapshot, record.snapshot);

        clear(manager.config(), manager.vm()).unwrap();
        assert!(!path.exists());
        assert!(read(manager.config(), manager.vm()).unwrap().is_none());
        clear(manager.config(), manager.vm()).unwrap();
    }

    #[test]
    fn read_optional_treats_a_corrupt_marker_as_absent() {
        let dir = tempfile::tempdir().unwrap();
        let manager = manager(config_with_assets(dir.path()), dir.path());
        let path = marker_path(manager.config(), manager.vm());
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, b"{not json").unwrap();

        assert!(read(manager.config(), manager.vm()).is_err());
        assert!(read_optional(manager.config(), manager.vm()).is_none());
    }

    #[test]
    fn suspend_without_a_run_directory_names_the_missing_session() {
        let dir = tempfile::tempdir().unwrap();
        let manager = manager(config_with_assets(dir.path()), dir.path());
        let err = manager
            .suspend_blocking(SuspendReason::Idle)
            .unwrap_err()
            .to_string();
        assert!(err.contains("no VM session found"), "{err}");
        assert!(err.contains(&manager.paths().run_dir.display().to_string()));
    }
}
