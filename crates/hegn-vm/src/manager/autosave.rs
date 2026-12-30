//! Detached periodic snapshot worker.
//!
//! A running VM is checkpointed every `snapshot_interval_secs` so a later
//! `start` can restore the newest checkpoint instead of cold booting. The
//! worker is a small `hegn __autosnapshot --vm <name>` process: like the
//! console relay it outlives the CLI/TUI that spawned it and stops as soon as
//! the VM is gone.
//!
//! Only snapshots tagged [`AUTOSAVE_NOTE`] are eligible for retention pruning
//! and automatic restore. Manual checkpoints are never touched.
//!
//! Snapshot restore rewinds guest RAM/CPU but not the writable rootfs, so an
//! automatic checkpoint is a *best-effort* fast-resume aid, not a crash-
//! consistent disk backup.

use std::fs::OpenOptions;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::Duration;

use anyhow::{Context, Result, bail};

use crate::hypervisor::VmState;
use crate::registry::VmRegistry;
use hegn_config::Config;
use hegn_config::vm::{VmConfig, VmStore};
use hegn_session::snapshot::{AUTOSAVE_NOTE, SnapshotStore};
use hegn_shared::process::executable_matches;

use super::paths::VmPaths;
use super::process::read_pid;
use super::util::{append_event_log, write_private};

/// Hidden first argument used to start the worker from [`spawn`].
pub const INTERNAL_ARG: &str = "__autosnapshot";

/// Prefix of every automatic snapshot name.
const NAME_PREFIX: &str = "autosave";

/// Is this process the internal automatic snapshot worker?
pub fn requested() -> bool {
    std::env::args_os()
        .nth(1)
        .is_some_and(|arg| arg == INTERNAL_ARG)
}

/// Entry point for the detached worker, called from `main`.
pub fn run_from_current_args() -> Result<()> {
    let vm =
        parse_args(std::env::args_os().skip(2)).context("invalid automatic snapshot arguments")?;
    let config = Config::load()?;
    run_worker(&config, &vm)
}

fn parse_args(args: impl Iterator<Item = std::ffi::OsString>) -> Result<String> {
    let mut vm = None;
    let mut args = args.peekable();
    while let Some(flag) = args.next() {
        match flag.to_str() {
            // `--instance` is the pre-v2 spelling; keep reading it so a worker
            // spawned by an older hegn survives an upgrade.
            Some("--vm") | Some("--instance") => {
                vm = Some(
                    args.next()
                        .context("missing value for --vm")?
                        .into_string()
                        .map_err(|_| anyhow::anyhow!("VM name is not valid UTF-8"))?,
                );
            }
            _ => bail!("unknown autosnapshot argument {flag:?}"),
        }
    }
    let vm = vm.context("missing --vm")?;
    if vm.is_empty() {
        bail!("VM name must not be empty");
    }
    Ok(vm)
}

/// Does `pid` still run the automatic snapshot worker?
pub fn process_matches(pid: u32, binary: &Path) -> bool {
    if !executable_matches(pid, binary) {
        return false;
    }
    let Ok(cmdline) = std::fs::read(format!("/proc/{pid}/cmdline")) else {
        return false;
    };
    cmdline
        .split(|byte| *byte == 0)
        .any(|arg| arg == INTERNAL_ARG.as_bytes())
}

/// Start the worker for a VM that is already running.
///
/// Returns the existing pid when a matching worker is still alive. A stale pid
/// file is replaced. The child is left detached; a reaper thread avoids a
/// zombie while the parent (usually the TUI) is alive.
///
/// `periodic_snapshots` is the VM's own setting (`vm.toml`), never the global
/// default that only seeded the VM when it was created. `config` is accepted so
/// start and restore share one entry point; no autosave setting is read from it.
pub(crate) fn spawn(_config: &Config, vm: &VmConfig, paths: &VmPaths) -> Result<u32> {
    if !vm.periodic_snapshots {
        return Ok(0);
    }
    let exe =
        hegn_shared::process::current_exe().context("failed to locate the hegn executable")?;
    spawn_with(&exe, vm, paths)
}

