//! Host-side orchestration of guest update checks, apply and rollback.
//!
//! Checks and applies talk to the guest helper through the profile bundle's
//! control directory. Applying holds `run/update.lock` for its full duration,
//! including any stop/restore/start rollback, so idle and autosave workers can
//! defer snapshotting while an update is active.

use std::fs::OpenOptions;
use std::io::{Read, Seek, SeekFrom};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use chrono::Utc;
use serde::{Serialize, Serializer};

use hegn_agent::profile;
use hegn_agent::update::{
    ApplyOutcome as StoredApplyOutcome, BaseImageStatus, BaseImageUpdate, CheckSource,
    HostToolUpdate, LastApply, PackageScope, UpdateCategory, UpdateEntries, UpdateOp, UpdatePlan,
    UpdateRequest, UpdateResult, UpdateState, compute_fingerprint, read_helper, read_result,
    requires_major_opt_in,
};
use hegn_config::updates::{EffectiveUpdates, UpdateMode};
use hegn_config::vm::VmConfig;
use hegn_config::{BackupMode, Config, NetworkMode};
use hegn_images::provenance::{self, BaseImageFreshness};

use super::VmManager;
use super::backup::{self, BackupInfo};
use super::stop::StopOptions;
use super::update_lock;
use super::update_state;

/// Maximum time to wait for the guest to answer a check request.
pub const CHECK_TIMEOUT: Duration = Duration::from_secs(120);
/// Maximum time to wait for the guest to finish an apply request.
pub const APPLY_TIMEOUT: Duration = Duration::from_secs(1800);
/// Maximum time to wait for a freeze/thaw operation.
pub const SYNC_TIMEOUT: Duration = Duration::from_secs(30);
/// Poll interval while waiting for a guest result or serial progress.
pub const POLL_INTERVAL: Duration = Duration::from_millis(150);
/// Prefix of guest progress lines on the serial console.
pub const SERIAL_PROGRESS_PREFIX: &str = "hegn-update:";

#[derive(Serialize)]
struct EffectiveUpdatesJson {
    mode: UpdateMode,
    check_interval_hours: u32,
    prompt_on_attach: bool,
    backup: BackupMode,
    backup_keep: u32,
    allow_major: bool,
}

fn serialize_effective<S>(
    value: &EffectiveUpdates,
    serializer: S,
) -> std::result::Result<S::Ok, S::Error>
where
    S: Serializer,
{
    EffectiveUpdatesJson {
        mode: value.mode,
        check_interval_hours: value.check_interval_hours,
        prompt_on_attach: value.prompt_on_attach,
        backup: value.backup,
        backup_keep: value.backup_keep,
        allow_major: value.allow_major,
    }
    .serialize(serializer)
}

/// Local status of one VM's updates, backups and base image freshness.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct UpdateStatus {
    pub vm: String,
    pub running: bool,
    #[serde(serialize_with = "serialize_effective")]
    pub effective: EffectiveUpdates,
    pub state: UpdateState,
    pub backups: Vec<BackupInfo>,
    pub base_image: BaseImageFreshness,
    pub base_image_note: Option<String>,
}

/// Result of an online update check.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpdateCheckOutcome {
    pub state: UpdateState,
    pub helper_ready: bool,
    pub message: Option<String>,
}

/// Options for applying updates to a running VM.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApplyOptions {
    pub selection: Vec<UpdateCategory>,
    pub package_scope: PackageScope,
    pub allow_major: bool,
    pub dry_run: bool,
}

impl Default for ApplyOptions {
    fn default() -> Self {
        Self {
            selection: UpdateCategory::ALL.to_vec(),
            package_scope: PackageScope::All,
            allow_major: false,
            dry_run: false,
        }
    }
}

/// Result of an apply, dry-run or manual rollback.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApplyOutcome {
    pub vm: String,
    pub dry_run: bool,
    pub planned: Vec<UpdateCategory>,
    pub last_apply: Option<LastApply>,
    pub backup: Option<PathBuf>,
    pub messages: Vec<String>,
    pub rolled_back: bool,
    pub ok: bool,
    pub state: UpdateState,
}

/// Readiness of the guest update helper for one plan.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HelperState {
    Missing,
    Stale,
    Ready,
}

/// Compare the guest helper metadata with the current deterministic plan id.
pub fn helper_status(config: &Config, vm: &VmConfig, plan_id: &str) -> Result<HelperState> {
    let bundle = profile::bundle_dir(config, vm)?;
    helper_status_at(&bundle, plan_id)
}

fn helper_status_at(bundle: &Path, plan_id: &str) -> Result<HelperState> {
    match read_helper(bundle)? {
        None => Ok(HelperState::Missing),
        Some(helper) if helper.plan_id == plan_id => Ok(HelperState::Ready),
        Some(_) => Ok(HelperState::Stale),
    }
}

fn base_image_note(freshness: BaseImageFreshness) -> Option<String> {
    match freshness {
        BaseImageFreshness::Unknown => {
            Some("base image provenance unknown; rebuild not suggested".into())
        }
        BaseImageFreshness::Outdated => {
            Some("base image differs from the current pin; rebuild recommended".into())
        }
        BaseImageFreshness::Current => None,
    }
}

fn base_image_update(freshness: BaseImageFreshness) -> BaseImageUpdate {
    match freshness {
        BaseImageFreshness::Unknown => BaseImageUpdate {
            status: BaseImageStatus::Unknown,
            outdated: false,
            rebuild_recommended: false,
            note: base_image_note(freshness),
        },
        BaseImageFreshness::Outdated => BaseImageUpdate {
            status: BaseImageStatus::Outdated,
            outdated: true,
            rebuild_recommended: true,
            note: base_image_note(freshness),
        },
        BaseImageFreshness::Current => BaseImageUpdate {
            status: BaseImageStatus::Current,
            outdated: false,
            rebuild_recommended: false,
            note: None,
        },
    }
}

fn current_base_image_freshness(config: &Config, vm: &VmConfig) -> Result<BaseImageFreshness> {
    let record = provenance::load(config, vm)?;
    Ok(provenance::freshness(record.as_ref(), config))
}

fn normalize_check_entries(
    entries: &mut UpdateEntries,
    base_image: BaseImageUpdate,
    host_tools: Vec<HostToolUpdate>,
) {
    entries
        .harness
        .sort_by(|left, right| left.name.cmp(&right.name));
    for harness in &mut entries.harness {
        harness.major = if harness.available.is_empty() || harness.manual_only {
            false
        } else {
            requires_major_opt_in(&harness.current, &harness.available)
        };
    }
    entries.packages.names.sort();
    entries.packages.names.dedup();
    entries
        .toolchains
        .sort_by(|left, right| left.slug.cmp(&right.slug));
    entries.base_image = base_image;
    entries.host_tools = host_tools;
}

fn normalize_selection(selection: &[UpdateCategory]) -> Vec<UpdateCategory> {
    if selection.is_empty() {
        return UpdateCategory::ALL.to_vec();
    }
    UpdateCategory::ALL
        .into_iter()
        .filter(|category| selection.contains(category))
        .collect()
}

fn effective_allow_major(options: &ApplyOptions, effective: &EffectiveUpdates) -> bool {
    options.allow_major || (effective.allow_major && options.package_scope == PackageScope::All)
}

fn planned_categories(
    entries: &UpdateEntries,
    options: &ApplyOptions,
    effective: &EffectiveUpdates,
) -> Vec<UpdateCategory> {
    let allow_major = effective_allow_major(options, effective);
    let selection = normalize_selection(&options.selection);
    let mut planned = Vec::new();
    if selection.contains(&UpdateCategory::Harness)
        && entries.harness.iter().any(|harness| {
            !harness.available.is_empty()
                && (!harness.major || allow_major)
                && (!harness.manual_only || options.package_scope != PackageScope::Security)
        })
    {
        planned.push(UpdateCategory::Harness);
    }
    if selection.contains(&UpdateCategory::Packages) {
        let packages = &entries.packages;
        let pending = match options.package_scope {
            PackageScope::Security => packages.security > 0,
            PackageScope::All => packages.security.saturating_add(packages.regular) > 0,
        };
        if pending {
            planned.push(UpdateCategory::Packages);
        }
    }
    if selection.contains(&UpdateCategory::Toolchains)
        && entries
            .toolchains
            .iter()
            .any(|toolchain| toolchain.available)
    {
        planned.push(UpdateCategory::Toolchains);
    }
    planned
}

