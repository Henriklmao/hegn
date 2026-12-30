//! Detached automatic update worker.
//!
//! A running VM with automatic updates enabled gets a small
//! `hegn __updatewatch --vm <name>` process. It periodically checks for guest
//! updates through the profile bundle's control channel and, in
//! `UpdateMode::Security`, applies available security updates while the guest
//! has no SSH session and its VMM CPU stays below the idle threshold.
//!
//! The worker exits as soon as the VM is deleted, stopped, or its effective
//! policy is set to [`UpdateMode::Off`]. Every failure sets a backoff so a
//! missing helper or a broken guest can never turn into a tight retry loop.

use std::fs::OpenOptions;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use chrono::{DateTime, Utc};

use crate::registry::VmRegistry;
use hegn_agent::update::{
    CheckSource, PackageScope, UpdateCategory, UpdateEntries, UpdatePlan, UpdateState,
    is_patch_update,
};
use hegn_config::Config;
use hegn_config::updates::UpdateMode;
use hegn_config::vm::{VmConfig, VmStore};
use hegn_shared::process::executable_matches;

use super::idle::{self, CpuMeter};
use super::paths::VmPaths;
use super::process::read_pid;
use super::update::{ApplyOptions, HelperState, helper_status};
use super::util::{append_event_log, write_private};
use super::{update_lock, update_state};

/// Hidden first argument used to start the worker from [`spawn`].
pub const INTERNAL_ARG: &str = "__updatewatch";

/// How often the worker wakes up to re-read policy, probe idleness and retry.
const TICK: Duration = Duration::from_secs(15);

/// First retry delay after a failed check; doubles up to the maximum.
const FAILURE_BACKOFF_BASE: Duration = Duration::from_secs(10 * 60);
/// Upper bound for failed-check retries (30 minutes).
const FAILURE_BACKOFF_MAX: Duration = Duration::from_secs(30 * 60);
/// Delay after an automatic apply, including a rollback, before checking again.
const AUTO_APPLY_BACKOFF: Duration = Duration::from_secs(30 * 60);
/// How long the guest must stay SSH-free and below the CPU threshold.
const AUTO_IDLE_GRACE: Duration = Duration::from_secs(30);

/// Is this process the internal automatic update worker?
pub fn requested() -> bool {
    requested_in(std::env::args_os())
}

fn requested_in(args: impl Iterator<Item = std::ffi::OsString>) -> bool {
    args.into_iter()
        .nth(1)
        .is_some_and(|arg| arg == INTERNAL_ARG)
}

/// Entry point for the detached worker, called from `main`.
pub fn run_from_current_args() -> Result<()> {
    let vm = parse_args(std::env::args_os().skip(2)).context("invalid update worker arguments")?;
    let config = Config::load()?;
    run_worker(&config, &vm)
}

fn parse_args(args: impl Iterator<Item = std::ffi::OsString>) -> Result<String> {
    let mut vm = None;
    let mut args = args.peekable();
    while let Some(flag) = args.next() {
        match flag.to_str() {
            Some("--vm") => {
                vm = Some(
                    args.next()
                        .context("missing value for --vm")?
                        .into_string()
                        .map_err(|_| anyhow::anyhow!("VM name is not valid UTF-8"))?,
                );
            }
            _ => bail!("unknown update worker argument {flag:?}"),
        }
    }
    let vm = vm.context("missing --vm")?;
    if vm.is_empty() {
        bail!("VM name must not be empty");
    }
    Ok(vm)
}