/// Spawn the worker executable. Split out so tests can inject a short-lived
/// process instead of launching the real hegn binary.
fn spawn_with(exe: &Path, vm: &VmConfig, paths: &VmPaths) -> Result<u32> {
    if let Some(pid) = read_pid(&paths.autosave_pid)
        && process_matches(pid, exe)
    {
        return Ok(pid);
    }
    let stderr = OpenOptions::new()
        .create(true)
        .truncate(true)
        .write(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(&paths.autosave_log)
        .with_context(|| format!("failed to open {}", paths.autosave_log.display()))?;
    let mut child = Command::new(exe)
        .arg(INTERNAL_ARG)
        .arg("--vm")
        .arg(&vm.name)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::from(stderr))
        .spawn()
        .context("failed to spawn the automatic snapshot worker")?;
    let pid = child.id();
    if let Err(err) = write_private(&paths.autosave_pid, pid.to_string()) {
        // Without the pid file the worker cannot be stopped or replaced by
        // identity, so do not leak it.
        let _ = child.kill();
        let _ = child.wait();
        return Err(err).context("failed to record the automatic snapshot pid");
    }
    reaper(child);
    Ok(pid)
}

fn reaper(mut child: Child) {
    let _ = std::thread::Builder::new()
        .name("hegn-autosave-reaper".into())
        .spawn(move || {
            let _ = child.wait();
        });
}

/// Automatic-snapshot settings read from one VM's own `vm.toml`.
///
/// The global config only seeds a new [`VmConfig`]; after that, interval and
/// retention belong to the VM.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct AutosavePolicy {
    enabled: bool,
    interval: Duration,
    keep: u32,
}

impl AutosavePolicy {
    fn for_vm(vm: &VmConfig) -> Self {
        Self {
            enabled: vm.periodic_snapshots,
            interval: Duration::from_secs(vm.snapshot_interval_secs.max(30)),
            keep: vm.snapshot_keep.max(1),
        }
    }
}

/// Load the worker policy from the persisted `vm.toml` of `name`.
fn worker_policy(config: &Config, name: &str) -> Result<AutosavePolicy> {
    Ok(AutosavePolicy::for_vm(&VmStore::new(config).load(name)?))
}

/// Loop until the VM disappears, checkpointing it every interval.
fn run_worker(config: &Config, name: &str) -> Result<()> {
    // Re-read the policy from `vm.toml`: a spawn from an older hegn, or a
    // manual worker invocation, must not keep snapshoting a VM that disabled it.
    let policy = worker_policy(config, name)?;
    if !policy.enabled {
        return Ok(());
    }
    let registry = VmRegistry::new(config.clone());
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .context("failed to build the autosnapshot runtime")?;

    loop {
        std::thread::sleep(policy.interval);
        let manager = match registry.manager_by_name(name) {
            Ok(manager) => manager,
            // The VM was deleted while it was running.
            Err(_) => return Ok(()),
        };
        if !manager.is_running() {
            return Ok(());
        }
        // Never turn a deliberate pause into a resume. Only a running guest is
        // a suitable checkpoint.
        match runtime.block_on(manager.vm_info()) {
            Ok(info) if info.state == VmState::Running => {}
            Ok(_) => continue,
            Err(_) => return Ok(()),
        }
        let paths = manager.paths();
        // Hold a shared update-lock for the full snapshot and prune so an
        // update cannot start between this check and the snapshot itself.
        let _update_guard = match super::update_lock::acquire_shared(&paths) {
            Ok(Some(guard)) => guard,
            Ok(None) => {
                append_event_log(
                    &paths.event_log,
                    "autosnapshot: skipped while an update is running",
                );
                continue;
            }
            Err(err) => {
                append_event_log(
                    &paths.event_log,
                    &format!("autosnapshot: skipped, cannot lock updates: {err:#}"),
                );
                continue;
            }
        };
        let snapshot_name = suggested_name();
        match runtime.block_on(manager.create_snapshot_tagged(&snapshot_name, Some(AUTOSAVE_NOTE)))
        {
            Ok(_) => {
                if let Err(err) =
                    SnapshotStore::new(&config.snapshots_dir).prune_autosaves(name, policy.keep)
                {
                    append_event_log(
                        &paths.event_log,
                        &format!("autosnapshot: could not prune old checkpoints: {err:#}"),
                    );
                }
            }
            Err(err) => {
                append_event_log(
                    &paths.event_log,
                    &format!("autosnapshot: snapshot failed: {err:#}"),
                );
                // A stopped VMM will never recover on its own; leave instead
                // of retrying against a dead socket forever.
                if !manager.is_running() {
                    return Ok(());
                }
            }
        }
    }
}