fn plan_messages(
    entries: &UpdateEntries,
    planned: &[UpdateCategory],
    scope: PackageScope,
) -> Vec<String> {
    let mut messages = Vec::new();
    for category in planned {
        match category {
            UpdateCategory::Harness => {
                let list: Vec<String> = entries
                    .harness
                    .iter()
                    .filter(|harness| !harness.available.is_empty())
                    .map(|harness| {
                        format!(
                            "{} {} -> {}",
                            harness.name, harness.current, harness.available
                        )
                    })
                    .collect();
                messages.push(format!("would update harness: {}", list.join(", ")));
            }
            UpdateCategory::Packages => {
                let packages = &entries.packages;
                match scope {
                    PackageScope::Security => messages.push(format!(
                        "would upgrade {} security package(s)",
                        packages.security
                    )),
                    PackageScope::All => messages.push(format!(
                        "would upgrade {} package(s) ({} security, {} regular)",
                        packages.security.saturating_add(packages.regular),
                        packages.security,
                        packages.regular
                    )),
                }
            }
            UpdateCategory::Toolchains => {
                let slugs: Vec<&str> = entries
                    .toolchains
                    .iter()
                    .filter(|toolchain| toolchain.available)
                    .map(|toolchain| toolchain.slug.as_str())
                    .collect();
                messages.push(format!("would update toolchains: {}", slugs.join(", ")));
            }
        }
    }
    if messages.is_empty() {
        messages.push("no updates to apply".into());
    }
    messages
}

fn dry_run_outcome(
    vm: &str,
    state: UpdateState,
    options: &ApplyOptions,
    effective: &EffectiveUpdates,
) -> ApplyOutcome {
    let planned = planned_categories(&state.entries, options, effective);
    let messages = plan_messages(&state.entries, &planned, options.package_scope);
    ApplyOutcome {
        vm: vm.to_string(),
        dry_run: true,
        planned,
        last_apply: state.last_apply.clone(),
        backup: None,
        messages,
        rolled_back: false,
        ok: true,
        state,
    }
}

fn backup_string(backup: Option<&Path>) -> Option<String> {
    backup.map(|path| path.to_string_lossy().into_owned())
}

/// Increment and durably persist `update_epoch` before an operation that can
/// modify the rootfs or restore a backup. A crash after this point must leave a
/// new epoch behind so pre-update snapshots no longer match.
fn persist_epoch_bump(config: &Config, vm: &VmConfig, state: &mut UpdateState) -> Result<()> {
    state.update_epoch = state.update_epoch.saturating_add(1);
    update_state::save(config, vm, state)
}

fn record_apply_success(
    state: &mut UpdateState,
    request_selection: &[UpdateCategory],
    result: &UpdateResult,
    options: &ApplyOptions,
    allow_major: bool,
    backup: Option<&Path>,
) {
    let selection = if result.applied.is_empty() {
        request_selection.to_vec()
    } else {
        result.applied.clone()
    };
    state.last_apply = Some(LastApply {
        at: Utc::now(),
        selection,
        result: StoredApplyOutcome::Ok,
        backup: backup_string(backup),
    });
    if result.applied.contains(&UpdateCategory::Harness) {
        for harness in &mut state.entries.harness {
            if !harness.available.is_empty()
                && (!harness.major || allow_major)
                && (!harness.manual_only || options.package_scope == PackageScope::All)
            {
                harness.available.clear();
                harness.major = false;
            }
        }
    }
    if result.applied.contains(&UpdateCategory::Toolchains) {
        for toolchain in &mut state.entries.toolchains {
            toolchain.available = false;
        }
    }
    if result.applied.contains(&UpdateCategory::Packages) {
        match options.package_scope {
            PackageScope::Security => {
                state.entries.packages.security = 0;
            }
            PackageScope::All => {
                state.entries.packages.security = 0;
                state.entries.packages.regular = 0;
                state.entries.packages.names.clear();
            }
        }
    }
    state.fingerprint = compute_fingerprint(&state.entries);
    state.reason = None;
    state.auto_blocked_fingerprint = None;
}

fn is_disallowed_progress_char(character: char) -> bool {
    character.is_control()
        || matches!(
            character,
            '\u{2028}'
                | '\u{2029}'
                | '\u{061C}'
                | '\u{200E}'
                | '\u{200F}'
                | '\u{202A}'..='\u{202E}'
                | '\u{2066}'..='\u{2069}'
        )
}

fn parse_progress_line(line: &str) -> Option<String> {
    let line = line.trim_end_matches('\r');
    let index = line.find(SERIAL_PROGRESS_PREFIX)?;
    let cleaned: String = line[index..]
        .chars()
        .filter(|character| !is_disallowed_progress_char(*character))
        .take(400)
        .collect();
    let cleaned = cleaned.trim_end().to_string();
    cleaned
        .starts_with(SERIAL_PROGRESS_PREFIX)
        .then_some(cleaned)
}

fn verify_result_op(result: &UpdateResult, expected: UpdateOp) -> Result<()> {
    if result.op != expected {
        bail!(
            "unexpected update result op {} (expected {expected})",
            result.op
        );
    }
    Ok(())
}

fn read_new_progress(log: &Path, offset: &mut u64, progress: &mut dyn FnMut(&str)) -> Result<()> {
    let mut file = match OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(log)
    {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => {
            return Err(error)
                .with_context(|| format!("failed to open serial log {}", log.display()));
        }
    };
    let length = file
        .metadata()
        .with_context(|| format!("failed to inspect serial log {}", log.display()))?
        .len();
    if length < *offset {
        *offset = 0;
    }
    if length == *offset {
        return Ok(());
    }
    file.seek(SeekFrom::Start(*offset))
        .with_context(|| format!("failed to seek serial log {}", log.display()))?;
    let mut buffer = Vec::new();
    file.take(256 * 1024).read_to_end(&mut buffer)?;
    let Some(last_newline) = buffer.iter().rposition(|byte| *byte == b'\n') else {
        return Ok(());
    };
    let consumed = last_newline + 1;
    *offset = offset.saturating_add(consumed as u64);
    let text = String::from_utf8_lossy(&buffer[..consumed]);
    for line in text.lines() {
        if let Some(line) = parse_progress_line(line) {
            progress(&line);
        }
    }
    Ok(())
}

fn wait_for_result(
    bundle: &Path,
    request_id: &str,
    timeout: Duration,
    serial_log: Option<&Path>,
    progress: &mut dyn FnMut(&str),
) -> Result<Option<UpdateResult>> {
    let deadline = Instant::now() + timeout;
    let mut offset = serial_log
        .and_then(|path| std::fs::metadata(path).ok())
        .map(|metadata| metadata.len())
        .unwrap_or(0);
    loop {
        if let Some(log) = serial_log {
            let _ = read_new_progress(log, &mut offset, progress);
        }
        if let Some(result) = read_result(bundle, request_id)? {
            return Ok(Some(result));
        }
        let now = Instant::now();
        if now >= deadline {
            return Ok(None);
        }
        std::thread::sleep((deadline - now).min(POLL_INTERVAL));
    }
}

fn send_request(
    bundle: &Path,
    request: &UpdateRequest,
    timeout: Duration,
    serial_log: Option<&Path>,
    progress: &mut dyn FnMut(&str),
) -> Result<Option<UpdateResult>> {
    hegn_agent::update::ensure_control_dir(bundle)?;
    hegn_agent::update::write_request(bundle, request)?;
    let result = wait_for_result(bundle, &request.id, timeout, serial_log, progress)?;
    if let Some(result) = &result {
        verify_result_op(result, request.op)?;
    }
    Ok(result)
}

fn run_control_op(
    bundle: &Path,
    op: UpdateOp,
    timeout: Duration,
    serial_log: Option<&Path>,
    progress: &mut dyn FnMut(&str),
) -> Result<()> {
    let request = UpdateRequest::new(op);
    match send_request(bundle, &request, timeout, serial_log, progress) {
        Ok(Some(result)) if result.ok => Ok(()),
        Ok(Some(result)) => {
            let message = result
                .error
                .unwrap_or_else(|| format!("guest reported {op} failure"));
            bail!("{message}")
        }
        Ok(None) => {
            let _ = hegn_agent::update::clear(bundle);
            bail!("timed out waiting for {op}")
        }
        Err(error) => {
            let _ = hegn_agent::update::clear(bundle);
            Err(error)
        }
    }
}