/// Does `pid` still run an automatic update worker?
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
/// Returns the existing pid when a matching worker is still alive, `0` when
/// automatic updates are disabled or the VM has no cloud-init seed (and
/// therefore no helper channel), and otherwise the new pid. A stale pid file is
/// replaced. The child is left detached; a reaper thread avoids a zombie while
/// the parent (usually the TUI) is alive.
pub(crate) fn spawn(config: &Config, vm: &VmConfig, paths: &VmPaths) -> Result<u32> {
    let effective = config.updates.resolve(vm.updates.as_ref());
    if effective.mode == UpdateMode::Off || !config.cloud_init {
        return Ok(0);
    }
    let exe =
        hegn_shared::process::current_exe().context("failed to locate the hegn executable")?;
    // A rollback stops and restarts the VM from inside this worker, which
    // cleans the run directory (including the pid file) before restarting.
    // Reuse ourselves instead of spawning a duplicate worker.
    if requested() && parse_args(std::env::args_os().skip(2)).is_ok_and(|name| name == vm.name) {
        write_private(&paths.updatewatch_pid, std::process::id().to_string())
            .context("failed to record the update worker pid")?;
        return Ok(std::process::id());
    }
    spawn_with(&exe, vm, paths)
}

fn spawn_with(exe: &Path, vm: &VmConfig, paths: &VmPaths) -> Result<u32> {
    if let Some(pid) = read_pid(&paths.updatewatch_pid)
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
        .open(&paths.updatewatch_log)
        .with_context(|| format!("failed to open {}", paths.updatewatch_log.display()))?;
    let mut child = Command::new(exe)
        .arg(INTERNAL_ARG)
        .arg("--vm")
        .arg(&vm.name)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::from(stderr))
        .spawn()
        .context("failed to spawn the update worker")?;
    let pid = child.id();
    if let Err(err) = write_private(&paths.updatewatch_pid, pid.to_string()) {
        // Without the pid file the worker cannot be stopped or replaced by
        // identity, so do not leak it.
        let _ = child.kill();
        let _ = child.wait();
        return Err(err).context("failed to record the update worker pid");
    }
    reaper(child);
    Ok(pid)
}

fn reaper(mut child: Child) {
    let _ = std::thread::Builder::new()
        .name("hegn-updatewatch-reaper".into())
        .spawn(move || {
            let _ = child.wait();
        });
}

/// Is a check due relative to the last persisted check time?
fn check_due(checked_at: Option<DateTime<Utc>>, now: DateTime<Utc>, interval_hours: u32) -> bool {
    match checked_at {
        None => true,
        Some(at) => {
            let interval = chrono::Duration::hours(i64::from(interval_hours.max(1)));
            now.signed_duration_since(at) >= interval
        }
    }
}

/// Retry delay after `failures` consecutive failed checks: 10, 20, then 30 min.
fn failure_backoff(failures: u32) -> Duration {
    let factor = 1u32.checked_shl(failures.min(4)).unwrap_or(16);
    let secs = FAILURE_BACKOFF_BASE
        .as_secs()
        .saturating_mul(u64::from(factor))
        .min(FAILURE_BACKOFF_MAX.as_secs());
    Duration::from_secs(secs)
}

/// Does the check result contain an update eligible for automatic security
/// application?
fn security_auto_eligible(entries: &UpdateEntries) -> bool {
    entries.security_package_count() > 0
        || entries.harness.iter().any(|harness| {
            !harness.available.is_empty()
                && !harness.manual_only
                && !harness.major
                && is_patch_update(&harness.current, &harness.available)
        })
}

/// Is the current fingerprint blocked from automatic application?
fn auto_blocked(state: &UpdateState) -> bool {
    match state.fingerprint.as_deref() {
        None => true,
        Some(fingerprint) => state.auto_blocked_fingerprint.as_deref() == Some(fingerprint),
    }
}

/// Pure decision table for automatic security updates.
fn should_auto_apply(
    entries: &UpdateEntries,
    mode: UpdateMode,
    idle_ready: bool,
    blocked: bool,
) -> bool {
    mode == UpdateMode::Security && idle_ready && !blocked && security_auto_eligible(entries)
}