/// Name for a fresh automatic snapshot. The timestamp also sorts correctly.
pub(crate) fn suggested_name() -> String {
    SnapshotStore::suggested_name(NAME_PREFIX)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args_from(values: &[&str]) -> Result<String> {
        parse_args(values.iter().map(std::ffi::OsString::from))
    }

    #[test]
    fn parses_the_vm_argument_and_the_legacy_instance_alias() {
        assert_eq!(args_from(&["--vm", "demo"]).unwrap(), "demo");
        assert_eq!(args_from(&["--instance", "demo"]).unwrap(), "demo");
        assert!(args_from(&[]).is_err());
        assert!(args_from(&["--vm"]).is_err());
        assert!(args_from(&["--vm", ""]).is_err());
        assert!(args_from(&["--unknown", "demo"]).is_err());
    }

    #[test]
    fn process_match_requires_the_internal_argument() {
        let exe = std::env::current_exe().unwrap();
        assert!(!process_matches(std::process::id(), &exe));
        assert!(!process_matches(4_000_000_000, &exe));
    }

    #[test]
    fn names_are_sanitized_and_prefixed() {
        let name = suggested_name();
        assert!(name.starts_with("autosave-"), "{name}");
        hegn_session::snapshot::sanitize_name(&name).unwrap();
    }

    #[test]
    fn a_vm_disables_periodic_snapshots_even_when_the_global_setting_is_on() {
        use crate::manager::test_support::{config_with_assets, manager};

        let dir = tempfile::tempdir().unwrap();
        let mut config = config_with_assets(dir.path());
        config.periodic_snapshots = true;
        let manager = manager(config, dir.path());
        let mut vm = manager.vm().clone();
        vm.periodic_snapshots = false;
        let paths = manager.paths();
        assert_eq!(spawn(manager.config(), &vm, &paths).unwrap(), 0);
        assert!(!paths.autosave_pid.exists());
    }

    #[test]
    fn a_vm_enables_periodic_snapshots_even_when_the_global_setting_is_off() {
        use crate::manager::test_support::{config_with_assets, manager};

        let dir = tempfile::tempdir().unwrap();
        let mut config = config_with_assets(dir.path());
        config.periodic_snapshots = false;
        let manager = manager(config, dir.path());
        let vm = manager.vm();
        assert!(vm.periodic_snapshots, "fixture VM wants autosave");
        let paths = manager.paths();
        paths.ensure().unwrap();

        let exe = std::env::current_exe().unwrap();
        assert!(spawn_with(&exe, vm, &paths).unwrap() > 0);
        assert!(paths.autosave_pid.exists());
    }

    #[test]
    fn interval_and_retention_come_from_the_vm_not_the_global_config() {
        use crate::manager::test_support::config_with_assets;
        use hegn_config::vm::VmStore;

        let dir = tempfile::tempdir().unwrap();
        let mut config = config_with_assets(dir.path());
        config.snapshot_interval_secs = 300;
        config.snapshot_keep = 2;

        let mut vm = VmConfig {
            name: "demo".into(),
            snapshot_interval_secs: 45,
            snapshot_keep: 7,
            ..VmConfig::default()
        };
        VmStore::new(&config).save(&vm).unwrap();

        let policy = worker_policy(&config, "demo").unwrap();
        assert!(policy.enabled);
        assert_eq!(policy.interval, Duration::from_secs(45));
        assert_eq!(policy.keep, 7);

        // A VM seeded from the globals keeps the global values.
        let seeded = VmConfig::from_config(&config, "seeded", None);
        let seeded_policy = AutosavePolicy::for_vm(&seeded);
        assert!(seeded_policy.enabled);
        assert_eq!(seeded_policy.interval, Duration::from_secs(300));
        assert_eq!(seeded_policy.keep, 2);

        vm.snapshot_interval_secs = 1;
        vm.snapshot_keep = 0;
        vm.periodic_snapshots = false;
        let clamped = AutosavePolicy::for_vm(&vm);
        assert!(!clamped.enabled);
        assert_eq!(clamped.interval, Duration::from_secs(30));
        assert_eq!(clamped.keep, 1);
    }
}