/// Try to thaw the guest filesystem twice before giving up.
fn best_effort_thaw(
    bundle: &Path,
    serial_log: Option<&Path>,
    progress: &mut dyn FnMut(&str),
) -> Result<()> {
    let mut last_error = None;
    for _ in 0..2 {
        match run_control_op(bundle, UpdateOp::Thaw, SYNC_TIMEOUT, serial_log, progress) {
            Ok(()) => return Ok(()),
            Err(error) => last_error = Some(error),
        }
    }
    let _ = hegn_agent::update::clear(bundle);
    Err(last_error.unwrap_or_else(|| anyhow::anyhow!("thaw failed")))
        .context("failed to thaw the guest filesystem")
}

impl VmManager {
    /// Local update status for this VM. Never touches the network or boots it.
    pub fn update_status(&self) -> Result<UpdateStatus> {
        let state = update_state::load(&self.config, &self.vm)?;
        let effective = self.config.updates.resolve(self.vm.updates.as_ref());
        let running = self.is_running();
        let backups = backup::list(&self.config, &self.vm)?;
        let base_image = current_base_image_freshness(&self.config, &self.vm)?;
        let base_image_note = base_image_note(base_image);
        Ok(UpdateStatus {
            vm: self.vm.name.clone(),
            running,
            effective,
            state,
            backups,
            base_image,
            base_image_note,
        })
    }

    /// Check a running VM for available guest updates.
    pub fn update_check(&self, source: CheckSource) -> Result<UpdateCheckOutcome> {
        let mut ignore = |_: &str| {};
        self.update_check_with_progress(source, &mut ignore)
    }

    /// Check a running VM for updates and forward `hegn-update:` progress lines.
    pub fn update_check_with_progress(
        &self,
        source: CheckSource,
        progress: &mut dyn FnMut(&str),
    ) -> Result<UpdateCheckOutcome> {
        if !self.is_running() {
            bail!(
                "VM '{}' is not running; start it before checking for updates",
                self.vm.name
            );
        }
        let paths = self.paths();
        let Some(_lock) = update_lock::try_acquire(&paths)? else {
            bail!("another update operation is in progress");
        };
        let mut state = update_state::load(&self.config, &self.vm)?;
        let freshness = current_base_image_freshness(&self.config, &self.vm)?;
        let base_image = base_image_update(freshness);

        if self.config.network == NetworkMode::Off {
            let host_tools = std::mem::take(&mut state.entries.host_tools);
            let entries = UpdateEntries {
                base_image,
                host_tools,
                ..UpdateEntries::default()
            };
            state.checked_at = Some(Utc::now());
            state.source = Some(source);
            state.entries = entries;
            state.fingerprint = None;
            state.reason = Some("network is off".into());
            update_state::save(&self.config, &self.vm, &state)?;
            return Ok(UpdateCheckOutcome {
                state,
                helper_ready: false,
                message: Some("network is off".into()),
            });
        }

        let plan = UpdatePlan::for_vm(&self.config, &self.vm)?;
        let bundle = profile::bundle_dir(&self.config, &self.vm)?;
        let helper = helper_status_at(&bundle, plan.plan_id())?;
        if helper != HelperState::Ready {
            let message = match helper {
                HelperState::Missing => format!(
                    "helper not installed – restart VM / hegn vm apply {}",
                    self.vm.name
                ),
                HelperState::Stale => format!(
                    "update helper is stale – restart VM / hegn vm apply {}",
                    self.vm.name
                ),
                HelperState::Ready => unreachable!("ready helpers return early"),
            };
            state.checked_at = Some(Utc::now());
            state.source = Some(source);
            state.entries.base_image = base_image;
            state.fingerprint = compute_fingerprint(&state.entries);
            state.reason = Some(message.clone());
            update_state::save(&self.config, &self.vm, &state)?;
            return Ok(UpdateCheckOutcome {
                state,
                helper_ready: false,
                message: Some(message),
            });
        }

        let request = UpdateRequest::new(UpdateOp::Check);
        let serial_log = self.session().and_then(|session| session.serial_log);
        let result = match send_request(
            &bundle,
            &request,
            CHECK_TIMEOUT,
            serial_log.as_deref(),
            progress,
        ) {
            Ok(Some(result)) => result,
            Ok(None) => {
                let _ = hegn_agent::update::clear(&bundle);
                let message = "update check timed out".to_string();
                state.checked_at = Some(Utc::now());
                state.source = Some(source);
                state.reason = Some(message.clone());
                update_state::save(&self.config, &self.vm, &state)?;
                return Ok(UpdateCheckOutcome {
                    state,
                    helper_ready: true,
                    message: Some(message),
                });
            }
            Err(error) => {
                let _ = hegn_agent::update::clear(&bundle);
                return Err(error).context("update check failed");
            }
        };

        if !result.ok {
            let message = result
                .error
                .unwrap_or_else(|| "update check failed".to_string());
            state.checked_at = Some(Utc::now());
            state.source = Some(source);
            state.reason = Some(message.clone());
            update_state::save(&self.config, &self.vm, &state)?;
            return Ok(UpdateCheckOutcome {
                state,
                helper_ready: true,
                message: Some(message),
            });
        }

        let host_tools = std::mem::take(&mut state.entries.host_tools);
        let mut entries = result.updates;
        normalize_check_entries(&mut entries, base_image, host_tools);
        state.entries = entries;
        state.fingerprint = compute_fingerprint(&state.entries);
        state.checked_at = Some(Utc::now());
        state.source = Some(source);
        state.reason = None;
        update_state::save(&self.config, &self.vm, &state)?;
        Ok(UpdateCheckOutcome {
            state,
            helper_ready: true,
            message: None,
        })
    }

    /// Apply selected updates to a running VM (or preview them with `dry_run`).
    pub fn update_apply(&self, options: ApplyOptions) -> Result<ApplyOutcome> {
        let mut ignore = |_: &str| {};
        self.update_apply_with_progress(options, &mut ignore)
    }

