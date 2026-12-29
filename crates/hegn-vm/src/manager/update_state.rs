//! Host-side persisted update state (`<vm>/updates.json`).
//!
//! The file is private (`0600`), atomically replaced and never read through a
//! symlink. Unknown keys inside the state are rejected by the model's serde
//! attributes.

use std::io;
use std::path::PathBuf;

use anyhow::{Context, Result};
use hegn_agent::update::UpdateState;
use hegn_config::Config;
use hegn_config::vm::VmConfig;
use hegn_shared::fs::{create_private_dir, read_to_string_bounded, write_private_atomic};

/// File name of the per-VM update state inside the VM directory.
pub const UPDATE_STATE_FILE: &str = "updates.json";

/// Largest state file hegn will read.
const MAX_UPDATE_STATE_BYTES: u64 = 256 * 1024;

/// Path of the persisted update state for one VM.
pub fn path(config: &Config, vm: &VmConfig) -> PathBuf {
    vm.dir(&config.vms_dir).join(UPDATE_STATE_FILE)
}

/// Load the persisted update state, returning the default for a missing file.
///
/// # Errors
///
/// Returns an error when the state path is a symlink or not a regular file, is
/// larger than 256 KiB, or contains malformed JSON.
pub fn load(config: &Config, vm: &VmConfig) -> Result<UpdateState> {
    let path = path(config, vm);
    let raw = match read_to_string_bounded(&path, MAX_UPDATE_STATE_BYTES) {
        Ok(raw) => raw,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(UpdateState::default()),
        Err(error) => {
            return Err(error).with_context(|| format!("failed to read {}", path.display()));
        }
    };
    let state: UpdateState = serde_json::from_str(&raw)
        .with_context(|| format!("failed to parse {}", path.display()))?;
    Ok(state)
}

/// Atomically persist the update state as a private regular file.
///
/// A symlinked VM directory is refused instead of replaced; a symlink at the
/// state path itself is replaced by the atomic rename without following it.
///
/// # Errors
///
/// Returns an error when the serialized state cannot be written or synced.
pub fn save(config: &Config, vm: &VmConfig, state: &UpdateState) -> Result<()> {
    let dir = vm.dir(&config.vms_dir);
    create_private_dir(&dir)
        .with_context(|| format!("failed to secure VM directory {}", dir.display()))?;
    let path = dir.join(UPDATE_STATE_FILE);
    let raw = serde_json::to_vec_pretty(state)
        .with_context(|| format!("failed to serialize {}", path.display()))?;
    write_private_atomic(&path, raw).with_context(|| format!("failed to write {}", path.display()))
}

#[cfg(test)]
#[allow(clippy::field_reassign_with_default)]
mod tests {
    use super::*;
    use hegn_agent::update::{CheckSource, UpdateEntries};
    use std::fs;
    use std::os::unix::fs::PermissionsExt;

    fn config(dir: &std::path::Path) -> Config {
        let mut config = Config::default();
        config.vms_dir = dir.join("vms");
        config
    }

    fn vm(name: &str) -> VmConfig {
        VmConfig {
            name: name.into(),
            ..VmConfig::default()
        }
    }

    #[test]
    fn missing_state_loads_as_default_without_creating_a_file() {
        let dir = tempfile::tempdir().unwrap();
        let config = config(dir.path());
        let vm = vm("demo");
        let state = load(&config, &vm).unwrap();
        assert_eq!(state, UpdateState::default());
        assert!(!path(&config, &vm).exists());
    }

    #[test]
    fn state_round_trips_as_a_private_atomic_file() {
        let dir = tempfile::tempdir().unwrap();
        let config = config(dir.path());
        let vm = vm("demo");
        let state = UpdateState {
            checked_at: Some(chrono::Utc::now()),
            source: Some(CheckSource::Manual),
            entries: UpdateEntries::default(),
            fingerprint: Some("sha256:abc".into()),
            update_epoch: 3,
            reason: Some("network is off".into()),
            ..UpdateState::default()
        };

        save(&config, &vm, &state).unwrap();
        assert_eq!(load(&config, &vm).unwrap(), state);
        assert_eq!(
            fs::metadata(path(&config, &vm))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
        let leftovers: Vec<_> = fs::read_dir(path(&config, &vm).parent().unwrap())
            .unwrap()
            .flatten()
            .map(|entry| entry.file_name())
            .filter(|name| name.to_string_lossy().contains(".tmp-"))
            .collect();
        assert!(leftovers.is_empty(), "{leftovers:?}");
    }

    #[test]
    fn load_rejects_a_symlinked_state_without_reading_its_target() {
        let dir = tempfile::tempdir().unwrap();
        let config = config(dir.path());
        let vm = vm("demo");
        save(&config, &vm, &UpdateState::default()).unwrap();
        let state_path = path(&config, &vm);
        let real = dir.path().join("real.json");
        fs::rename(&state_path, &real).unwrap();
        std::os::unix::fs::symlink(&real, &state_path).unwrap();

        let err = load(&config, &vm).unwrap_err();
        assert!(format!("{err:#}").contains("updates.json"), "{err:#}");
    }

    #[test]
    fn save_refuses_a_symlinked_vm_directory() {
        let dir = tempfile::tempdir().unwrap();
        let config = config(dir.path());
        let vm = vm("demo");
        let trap = dir.path().join("trap");
        fs::create_dir(&trap).unwrap();
        fs::create_dir_all(&config.vms_dir).unwrap();
        std::os::unix::fs::symlink(&trap, config.vms_dir.join("demo")).unwrap();

        assert!(save(&config, &vm, &UpdateState::default()).is_err());
        assert!(!trap.join(UPDATE_STATE_FILE).exists());
    }

    #[test]
    fn load_rejects_corrupt_and_oversized_state() {
        let dir = tempfile::tempdir().unwrap();
        let config = config(dir.path());
        let vm = vm("demo");
        let state_path = path(&config, &vm);
        fs::create_dir_all(state_path.parent().unwrap()).unwrap();

        fs::write(&state_path, b"{not json").unwrap();
        let err = load(&config, &vm).unwrap_err();
        assert!(format!("{err:#}").contains("failed to parse"), "{err:#}");

        fs::write(&state_path, vec![b' '; MAX_UPDATE_STATE_BYTES as usize + 1]).unwrap();
        let err = load(&config, &vm).unwrap_err();
        assert!(
            format!("{err:#}").contains("exceeds maximum size"),
            "{err:#}"
        );
    }
}