/// Selection for an unattended security apply: only categories that actually
/// carry security-relevant work, never toolchains, never major updates.
fn auto_apply_options(entries: &UpdateEntries) -> ApplyOptions {
    let mut selection = Vec::new();
    if entries.harness.iter().any(|harness| {
        !harness.available.is_empty()
            && !harness.manual_only
            && is_patch_update(&harness.current, &harness.available)
    }) {
        selection.push(UpdateCategory::Harness);
    }
    if entries.security_package_count() > 0 {
        selection.push(UpdateCategory::Packages);
    }
    ApplyOptions {
        selection,
        package_scope: PackageScope::Security,
        allow_major: false,
        dry_run: false,
    }
}

/// Is `retry_after` still in the future at `now`?
fn retry_pending(retry_after: Option<DateTime<Utc>>, now: DateTime<Utc>) -> bool {
    retry_after.is_some_and(|at| now < at)
}

/// Loop until the VM is deleted, stopped or automatic updates are disabled.
fn run_worker(config: &Config, name: &str) -> Result<()> {
    let store = VmStore::new(config);
    let registry = VmRegistry::new(config.clone());
    let mut meter = CpuMeter::new();
    let mut idle_since: Option<Instant> = None;
    let mut retry_after: Option<DateTime<Utc>> = None;
    let mut apply_retry_after: Option<DateTime<Utc>> = None;
    let mut failures: u32 = 0;
    let mut logged_missing_ip = false;
    let mut logged_probe_error = false;

    loop {
        std::thread::sleep(TICK);

        let vm = match store.load(name) {
            Ok(vm) => vm,
            // The VM was deleted while it was running.
            Err(_) => return Ok(()),
        };
        let effective = config.updates.resolve(vm.updates.as_ref());
        if effective.mode == UpdateMode::Off {
            return Ok(());
        }
        let manager = match registry.manager_by_name(name) {
            Ok(manager) => manager,
            Err(_) => return Ok(()),
        };
        if !manager.is_running() {
            return Ok(());
        }
        let paths = manager.paths();
        let mut state = match update_state::load(config, &vm) {
            Ok(state) => state,
            Err(err) => {
                append_event_log(
                    &paths.event_log,
                    &format!("update: cannot read update state: {err:#}"),
                );
                retry_after = Some(Utc::now() + failure_backoff(failures));
                failures = failures.saturating_add(1);
                idle_since = None;
                continue;
            }
        };

        let now = Utc::now();
        let due = retry_after.is_none_or(|at| now >= at)
            && check_due(state.checked_at, now, effective.check_interval_hours);
        if due {
            let helper_ready = match UpdatePlan::for_vm(config, &vm)
                .and_then(|plan| helper_status(config, &vm, plan.plan_id()))
            {
                Ok(HelperState::Ready) => true,
                Ok(HelperState::Missing) => {
                    append_event_log(
                        &paths.event_log,
                        &format!(
                            "update: check for VM '{}' deferred: helper not installed",
                            vm.name
                        ),
                    );
                    false
                }
                Ok(HelperState::Stale) => {
                    append_event_log(
                        &paths.event_log,
                        &format!(
                            "update: check for VM '{}' deferred: update helper is stale",
                            vm.name
                        ),
                    );
                    false
                }
                Err(err) => {
                    append_event_log(
                        &paths.event_log,
                        &format!(
                            "update: cannot inspect the update helper for VM '{}': {err:#}",
                            vm.name
                        ),
                    );
                    false
                }
            };
            if !helper_ready {
                retry_after = Some(now + failure_backoff(failures));
                failures = failures.saturating_add(1);
                idle_since = None;
                continue;
            }
            match manager.update_check(CheckSource::Idle) {
                Ok(outcome) => {
                    state = outcome.state;
                    if outcome.helper_ready && outcome.message.is_none() {
                        retry_after = None;
                        failures = 0;
                    } else {
                        if let Some(message) = outcome.message {
                            append_event_log(
                                &paths.event_log,
                                &format!("update: check for VM '{}' failed: {}", vm.name, message),
                            );
                        }
                        retry_after = Some(now + failure_backoff(failures));
                        failures = failures.saturating_add(1);
                        idle_since = None;
                        continue;
                    }
                }
                Err(err) => {
                    append_event_log(
                        &paths.event_log,
                        &format!("update: check for VM '{}' failed: {err:#}", vm.name),
                    );
                    retry_after = Some(now + failure_backoff(failures));
                    failures = failures.saturating_add(1);
                    idle_since = None;
                    continue;
                }
            }
        }

        if effective.mode != UpdateMode::Security
            || !security_auto_eligible(&state.entries)
            || auto_blocked(&state)
        {
            idle_since = None;
            continue;
        }
        if update_lock::in_progress(&paths) {
            idle_since = None;
            continue;
        }
        let Some(session) = manager.session() else {
            idle_since = None;
            continue;
        };
        let Some(guest_ip) = session.guest_ip else {
            if !logged_missing_ip {
                append_event_log(
                    &paths.event_log,
                    "update: the session records no guest IP; automatic security updates stay \
                     paused for this boot",
                );
                logged_missing_ip = true;
            }
            idle_since = None;
            continue;
        };
        logged_missing_ip = false;
        let ssh_active = match idle::ssh_activity(guest_ip) {
            Ok(active) => {
                logged_probe_error = false;
                active
            }
            Err(err) => {
                // A probe failure is uncertainty, and uncertainty is activity.
                if !logged_probe_error {
                    append_event_log(
                        &paths.event_log,
                        &format!(
                            "update: cannot inspect host TCP connections ({err:#}); treating the \
                             VM as active"
                        ),
                    );
                    logged_probe_error = true;
                }
                true
            }
        };
        let sample_now = Instant::now();
        let cpu = idle::sample_cpu(session.vm_pid, &mut meter, sample_now);
        let idle_ready = if ssh_active {
            idle_since = None;
            false
        } else if let Some(percent) = cpu
            && percent <= f64::from(vm.idle_cpu_percent)
        {
            let since = *idle_since.get_or_insert(sample_now);
            sample_now.saturating_duration_since(since) >= AUTO_IDLE_GRACE
        } else {
            idle_since = None;
            false
        };
        let blocked = auto_blocked(&state);
        if retry_pending(apply_retry_after, Utc::now()) {
            idle_since = None;
            continue;
        }
        if !should_auto_apply(&state.entries, effective.mode, idle_ready, blocked) {
            continue;
        }
        if update_lock::in_progress(&paths) {
            idle_since = None;
            continue;
        }

        match manager.update_apply(auto_apply_options(&state.entries)) {
            Ok(outcome) => {
                for message in &outcome.messages {
                    append_event_log(
                        &paths.event_log,
                        &format!("update: auto-apply VM '{}': {}", vm.name, message),
                    );
                }
                append_event_log(
                    &paths.event_log,
                    &format!(
                        "update: auto-apply VM '{}' finished (ok={}, rolled_back={})",
                        vm.name, outcome.ok, outcome.rolled_back
                    ),
                );
            }
            Err(err) => append_event_log(
                &paths.event_log,
                &format!("update: auto-apply VM '{}' failed: {err:#}", vm.name),
            ),
        }
        idle_since = None;
        meter = CpuMeter::new();
        retry_after = Some(Utc::now() + AUTO_APPLY_BACKOFF);
        apply_retry_after = Some(Utc::now() + AUTO_APPLY_BACKOFF);
        failures = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hegn_agent::update::{HarnessUpdate, PackageSummary};

    fn args_from(values: &[&str]) -> Result<String> {
        parse_args(values.iter().map(std::ffi::OsString::from))
    }

    #[test]
    fn requested_matches_only_the_internal_argument() {
        let args = |values: &[&str]| {
            values
                .iter()
                .map(std::ffi::OsString::from)
                .collect::<Vec<_>>()
                .into_iter()
        };
        assert!(requested_in(args(&["/usr/bin/hegn", INTERNAL_ARG])));
        assert!(!requested_in(args(&["/usr/bin/hegn", "__idlewatch"])));
        assert!(!requested_in(args(&["/usr/bin/hegn"])));
        assert!(!requested_in(args(&[INTERNAL_ARG])));
    }

    #[test]
    fn parses_the_vm_argument_and_rejects_unknown_or_missing_values() {
        assert_eq!(args_from(&["--vm", "demo"]).unwrap(), "demo");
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
    fn spawn_is_a_noop_when_updates_are_disabled() {
        use crate::manager::test_support::{config_with_assets, manager};

        let dir = tempfile::tempdir().unwrap();
        let mut config = config_with_assets(dir.path());
        config.updates.mode = UpdateMode::Off;
        let manager = manager(config, dir.path());
        let paths = manager.paths();
        assert_eq!(spawn(manager.config(), manager.vm(), &paths).unwrap(), 0);
        assert!(!paths.updatewatch_pid.exists());
    }

    #[test]
    fn spawn_is_a_noop_without_cloud_init() {
        use crate::manager::test_support::{config_with_assets, manager};

        let dir = tempfile::tempdir().unwrap();
        let mut config = config_with_assets(dir.path());
        config.cloud_init = false;
        let manager = manager(config, dir.path());
        let paths = manager.paths();
        assert_eq!(spawn(manager.config(), manager.vm(), &paths).unwrap(), 0);
        assert!(!paths.updatewatch_pid.exists());
    }

    #[test]
    fn spawn_records_a_pid_when_updates_are_enabled() {
        use crate::manager::test_support::{config_with_assets, manager};

        let dir = tempfile::tempdir().unwrap();
        let manager = manager(config_with_assets(dir.path()), dir.path());
        let paths = manager.paths();
        paths.ensure().unwrap();

        let exe = std::env::current_exe().unwrap();
        let pid = spawn_with(&exe, manager.vm(), &paths).unwrap();
        assert!(pid > 0);
        assert_eq!(read_pid(&paths.updatewatch_pid), Some(pid));
    }

    #[test]
    fn check_schedule_depends_on_the_interval() {
        let now = Utc::now();
        assert!(check_due(None, now, 24));
        assert!(check_due(Some(now - chrono::Duration::hours(24)), now, 24));
        assert!(!check_due(Some(now - chrono::Duration::hours(23)), now, 24));
    }

    #[test]
    fn failure_backoff_starts_at_ten_minutes_and_caps_at_thirty() {
        assert_eq!(failure_backoff(0), Duration::from_secs(10 * 60));
        assert_eq!(failure_backoff(1), Duration::from_secs(20 * 60));
        assert_eq!(failure_backoff(2), Duration::from_secs(30 * 60));
        assert_eq!(failure_backoff(10), Duration::from_secs(30 * 60));
    }

    #[test]
    fn security_eligibility_covers_secure_packages_and_patch_harnesses() {
        let mut entries = UpdateEntries {
            packages: PackageSummary {
                security: 1,
                ..PackageSummary::default()
            },
            ..UpdateEntries::default()
        };
        assert!(security_auto_eligible(&entries));

        entries.packages.security = 0;
        assert!(!security_auto_eligible(&entries));

        let mut harness = HarnessUpdate {
            name: "opencode".into(),
            current: "1.0.0".into(),
            available: "1.0.1".into(),
            major: false,
            manual_only: false,
        };
        entries.harness = vec![harness.clone()];
        assert!(security_auto_eligible(&entries));

        harness.manual_only = true;
        entries.harness = vec![harness.clone()];
        assert!(!security_auto_eligible(&entries));

        harness.manual_only = false;
        harness.major = true;
        entries.harness = vec![harness.clone()];
        assert!(!security_auto_eligible(&entries));

        harness.major = false;
        harness.available = "1.1.0".into();
        entries.harness = vec![harness];
        assert!(!security_auto_eligible(&entries));
    }

    #[test]
    fn auto_apply_requires_security_mode_idleness_and_an_unblocked_fingerprint() {
        let mut entries = UpdateEntries {
            packages: PackageSummary {
                security: 1,
                ..PackageSummary::default()
            },
            ..UpdateEntries::default()
        };
        assert!(!should_auto_apply(
            &entries,
            UpdateMode::Prompt,
            true,
            false
        ));
        assert!(!should_auto_apply(
            &entries,
            UpdateMode::Security,
            false,
            false
        ));
        assert!(!should_auto_apply(
            &entries,
            UpdateMode::Security,
            true,
            true
        ));
        assert!(should_auto_apply(
            &entries,
            UpdateMode::Security,
            true,
            false
        ));

        let mut state = UpdateState {
            fingerprint: Some("sha256:abc".into()),
            ..UpdateState::default()
        };
        assert!(!auto_blocked(&state));
        state.auto_blocked_fingerprint = Some("sha256:old".into());
        assert!(!auto_blocked(&state));
        state.auto_blocked_fingerprint = Some("sha256:abc".into());
        assert!(auto_blocked(&state));
        state.fingerprint = None;
        assert!(auto_blocked(&state));

        entries.packages.security = 0;
        assert!(!security_auto_eligible(&entries));
    }

    #[test]
    fn auto_apply_options_only_selects_categories_with_security_work() {
        let mut entries = UpdateEntries::default();
        let options = auto_apply_options(&entries);
        assert!(options.selection.is_empty());
        assert_eq!(options.package_scope, PackageScope::Security);
        assert!(!options.allow_major);
        assert!(!options.dry_run);

        entries.packages.security = 2;
        let options = auto_apply_options(&entries);
        assert_eq!(options.selection, vec![UpdateCategory::Packages]);

        entries.harness = vec![
            HarnessUpdate {
                name: "opencode".into(),
                current: "1.0.0".into(),
                available: "1.0.1".into(),
                major: false,
                manual_only: false,
            },
            HarnessUpdate {
                name: "claude".into(),
                current: "1.0.0".into(),
                available: "1.1.0".into(),
                major: false,
                manual_only: false,
            },
            HarnessUpdate {
                name: "prime-agent".into(),
                current: "1".into(),
                available: "installer".into(),
                major: false,
                manual_only: true,
            },
        ];
        entries.toolchains = vec![hegn_agent::update::ToolchainUpdate {
            slug: "rust".into(),
            available: true,
            current: Some("1.0.0".into()),
            latest: Some("1.0.1".into()),
        }];
        let options = auto_apply_options(&entries);
        assert_eq!(
            options.selection,
            vec![UpdateCategory::Harness, UpdateCategory::Packages]
        );
        assert!(!options.selection.contains(&UpdateCategory::Toolchains));

        entries.packages.security = 0;
        let options = auto_apply_options(&entries);
        assert_eq!(options.selection, vec![UpdateCategory::Harness]);

        entries.harness[0].available = "1.1.0".into();
        let options = auto_apply_options(&entries);
        assert!(options.selection.is_empty());
    }

    #[test]
    fn apply_retry_backoff_blocks_until_the_deadline_passes() {
        let now = Utc::now();
        assert!(!retry_pending(None, now));
        assert!(retry_pending(Some(now + chrono::Duration::seconds(1)), now));
        assert!(!retry_pending(Some(now), now));
        assert!(!retry_pending(
            Some(now - chrono::Duration::seconds(1)),
            now
        ));
        let backoff = now + chrono::Duration::from_std(AUTO_APPLY_BACKOFF).unwrap();
        assert!(retry_pending(Some(backoff), now));
        assert!(!retry_pending(Some(backoff), backoff));
    }
}