    /// Apply selected updates and forward guest progress lines.
    pub fn update_apply_with_progress(
        &self,
        options: ApplyOptions,
        progress: &mut dyn FnMut(&str),
    ) -> Result<ApplyOutcome> {
        if !self.is_running() {
            bail!(
                "VM '{}' is not running; start it before applying updates",
                self.vm.name
            );
        }
        let effective = self.config.updates.resolve(self.vm.updates.as_ref());
        if options.dry_run {
            let mut state = update_state::load(&self.config, &self.vm)?;
            if state.checked_at.is_none() {
                state = self
                    .update_check_with_progress(CheckSource::Manual, progress)?
                    .state;
            }
            return Ok(dry_run_outcome(&self.vm.name, state, &options, &effective));
        }

        let paths = self.paths();
        let _lock = update_lock::acquire(&paths)?;
        let plan = UpdatePlan::for_vm(&self.config, &self.vm)?;
        let bundle = profile::bundle_dir(&self.config, &self.vm)?;
        match helper_status_at(&bundle, plan.plan_id())? {
            HelperState::Ready => {}
            HelperState::Missing => bail!(
                "update helper is not installed in VM '{}'; restart it with `hegn vm apply {}` \
                 to install the helper",
                self.vm.name,
                self.vm.name
            ),
            HelperState::Stale => bail!(
                "update helper in VM '{}' is stale; restart it with `hegn vm apply {}` to update \
                 the helper",
                self.vm.name,
                self.vm.name
            ),
        }

        let allow_major = effective_allow_major(&options, &effective);
        let selection = normalize_selection(&options.selection);
        let mut state = update_state::load(&self.config, &self.vm)?;
        let rootfs = self.vm.rootfs_path(&self.config);
        let serial_log = self.session().and_then(|session| session.serial_log);
        let mut backup_path: Option<PathBuf> = None;

        if effective.backup == BackupMode::Reflink {
            hegn_agent::update::ensure_control_dir(&bundle)?;
            if let Err(sync_error) = run_control_op(
                &bundle,
                UpdateOp::Sync,
                SYNC_TIMEOUT,
                serial_log.as_deref(),
                progress,
            ) {
                let mut ignore = |_: &str| {};
                let thaw_error =
                    best_effort_thaw(&bundle, serial_log.as_deref(), &mut ignore).err();
                let _ = hegn_agent::update::clear(&bundle);
                return Err(sync_error).with_context(|| {
                    let mut message =
                        "failed to freeze the guest filesystem before backup".to_string();
                    if let Some(error) = &thaw_error {
                        message.push_str(&format!("; best-effort thaw failed: {error:#}"));
                    }
                    message
                });
            }

            let info = match backup::create(&self.config, &self.vm, &rootfs) {
                Ok(info) => info,
                Err(error) => {
                    let mut ignore = |_: &str| {};
                    let thaw_error =
                        best_effort_thaw(&bundle, serial_log.as_deref(), &mut ignore).err();
                    let _ = hegn_agent::update::clear(&bundle);
                    return Err(error).with_context(|| {
                        let mut message = format!(
                            "pre-update backup failed for VM '{}'; set [updates] backup = \"none\" \
                             to apply without a backup",
                            self.vm.name
                        );
                        if let Some(error) = &thaw_error {
                            message.push_str(&format!(
                                "; the guest filesystem may still be frozen, thaw failed: {error:#}"
                            ));
                        }
                        message
                    });
                }
            };

            if let Err(error) = best_effort_thaw(&bundle, serial_log.as_deref(), progress) {
                let _ = hegn_agent::update::clear(&bundle);
                let message = format!(
                    "failed to thaw the guest filesystem after creating backup {}; the guest \
                     may still be frozen: {error:#}",
                    info.path.display()
                );
                state.reason = Some(message.clone());
                update_state::save(&self.config, &self.vm, &state)?;
                return Err(error).with_context(|| message);
            }
            backup_path = Some(info.path);
        }

        // Persist the new epoch before the guest can modify the rootfs. A
        // crash while apply is in flight then leaves a bumped epoch behind.
        persist_epoch_bump(&self.config, &self.vm, &mut state)?;
        let mut request = UpdateRequest::new(UpdateOp::Apply);
        request.selection = selection.clone();
        request.package_scope = options.package_scope;
        request.allow_major = allow_major;
        let waited = send_request(
            &bundle,
            &request,
            APPLY_TIMEOUT,
            serial_log.as_deref(),
            progress,
        );
        let (result, failure_reason) = match waited {
            Ok(Some(result)) => (Some(result), None),
            Ok(None) => {
                let _ = hegn_agent::update::clear(&bundle);
                let mut ignore = |_: &str| {};
                let thaw_error =
                    best_effort_thaw(&bundle, serial_log.as_deref(), &mut ignore).err();
                let mut reason = "update apply timed out".to_string();
                if let Some(error) = thaw_error {
                    reason.push_str(&format!("; best-effort thaw failed: {error:#}"));
                }
                (None, Some(reason))
            }
            Err(error) => {
                let _ = hegn_agent::update::clear(&bundle);
                (
                    None,
                    Some(format!("failed to read update result: {error:#}")),
                )
            }
        };

        if let Some(result) = &result {
            if result.ok {
                record_apply_success(
                    &mut state,
                    &selection,
                    result,
                    &options,
                    allow_major,
                    backup_path.as_deref(),
                );
                update_state::save(&self.config, &self.vm, &state)?;
                let mut messages = result.messages.clone();
                if let Err(error) = backup::prune(&self.config, &self.vm, effective.backup_keep) {
                    messages.push(format!("failed to prune old backups: {error:#}"));
                }
                return Ok(ApplyOutcome {
                    vm: self.vm.name.clone(),
                    dry_run: false,
                    planned: selection,
                    last_apply: state.last_apply.clone(),
                    backup: backup_path,
                    messages,
                    rolled_back: false,
                    ok: true,
                    state,
                });
            }
            if result.rolled_back {
                persist_epoch_bump(&self.config, &self.vm, &mut state)?;
                let applied_selection = if result.applied.is_empty() {
                    selection.clone()
                } else {
                    result.applied.clone()
                };
                state.last_apply = Some(LastApply {
                    at: Utc::now(),
                    selection: applied_selection,
                    result: StoredApplyOutcome::RolledBack,
                    backup: backup_string(backup_path.as_deref()),
                });
                state.auto_blocked_fingerprint = state.fingerprint.clone();
                let error_text = result
                    .error
                    .clone()
                    .unwrap_or_else(|| "update failed and was rolled back by the guest".into());
                state.reason = Some(error_text.clone());
                update_state::save(&self.config, &self.vm, &state)?;
                let mut messages = result.messages.clone();
                messages.push(format!("update failed: {error_text}"));
                return Ok(ApplyOutcome {
                    vm: self.vm.name.clone(),
                    dry_run: false,
                    planned: selection,
                    last_apply: state.last_apply.clone(),
                    backup: backup_path,
                    messages,
                    rolled_back: true,
                    ok: false,
                    state,
                });
            }
        }

        let error_text = failure_reason
            .or_else(|| result.as_ref().and_then(|result| result.error.clone()))
            .unwrap_or_else(|| "update failed".to_string());
        let applied_selection = result
            .as_ref()
            .map(|result| {
                if result.applied.is_empty() {
                    selection.clone()
                } else {
                    result.applied.clone()
                }
            })
            .unwrap_or_else(|| selection.clone());
        let mut messages = result
            .as_ref()
            .map(|result| result.messages.clone())
            .unwrap_or_default();
        messages.push(format!("update failed: {error_text}"));

        if let Some(backup) = backup_path.clone() {
            self.stop_with_options(StopOptions { snapshot: false })
                .with_context(|| {
                    format!(
                        "failed to stop VM '{}' before restoring the update backup",
                        self.vm.name
                    )
                })?;
            persist_epoch_bump(&self.config, &self.vm, &mut state)?;
            let restore = backup::restore(&self.config, &self.vm, &backup, &rootfs);
            let rolled_back = restore.is_ok();
            let result_state = if rolled_back {
                StoredApplyOutcome::RolledBack
            } else {
                StoredApplyOutcome::Failed
            };
            state.last_apply = Some(LastApply {
                at: Utc::now(),
                selection: applied_selection,
                result: result_state,
                backup: backup_string(Some(&backup)),
            });
            state.auto_blocked_fingerprint = state.fingerprint.clone();
            let mut final_reason = error_text;
            match restore {
                Ok(()) => {
                    messages.push(format!("restored backup {}", backup.display()));
                }
                Err(error) => {
                    let restore_failure =
                        format!("failed to restore backup {}: {error:#}", backup.display());
                    messages.push(restore_failure.clone());
                    final_reason = format!("{final_reason}; {restore_failure}");
                }
            }
            state.reason = Some(final_reason);
            update_state::save(&self.config, &self.vm, &state)?;
            match self.start() {
                Ok(_) => {
                    messages.push(format!("restarted VM '{}' after rollback", self.vm.name));
                }
                Err(error) => {
                    let restart_failure = format!(
                        "VM '{}' did not restart after rollback: {error:#}",
                        self.vm.name
                    );
                    messages.push(restart_failure.clone());
                    let reason = state.reason.clone().unwrap_or_default();
                    state.reason = Some(format!("{reason}; {restart_failure}"));
                    update_state::save(&self.config, &self.vm, &state)?;
                }
            }
            return Ok(ApplyOutcome {
                vm: self.vm.name.clone(),
                dry_run: false,
                planned: selection,
                last_apply: state.last_apply.clone(),
                backup: backup_path,
                messages,
                rolled_back,
                ok: false,
                state,
            });
        }

        state.last_apply = Some(LastApply {
            at: Utc::now(),
            selection: applied_selection,
            result: StoredApplyOutcome::Failed,
            backup: None,
        });
        state.auto_blocked_fingerprint = state.fingerprint.clone();
        state.reason = Some(error_text);
        update_state::save(&self.config, &self.vm, &state)?;
        Ok(ApplyOutcome {
            vm: self.vm.name.clone(),
            dry_run: false,
            planned: selection,
            last_apply: state.last_apply.clone(),
            backup: None,
            messages,
            rolled_back: false,
            ok: false,
            state,
        })
    }

    /// Restore the newest pre-update backup, stopping a running VM first.
    pub fn update_rollback(&self) -> Result<ApplyOutcome> {
        let mut ignore = |_: &str| {};
        self.update_rollback_with_progress(&mut ignore)
    }

    /// Restore the newest pre-update backup (progress is currently unused).
    pub fn update_rollback_with_progress(
        &self,
        _progress: &mut dyn FnMut(&str),
    ) -> Result<ApplyOutcome> {
        let paths = self.paths();
        let _lock = update_lock::acquire(&paths)?;
        let backups = backup::list(&self.config, &self.vm)?;
        let Some(latest) = backups.into_iter().next() else {
            bail!("no update backup available for VM '{}'", self.vm.name);
        };
        let backup_path = latest.path;
        let was_running = self.is_running();
        let rootfs = self.vm.rootfs_path(&self.config);
        let mut messages = vec![format!(
            "restoring backup {} from {}",
            backup_path.display(),
            latest.created_at.to_rfc3339()
        )];

        if was_running {
            self.stop_with_options(StopOptions { snapshot: false })
                .with_context(|| {
                    format!(
                        "failed to stop VM '{}' before restoring the update backup",
                        self.vm.name
                    )
                })?;
            messages.push(format!(
                "stopped VM '{}' before restoring the backup",
                self.vm.name
            ));
        } else {
            messages.push(format!(
                "VM '{}' is stopped; the restored rootfs applies on the next start",
                self.vm.name
            ));
        }

        let mut state = update_state::load(&self.config, &self.vm)?;
        persist_epoch_bump(&self.config, &self.vm, &mut state)?;
        let restore = backup::restore(&self.config, &self.vm, &backup_path, &rootfs);
        let rolled_back = restore.is_ok();
        match &restore {
            Ok(()) => messages.push(format!("restored backup {}", backup_path.display())),
            Err(error) => messages.push(format!(
                "failed to restore backup {}: {error:#}",
                backup_path.display()
            )),
        }

        state.last_apply = Some(LastApply {
            at: Utc::now(),
            selection: Vec::new(),
            result: if rolled_back {
                StoredApplyOutcome::RolledBack
            } else {
                StoredApplyOutcome::Failed
            },
            backup: backup_string(Some(&backup_path)),
        });
        state.auto_blocked_fingerprint = state.fingerprint.clone();
        state.reason = match &restore {
            Ok(()) => None,
            Err(error) => Some(format!("rollback restore failed: {error:#}")),
        };
        update_state::save(&self.config, &self.vm, &state)?;

        let mut ok = rolled_back;
        if was_running {
            match self.start() {
                Ok(_) => messages.push(format!(
                    "restarted VM '{}' after restoring the backup",
                    self.vm.name
                )),
                Err(error) => {
                    messages.push(format!(
                        "VM '{}' did not restart after restore: {error:#}",
                        self.vm.name
                    ));
                    ok = false;
                }
            }
        }
        Ok(ApplyOutcome {
            vm: self.vm.name.clone(),
            dry_run: false,
            planned: Vec::new(),
            last_apply: state.last_apply.clone(),
            backup: Some(backup_path),
            messages,
            rolled_back,
            ok,
            state,
        })
    }
}

#[cfg(test)]
#[allow(clippy::field_reassign_with_default)]
mod tests {
    use super::*;
    use crate::manager::SessionRecord;
    use crate::manager::test_support::{config_with_assets, manager};
    use crate::manager::update_lock::test_support::{
        retry_update_lock_contention, wait_until_not_in_progress,
    };
    use chrono::Utc;
    use hegn_agent::update::{
        ApplyOutcome as StoredApplyOutcome, HarnessUpdate, HelperReady, PackageSummary,
        ToolchainUpdate, UPDATE_HELPER_VERSION, UpdateState,
    };
    use std::fs;
    use std::io::Write as _;

    fn running_manager(config: Config, dir: &Path) -> VmManager {
        let mut config = config;
        config.cloud_hypervisor_bin = std::env::current_exe().unwrap();
        let manager = manager(config, dir);
        let paths = manager.paths();
        paths.ensure().unwrap();
        let record = SessionRecord {
            project: dir.join("project"),
            workspace: dir.join("project"),
            vm: "demo".into(),
            harness: None,
            started_at: Utc::now(),
            vm_pid: std::process::id(),
            vm_binary: Some(PathBuf::from("/definitely/missing/cloud-hypervisor")),
            relay_pid: 0,
            virtiofs_pids: Vec::new(),
            profile_virtiofs_pid: 0,
            boot_args: String::new(),
            serial_log: None,
            resumed: false,
            membership: Vec::new(),
            guest_ip: None,
            ssh_user: None,
        };
        fs::write(&paths.session, serde_json::to_string(&record).unwrap()).unwrap();
        assert!(manager.is_running());
        manager
    }

    fn sample_entries() -> UpdateEntries {
        UpdateEntries {
            harness: vec![
                HarnessUpdate {
                    name: "opencode".into(),
                    current: "1.0.0".into(),
                    available: "1.0.1".into(),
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
            ],
            packages: PackageSummary {
                security: 1,
                regular: 2,
                names: vec!["curl".into(), "bash".into(), "curl".into()],
            },
            toolchains: vec![ToolchainUpdate {
                slug: "rust".into(),
                available: true,
                current: Some("1.80.0".into()),
                latest: Some("1.81.0".into()),
            }],
            ..UpdateEntries::default()
        }
    }

    #[test]
    fn status_is_local_and_reports_base_image_freshness() {
        let dir = tempfile::tempdir().unwrap();
        let config = config_with_assets(dir.path());
        let manager = manager(config, dir.path());

        let status = manager.update_status().unwrap();
        assert_eq!(status.vm, "demo");
        assert!(!status.running);
        assert_eq!(status.base_image, BaseImageFreshness::Unknown);
        assert_eq!(
            status.base_image_note.as_deref(),
            Some("base image provenance unknown; rebuild not suggested")
        );
        assert!(status.backups.is_empty());
        assert_eq!(status.effective, manager.config().updates.resolve(None));

        provenance::write(manager.config(), manager.vm()).unwrap();
        let status = manager.update_status().unwrap();
        assert_eq!(status.base_image, BaseImageFreshness::Current);
        assert_eq!(status.base_image_note, None);

        let mut changed = manager.config().clone();
        changed.rootfs_sha256 = "c".repeat(64);
        let changed_manager = VmManager::new(changed, manager.vm().clone()).unwrap();
        let status = changed_manager.update_status().unwrap();
        assert_eq!(status.base_image, BaseImageFreshness::Outdated);
        assert_eq!(
            status.base_image_note.as_deref(),
            Some("base image differs from the current pin; rebuild recommended")
        );
    }

    #[test]
    fn status_serializes_effective_policy() {
        let dir = tempfile::tempdir().unwrap();
        let manager = manager(config_with_assets(dir.path()), dir.path());
        let status = manager.update_status().unwrap();
        let value = serde_json::to_value(&status).unwrap();
        assert_eq!(value["effective"]["mode"], "prompt");
        assert_eq!(value["effective"]["backup"], "reflink");
        assert_eq!(value["effective"]["backup_keep"], 1);
        assert_eq!(value["effective"]["allow_major"], false);
    }

    #[test]
    fn helper_status_distinguishes_missing_stale_and_ready() {
        let dir = tempfile::tempdir().unwrap();
        let config = config_with_assets(dir.path());
        let vm = VmConfig {
            name: "demo".into(),
            ..VmConfig::default()
        };
        assert_eq!(
            helper_status(
                &config,
                &vm,
                "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
            )
            .unwrap(),
            HelperState::Missing
        );

        let bundle = profile::bundle_dir(&config, &vm).unwrap();
        hegn_agent::update::ensure_control_dir(&bundle).unwrap();
        let helper = HelperReady {
            version: UPDATE_HELPER_VERSION,
            plan_id: "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".into(),
        };
        fs::write(
            bundle.join("control/helper.json"),
            serde_json::to_vec(&helper).unwrap(),
        )
        .unwrap();
        assert_eq!(
            helper_status(
                &config,
                &vm,
                "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
            )
            .unwrap(),
            HelperState::Ready
        );
        assert_eq!(
            helper_status(
                &config,
                &vm,
                "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"
            )
            .unwrap(),
            HelperState::Stale
        );
    }

    #[test]
    fn check_and_apply_require_a_running_vm() {
        let dir = tempfile::tempdir().unwrap();
        let manager = manager(config_with_assets(dir.path()), dir.path());
        let err = manager
            .update_check(CheckSource::Manual)
            .unwrap_err()
            .to_string();
        assert!(err.contains("not running"), "{err}");
        let err = manager
            .update_apply(ApplyOptions::default())
            .unwrap_err()
            .to_string();
        assert!(err.contains("not running"), "{err}");
        let err = manager
            .update_apply(ApplyOptions {
                dry_run: true,
                ..ApplyOptions::default()
            })
            .unwrap_err()
            .to_string();
        assert!(err.contains("not running"), "{err}");
    }

    #[test]
    fn rollback_without_backup_fails_clearly() {
        let dir = tempfile::tempdir().unwrap();
        let manager = manager(config_with_assets(dir.path()), dir.path());
        let err = manager.update_rollback().unwrap_err().to_string();
        assert!(err.contains("no update backup available"), "{err}");
        wait_until_not_in_progress(&manager.paths());
    }

    #[test]
    fn check_offline_network_saves_reason_without_helper() {
        let dir = tempfile::tempdir().unwrap();
        let mut config = config_with_assets(dir.path());
        config.network = NetworkMode::Off;
        let manager = running_manager(config, dir.path());
        let outcome = manager.update_check(CheckSource::Manual).unwrap();
        assert!(!outcome.helper_ready);
        assert_eq!(outcome.message.as_deref(), Some("network is off"));
        assert_eq!(outcome.state.reason.as_deref(), Some("network is off"));
        assert_eq!(outcome.state.source, Some(CheckSource::Manual));
        assert!(outcome.state.checked_at.is_some());
        assert_eq!(outcome.state.fingerprint, None);
        assert_eq!(
            outcome.state.entries.base_image.status,
            BaseImageStatus::Unknown
        );
        assert_eq!(
            update_state::load(manager.config(), manager.vm()).unwrap(),
            outcome.state
        );
        wait_until_not_in_progress(&manager.paths());
    }

    #[test]
    fn check_reports_missing_and_stale_helpers_without_waiting() {
        let dir = tempfile::tempdir().unwrap();
        let config = config_with_assets(dir.path());
        let manager = running_manager(config.clone(), dir.path());

        let outcome =
            retry_update_lock_contention(|| manager.update_check(CheckSource::Start)).unwrap();
        assert!(!outcome.helper_ready);
        assert!(
            outcome
                .message
                .as_deref()
                .is_some_and(|message| message.contains("helper not installed")),
            "{:?}",
            outcome.message
        );
        assert_eq!(outcome.state.source, Some(CheckSource::Start));

        let bundle = profile::bundle_dir(&config, manager.vm()).unwrap();
        hegn_agent::update::ensure_control_dir(&bundle).unwrap();
        let helper = HelperReady {
            version: UPDATE_HELPER_VERSION,
            plan_id: "cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc".into(),
        };
        fs::write(
            bundle.join("control/helper.json"),
            serde_json::to_vec(&helper).unwrap(),
        )
        .unwrap();

        let outcome =
            retry_update_lock_contention(|| manager.update_check(CheckSource::Idle)).unwrap();
        assert!(!outcome.helper_ready);
        assert!(
            outcome
                .message
                .as_deref()
                .is_some_and(|message| message.contains("stale")),
            "{:?}",
            outcome.message
        );
        assert_eq!(outcome.state.source, Some(CheckSource::Idle));
    }

    #[test]
    fn apply_requires_a_ready_helper_and_releases_the_lock() {
        let dir = tempfile::tempdir().unwrap();
        let config = config_with_assets(dir.path());
        let manager = running_manager(config, dir.path());
        let err = manager
            .update_apply(ApplyOptions::default())
            .unwrap_err()
            .to_string();
        assert!(err.contains("helper"), "{err}");
        assert!(err.contains("not installed"), "{err}");
        wait_until_not_in_progress(&manager.paths());
    }

    #[test]
    fn dry_run_planning_honours_selection_scope_and_major_gate() {
        let config = Config::default();
        let effective = config.updates.resolve(None);
        let mut entries = sample_entries();
        entries.harness.push(HarnessUpdate {
            name: "claude".into(),
            current: "1.0.0".into(),
            available: "2.0.0".into(),
            major: true,
            manual_only: false,
        });

        let options = ApplyOptions::default();
        assert_eq!(
            planned_categories(&entries, &options, &effective),
            vec![
                UpdateCategory::Harness,
                UpdateCategory::Packages,
                UpdateCategory::Toolchains
            ]
        );

        let selected = ApplyOptions {
            selection: vec![UpdateCategory::Packages],
            ..ApplyOptions::default()
        };
        assert_eq!(
            planned_categories(&entries, &selected, &effective),
            vec![UpdateCategory::Packages]
        );

        let security = ApplyOptions {
            package_scope: PackageScope::Security,
            ..ApplyOptions::default()
        };
        let planned = planned_categories(&entries, &security, &effective);
        assert!(planned.contains(&UpdateCategory::Packages));
        assert!(
            planned.contains(&UpdateCategory::Harness),
            "the non-manual patch harness remains eligible"
        );

        entries
            .harness
            .retain(|harness| harness.manual_only || harness.major);
        assert!(
            !planned_categories(&entries, &security, &effective).contains(&UpdateCategory::Harness)
        );

        let allow_major = ApplyOptions {
            allow_major: true,
            ..ApplyOptions::default()
        };
        assert!(
            planned_categories(&entries, &allow_major, &effective)
                .contains(&UpdateCategory::Harness)
        );

        entries.packages.security = 0;
        entries.packages.regular = 2;
        let security = ApplyOptions {
            package_scope: PackageScope::Security,
            ..ApplyOptions::default()
        };
        assert!(
            !planned_categories(&entries, &security, &effective)
                .contains(&UpdateCategory::Packages)
        );
        assert!(
            planned_categories(&entries, &ApplyOptions::default(), &effective)
                .contains(&UpdateCategory::Packages)
        );
    }

    #[test]
    fn security_scope_never_inherits_the_global_allow_major_policy() {
        let mut config = Config::default();
        config.updates.allow_major = true;
        let effective = config.updates.resolve(None);
        let mut entries = sample_entries();
        entries.harness = vec![HarnessUpdate {
            name: "claude".into(),
            current: "1.0.0".into(),
            available: "2.0.0".into(),
            major: true,
            manual_only: false,
        }];

        let security = ApplyOptions {
            package_scope: PackageScope::Security,
            ..ApplyOptions::default()
        };
        assert!(!effective_allow_major(&security, &effective));
        let planned = planned_categories(&entries, &security, &effective);
        assert!(!planned.contains(&UpdateCategory::Harness));

        let explicit_major = ApplyOptions {
            package_scope: PackageScope::Security,
            allow_major: true,
            ..ApplyOptions::default()
        };
        assert!(effective_allow_major(&explicit_major, &effective));
        assert!(
            planned_categories(&entries, &explicit_major, &effective)
                .contains(&UpdateCategory::Harness)
        );

        let all = ApplyOptions {
            package_scope: PackageScope::All,
            ..ApplyOptions::default()
        };
        assert!(effective_allow_major(&all, &effective));
        assert!(planned_categories(&entries, &all, &effective).contains(&UpdateCategory::Harness));
    }

    #[test]
    fn dry_run_outcome_describes_planned_categories_without_mutating_state() {
        let config = Config::default();
        let effective = config.updates.resolve(None);
        let state = UpdateState {
            checked_at: Some(Utc::now()),
            entries: sample_entries(),
            ..UpdateState::default()
        };
        let outcome = dry_run_outcome("demo", state.clone(), &ApplyOptions::default(), &effective);
        assert!(outcome.ok);
        assert!(outcome.dry_run);
        assert!(!outcome.rolled_back);
        assert_eq!(outcome.state, state);
        assert_eq!(
            outcome.planned,
            vec![
                UpdateCategory::Harness,
                UpdateCategory::Packages,
                UpdateCategory::Toolchains
            ]
        );
        assert!(
            outcome
                .messages
                .iter()
                .any(|message| message.contains("harness"))
        );
        assert!(
            outcome
                .messages
                .iter()
                .any(|message| message.contains("package"))
        );
        assert!(
            outcome
                .messages
                .iter()
                .any(|message| message.contains("toolchain"))
        );
    }

    #[test]
    fn check_postprocessing_sorts_dedups_and_classifies_major_updates() {
        let mut entries = UpdateEntries {
            harness: vec![
                HarnessUpdate {
                    name: "zeta".into(),
                    current: "1.0.0".into(),
                    available: "2.0.0".into(),
                    major: false,
                    manual_only: false,
                },
                HarnessUpdate {
                    name: "alpha".into(),
                    current: "1.0.0".into(),
                    available: "1.0.1".into(),
                    major: true,
                    manual_only: false,
                },
                HarnessUpdate {
                    name: "prime".into(),
                    current: "1.0.0".into(),
                    available: "2.0.0".into(),
                    major: true,
                    manual_only: true,
                },
                HarnessUpdate {
                    name: "empty".into(),
                    current: "1.0.0".into(),
                    available: String::new(),
                    major: true,
                    manual_only: false,
                },
            ],
            packages: PackageSummary {
                security: 1,
                regular: 2,
                names: vec!["curl".into(), "bash".into(), "curl".into()],
            },
            toolchains: vec![
                ToolchainUpdate {
                    slug: "rust".into(),
                    available: true,
                    ..ToolchainUpdate::default()
                },
                ToolchainUpdate {
                    slug: "python".into(),
                    available: false,
                    ..ToolchainUpdate::default()
                },
            ],
            ..UpdateEntries::default()
        };
        let host_tools = vec![HostToolUpdate {
            name: "cloud-hypervisor".into(),
            ..HostToolUpdate::default()
        }];
        let base_image = base_image_update(BaseImageFreshness::Outdated);

        normalize_check_entries(&mut entries, base_image.clone(), host_tools.clone());

        let names: Vec<&str> = entries
            .harness
            .iter()
            .map(|harness| harness.name.as_str())
            .collect();
        assert_eq!(names, vec!["alpha", "empty", "prime", "zeta"]);
        assert!(!entries.harness[0].major && !entries.harness[0].manual_only);
        assert!(!entries.harness[1].major);
        assert!(!entries.harness[2].major, "manual-only never auto-major");
        assert!(entries.harness[3].major);
        assert_eq!(entries.packages.names, vec!["bash", "curl"]);
        let slugs: Vec<&str> = entries
            .toolchains
            .iter()
            .map(|toolchain| toolchain.slug.as_str())
            .collect();
        assert_eq!(slugs, vec!["python", "rust"]);
        assert_eq!(entries.base_image, base_image);
        assert_eq!(entries.base_image.status, BaseImageStatus::Outdated);
        assert!(entries.base_image.outdated && entries.base_image.rebuild_recommended);
        assert_eq!(entries.host_tools, host_tools);
    }

    #[test]
    fn apply_success_updates_state_and_fingerprint() {
        let mut state = UpdateState {
            entries: sample_entries(),
            fingerprint: Some("sha256:old".into()),
            auto_blocked_fingerprint: Some("sha256:old".into()),
            reason: Some("previous".into()),
            update_epoch: 4,
            ..UpdateState::default()
        };
        state.entries.harness.push(HarnessUpdate {
            name: "claude".into(),
            current: "1.0.0".into(),
            available: "2.0.0".into(),
            major: true,
            manual_only: false,
        });
        let request_selection = UpdateCategory::ALL.to_vec();
        let options = ApplyOptions::default();
        let result = UpdateResult {
            id: "0123456789abcdef0123456789abcdef".into(),
            op: UpdateOp::Apply,
            ok: true,
            applied: vec![
                UpdateCategory::Harness,
                UpdateCategory::Packages,
                UpdateCategory::Toolchains,
            ],
            ..UpdateResult::default()
        };
        let backup = PathBuf::from("/vms/demo/backups/rootfs-test.qcow2");

        record_apply_success(
            &mut state,
            &request_selection,
            &result,
            &options,
            false,
            Some(&backup),
        );
        assert_eq!(
            state.update_epoch, 4,
            "the epoch is bumped before apply is sent, not again in record_apply_success"
        );
        let last = state.last_apply.as_ref().unwrap();
        assert_eq!(last.result, StoredApplyOutcome::Ok);
        assert_eq!(last.selection, result.applied);
        assert_eq!(
            last.backup.as_deref(),
            Some(backup.to_string_lossy().as_ref())
        );
        assert!(
            state
                .entries
                .harness
                .iter()
                .find(|harness| harness.name == "opencode")
                .is_some_and(|harness| harness.available.is_empty() && !harness.major)
        );
        assert!(
            state
                .entries
                .harness
                .iter()
                .find(|harness| harness.name == "prime-agent")
                .is_some_and(|harness| harness.available.is_empty()),
            "the all-packages scope clears the manual-only harness too"
        );
        assert!(
            state
                .entries
                .harness
                .iter()
                .find(|harness| harness.name == "claude")
                .is_some_and(|harness| !harness.available.is_empty()),
            "major updates require opt-in"
        );
        assert!(
            !state
                .entries
                .toolchains
                .iter()
                .any(|toolchain| toolchain.available)
        );
        assert_eq!(state.entries.packages.security, 0);
        assert_eq!(state.entries.packages.regular, 0);
        assert!(state.entries.packages.names.is_empty());
        assert_eq!(state.reason, None);
        assert_eq!(state.auto_blocked_fingerprint, None);
        assert_eq!(state.fingerprint, compute_fingerprint(&state.entries));
    }

    #[test]
    fn security_scope_keeps_regular_packages_and_manual_harnesses() {
        let mut state = UpdateState {
            entries: sample_entries(),
            ..UpdateState::default()
        };
        let options = ApplyOptions {
            package_scope: PackageScope::Security,
            ..ApplyOptions::default()
        };
        let result = UpdateResult {
            id: "0123456789abcdef0123456789abcdef".into(),
            op: UpdateOp::Apply,
            ok: true,
            applied: vec![UpdateCategory::Packages],
            ..UpdateResult::default()
        };
        record_apply_success(
            &mut state,
            &options.selection,
            &result,
            &options,
            false,
            None,
        );
        assert_eq!(state.entries.packages.security, 0);
        assert_eq!(state.entries.packages.regular, 2);
        assert_eq!(state.entries.packages.names, vec!["curl", "bash", "curl"]);
        assert!(
            state
                .entries
                .harness
                .iter()
                .any(|harness| harness.manual_only && !harness.available.is_empty())
        );
        assert!(
            state
                .entries
                .harness
                .iter()
                .any(|harness| !harness.manual_only && !harness.available.is_empty()),
            "an unselected harness category must not be cleared"
        );
    }

    #[test]
    fn progress_parser_filters_and_sanitizes_serial_lines() {
        assert_eq!(parse_progress_line("booting kernel"), None);
        assert_eq!(
            parse_progress_line("hegn-update: {\"stage\":\"apply\"}\r"),
            Some("hegn-update: {\"stage\":\"apply\"}".to_string())
        );
        let line = "\x1b[31mhegn-update: {\"stage\":\"check\"}\x07";
        let parsed = parse_progress_line(line).unwrap();
        assert_eq!(parsed, "hegn-update: {\"stage\":\"check\"}");
        assert!(!parsed.chars().any(char::is_control));

        let hostile = "hegn-update: a\u{202e}b\u{2028}c\u{2029}d\u{009b}e\u{2066}f\u{2069}g";
        assert_eq!(
            parse_progress_line(hostile),
            Some("hegn-update: abcdefg".to_string())
        );
        let long = format!("hegn-update: {}", "x".repeat(1000));
        let parsed = parse_progress_line(&long).unwrap();
        assert_eq!(parsed.chars().count(), 400);
    }

    #[test]
    fn result_op_must_match_the_requested_operation() {
        let result = UpdateResult {
            id: "0123456789abcdef0123456789abcdef".into(),
            op: UpdateOp::Apply,
            ok: true,
            ..UpdateResult::default()
        };
        assert!(verify_result_op(&result, UpdateOp::Apply).is_ok());
        let err = verify_result_op(&result, UpdateOp::Check)
            .unwrap_err()
            .to_string();
        assert!(err.contains("unexpected update result op"), "{err}");
        assert!(err.contains("apply"), "{err}");
    }

    #[test]
    fn read_new_progress_advances_offset_and_waits_for_complete_lines() {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("serial.log");
        fs::write(
            &log,
            "boot\nhegn-update: {\"stage\":\"check\"}\nhegn-update: {\"stage\":\"ap",
        )
        .unwrap();
        let mut offset = 0;
        let mut seen = Vec::new();
        read_new_progress(&log, &mut offset, &mut |line| seen.push(line.to_string())).unwrap();
        assert_eq!(seen, vec!["hegn-update: {\"stage\":\"check\"}"]);
        assert_eq!(
            offset,
            "boot\nhegn-update: {\"stage\":\"check\"}\n".len() as u64
        );

        let mut file = OpenOptions::new().append(true).open(&log).unwrap();
        file.write_all(b"ply\"}\n").unwrap();
        drop(file);
        read_new_progress(&log, &mut offset, &mut |line| seen.push(line.to_string())).unwrap();
        assert_eq!(
            seen,
            vec![
                "hegn-update: {\"stage\":\"check\"}",
                "hegn-update: {\"stage\":\"apply\"}"
            ]
        );
    }

    #[test]
    fn wait_for_result_returns_immediately_for_matching_result() {
        let dir = tempfile::tempdir().unwrap();
        let bundle = dir.path().join("bundle");
        fs::create_dir_all(&bundle).unwrap();
        hegn_agent::update::ensure_control_dir(&bundle).unwrap();
        let id = "0123456789abcdef0123456789abcdef";
        let result = UpdateResult {
            id: id.into(),
            op: UpdateOp::Check,
            ok: true,
            ..UpdateResult::default()
        };
        fs::write(
            bundle.join("control/result.json"),
            serde_json::to_vec(&result).unwrap(),
        )
        .unwrap();
        let got = wait_for_result(&bundle, id, Duration::from_secs(1), None, &mut |_| {}).unwrap();
        assert_eq!(got, Some(result));
    }

    #[test]
    fn wait_for_result_ignores_stale_ids_and_times_out() {
        let dir = tempfile::tempdir().unwrap();
        let bundle = dir.path().join("bundle");
        fs::create_dir_all(&bundle).unwrap();
        hegn_agent::update::ensure_control_dir(&bundle).unwrap();
        let stale = UpdateResult {
            id: "ffffffffffffffffffffffffffffffff".into(),
            op: UpdateOp::Check,
            ok: true,
            ..UpdateResult::default()
        };
        fs::write(
            bundle.join("control/result.json"),
            serde_json::to_vec(&stale).unwrap(),
        )
        .unwrap();
        let started = Instant::now();
        let got = wait_for_result(
            &bundle,
            "0123456789abcdef0123456789abcdef",
            Duration::from_millis(10),
            None,
            &mut |_| {},
        )
        .unwrap();
        assert_eq!(got, None);
        assert!(started.elapsed() < Duration::from_secs(1));
        assert!(bundle.join("control/result.json").exists());
    }

    #[test]
    fn wait_for_result_forwards_serial_progress_lines() {
        let dir = tempfile::tempdir().unwrap();
        let bundle = dir.path().join("bundle");
        fs::create_dir_all(&bundle).unwrap();
        let log = dir.path().join("serial.log");
        fs::write(&log, "boot\n").unwrap();

        let id = "0123456789abcdef0123456789abcdef";
        let bundle_clone = bundle.clone();
        let writer = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(20));
            let mut file = OpenOptions::new().append(true).open(&log).unwrap();
            file.write_all(b"hegn-update: {\"stage\":\"apply\"}\n")
                .unwrap();
            hegn_agent::update::ensure_control_dir(&bundle_clone).unwrap();
            let result = UpdateResult {
                id: id.into(),
                op: UpdateOp::Apply,
                ok: true,
                ..UpdateResult::default()
            };
            fs::write(
                bundle_clone.join("control/result.json"),
                serde_json::to_vec(&result).unwrap(),
            )
            .unwrap();
        });
        let mut seen = Vec::new();
        let got = wait_for_result(
            &bundle,
            id,
            Duration::from_secs(2),
            Some(&dir.path().join("serial.log")),
            &mut |line| seen.push(line.to_string()),
        )
        .unwrap();
        writer.join().unwrap();
        assert!(got.is_some());
        assert!(
            seen.iter().any(|line| line.contains("\"stage\":\"apply\"")),
            "{seen:?}"
        );
    }

    #[test]
    fn rollback_restores_the_newest_backup_when_reflinks_are_available() {
        let dir = tempfile::tempdir().unwrap();
        let config = config_with_assets(dir.path());
        let manager = manager(config, dir.path());
        let rootfs = manager.vm().rootfs_path(manager.config());
        fs::create_dir_all(rootfs.parent().unwrap()).unwrap();
        fs::write(&rootfs, b"before-update").unwrap();

        let backup = match backup::create(manager.config(), manager.vm(), &rootfs) {
            Ok(backup) => backup,
            Err(error) => {
                assert!(format!("{error:#}").contains("reflink"));
                return;
            }
        };
        fs::write(&rootfs, b"after-update").unwrap();

        let outcome = manager.update_rollback().unwrap();
        assert!(outcome.ok, "{:?}", outcome.messages);
        assert!(outcome.rolled_back);
        assert_eq!(outcome.backup.as_deref(), Some(backup.path.as_path()));
        assert_eq!(outcome.state.update_epoch, 1);
        let last = outcome.state.last_apply.as_ref().unwrap();
        assert_eq!(last.result, StoredApplyOutcome::RolledBack);
        assert_eq!(
            last.backup.as_deref(),
            Some(backup.path.to_string_lossy().as_ref())
        );
        assert_eq!(fs::read(&rootfs).unwrap(), b"before-update");
        assert!(backup.path.exists(), "rollback must not delete backups");
    }

    #[test]
    fn failed_manual_rollback_is_recorded_as_failed_not_rolled_back() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let manager = manager(config_with_assets(dir.path()), dir.path());
        let rootfs = manager.vm().rootfs_path(manager.config());
        fs::create_dir_all(rootfs.parent().unwrap()).unwrap();
        fs::write(&rootfs, b"modified-rootfs").unwrap();

        let backup = match backup::create(manager.config(), manager.vm(), &rootfs) {
            Ok(backup) => backup,
            Err(error) => {
                assert!(format!("{error:#}").contains("reflink"));
                return;
            }
        };
        // Make the backup unreadable so restore fails after the epoch bump.
        fs::set_permissions(&backup.path, fs::Permissions::from_mode(0o000)).unwrap();
        let state = UpdateState {
            fingerprint: Some("sha256:blocked".into()),
            ..UpdateState::default()
        };
        update_state::save(manager.config(), manager.vm(), &state).unwrap();

        let outcome = manager.update_rollback().unwrap();
        assert!(!outcome.ok);
        assert!(!outcome.rolled_back);
        let last = outcome.state.last_apply.as_ref().unwrap();
        assert_eq!(last.result, StoredApplyOutcome::Failed);
        assert!(
            outcome
                .state
                .reason
                .as_deref()
                .is_some_and(|reason| reason.contains("rollback restore failed")),
            "{:?}",
            outcome.state.reason
        );
        assert_eq!(
            outcome.state.auto_blocked_fingerprint.as_deref(),
            Some("sha256:blocked")
        );
        assert_eq!(outcome.state.update_epoch, 1);
        assert_eq!(fs::read(&rootfs).unwrap(), b"modified-rootfs");
        let stored = update_state::load(manager.config(), manager.vm()).unwrap();
        assert_eq!(
            stored.last_apply.unwrap().result,
            StoredApplyOutcome::Failed
        );
    }

    #[test]
    fn epoch_bump_helper_increments_and_persists_before_rootfs_changes() {
        let dir = tempfile::tempdir().unwrap();
        let manager = manager(config_with_assets(dir.path()), dir.path());
        let mut state = UpdateState {
            update_epoch: 2,
            ..UpdateState::default()
        };
        persist_epoch_bump(manager.config(), manager.vm(), &mut state).unwrap();
        assert_eq!(state.update_epoch, 3);
        let stored = update_state::load(manager.config(), manager.vm()).unwrap();
        assert_eq!(stored.update_epoch, 3);
    }
}
