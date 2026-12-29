//! Guest update modal state, per-VM badges and check/apply result handling.
//!
//! The state machine never talks to the guest helper itself. It only reads the
//! persisted [`UpdateState`] files and emits [`Effect::CheckUpdates`] /
//! [`Effect::ApplyUpdates`], which the runtime worker executes. This module
//! owns the modal model and the local bookkeeping around those effects.

use std::collections::{BTreeMap, BTreeSet};

use hegn_agent::update::{PackageScope, UpdateCategory, UpdateEntries, UpdateState};
use hegn_config::vm::{VmConfig, VmStore};
use hegn_vm::manager::update::{ApplyOptions, ApplyOutcome, UpdateCheckOutcome};
use hegn_vm::manager::update_state;

use super::*;

/// Interactive state of the update modal (`Modal::Updates`).
///
/// Row order is fixed for the renderer and keyboard navigation:
///
/// | row | toggle | meaning |
/// | --- | --- | --- |
/// | 0 | `include_harness` | harness / agent CLI updates |
/// | 1 | `include_packages` | apt package updates |
/// | 2 | `include_toolchains` | toolchain updates |
/// | 3 | `allow_major` | allow major-version harness upgrades |
///
/// [`Self::row_label`], [`Self::row_selected`] and [`Self::row_detail`] give
/// the UI renderer everything it needs without exposing the raw fields.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpdateModalState {
    pub vm: String,
    pub entries: UpdateEntries,
    pub include_harness: bool,
    pub include_packages: bool,
    pub include_toolchains: bool,
    pub allow_major: bool,
    /// Highlighted row, `0..ROWS`, wrapping at both ends.
    pub cursor: usize,
    pub busy: bool,
    pub progress: Option<String>,
    pub error: Option<String>,
    /// True once persisted state or a check result is available.
    pub loaded: bool,
    /// True while an update check is in flight (spinner).
    pub checking: bool,
    /// Non-fatal hint, for example that the guest helper is missing.
    pub note: Option<String>,
}

impl UpdateModalState {
    /// Number of interactive rows (harness, packages, toolchains, major).
    pub const ROWS: usize = 4;

    /// Row index of the harness toggle.
    pub const ROW_HARNESS: usize = 0;
    /// Row index of the package toggle.
    pub const ROW_PACKAGES: usize = 1;
    /// Row index of the toolchain toggle.
    pub const ROW_TOOLCHAINS: usize = 2;
    /// Row index of the major-upgrade toggle.
    pub const ROW_MAJOR: usize = 3;

    /// Build the modal from persisted state, pre-selecting every category with
    /// available updates and applying `allow_major_default` from the VM policy.
    pub fn from_state(
        vm: impl Into<String>,
        state: &UpdateState,
        allow_major_default: bool,
    ) -> Self {
        let mut modal = Self {
            vm: vm.into(),
            entries: state.entries.clone(),
            include_harness: false,
            include_packages: false,
            include_toolchains: false,
            allow_major: allow_major_default,
            cursor: Self::ROW_HARNESS,
            busy: false,
            progress: None,
            error: None,
            loaded: true,
            checking: false,
            note: None,
        };
        modal.preselect_available();
        modal
    }

    /// Reset the three category toggles to "selected when updates exist".
    pub fn preselect_available(&mut self) {
        self.include_harness = self
            .entries
            .harness
            .iter()
            .any(|harness| !harness.available.is_empty());
        self.include_packages = self.entries.packages.security + self.entries.packages.regular > 0;
        self.include_toolchains = self
            .entries
            .toolchains
            .iter()
            .any(|toolchain| toolchain.available);
    }

    /// Categories selected for an apply run, in canonical order.
    pub fn selected_categories(&self) -> Vec<UpdateCategory> {
        let mut selected = Vec::new();
        if self.include_harness {
            selected.push(UpdateCategory::Harness);
        }
        if self.include_packages {
            selected.push(UpdateCategory::Packages);
        }
        if self.include_toolchains {
            selected.push(UpdateCategory::Toolchains);
        }
        selected
    }

    /// Package scope requested by the interactive modal.
    ///
    /// Manual applies always cover all available packages. The security-only
    /// auto path belongs to the worker and never uses this scope.
    pub fn package_scope(&self) -> PackageScope {
        PackageScope::All
    }

    /// Toggle the row at `row`; unknown rows are ignored.
    pub fn toggle(&mut self, row: usize) {
        match row {
            Self::ROW_HARNESS => self.include_harness = !self.include_harness,
            Self::ROW_PACKAGES => self.include_packages = !self.include_packages,
            Self::ROW_TOOLCHAINS => self.include_toolchains = !self.include_toolchains,
            Self::ROW_MAJOR => self.allow_major = !self.allow_major,
            _ => {}
        }
    }

    /// Move the row cursor with wrap-around.
    pub fn move_cursor(&mut self, delta: isize) {
        self.cursor = (self.cursor as isize + delta).rem_euclid(Self::ROWS as isize) as usize;
    }

    /// Options emitted with [`Effect::ApplyUpdates`].
    pub fn apply_options(&self) -> ApplyOptions {
        ApplyOptions {
            selection: self.selected_categories(),
            package_scope: self.package_scope(),
            allow_major: self.allow_major,
            dry_run: false,
        }
    }

    /// Row title including counts/state for the renderer.
    pub fn row_label(&self, row: usize) -> String {
        match row {
            Self::ROW_HARNESS => format!("Harness ({})", self.harness_count()),
            Self::ROW_PACKAGES => format!(
                "Packages ({} security / {} regular)",
                self.entries.packages.security, self.entries.packages.regular
            ),
            Self::ROW_TOOLCHAINS => format!("Toolchains ({})", self.toolchain_count()),
            Self::ROW_MAJOR => format!(
                "Allow major updates: {}",
                if self.allow_major { "on" } else { "off" }
            ),
            _ => String::new(),
        }
    }

    /// Whether the row's checkbox is currently on.
    pub fn row_selected(&self, row: usize) -> bool {
        match row {
            Self::ROW_HARNESS => self.include_harness,
            Self::ROW_PACKAGES => self.include_packages,
            Self::ROW_TOOLCHAINS => self.include_toolchains,
            Self::ROW_MAJOR => self.allow_major,
            _ => false,
        }
    }

    /// One-line detail text shown next to a row.
    pub fn row_detail(&self, row: usize) -> String {
        match row {
            Self::ROW_HARNESS => {
                let details: Vec<String> = self
                    .entries
                    .harness
                    .iter()
                    .filter(|harness| !harness.available.is_empty())
                    .map(|harness| {
                        let suffix = if harness.major { " (major)" } else { "" };
                        format!(
                            "{} {} → {}{suffix}",
                            harness.name, harness.current, harness.available
                        )
                    })
                    .collect();
                if details.is_empty() {
                    "no harness updates".to_string()
                } else {
                    details.join(", ")
                }
            }
            Self::ROW_PACKAGES => {
                let names = &self.entries.packages.names;
                if names.is_empty() {
                    "no package updates".to_string()
                } else {
                    names.join(", ")
                }
            }
            Self::ROW_TOOLCHAINS => {
                let details: Vec<String> = self
                    .entries
                    .toolchains
                    .iter()
                    .filter(|toolchain| toolchain.available)
                    .map(|toolchain| {
                        format!(
                            "{} {} → {}",
                            toolchain.slug,
                            toolchain.current.as_deref().unwrap_or("?"),
                            toolchain.latest.as_deref().unwrap_or("latest")
                        )
                    })
                    .collect();
                if details.is_empty() {
                    "no toolchain updates".to_string()
                } else {
                    details.join(", ")
                }
            }
            Self::ROW_MAJOR => "major-version upgrades require explicit opt-in".to_string(),
            _ => String::new(),
        }
    }

    fn harness_count(&self) -> u32 {
        self.entries
            .harness
            .iter()
            .filter(|harness| !harness.available.is_empty())
            .count() as u32
    }

    fn toolchain_count(&self) -> u32 {
        self.entries
            .toolchains
            .iter()
            .filter(|toolchain| toolchain.available)
            .count() as u32
    }
}

impl App {
    /// Reload the persisted update state of every known VM.
    ///
    /// Missing or unreadable VM configs drop the entry; a malformed state file
    /// falls back to [`UpdateState::default`] so no stale badge survives.
    pub fn refresh_update_states(&mut self) {
        let mut names: BTreeSet<String> = self.vms.iter().map(|vm| vm.name.clone()).collect();
        if let Some(vm) = &self.vm_open {
            names.insert(vm.clone());
        }
        if let Some(vm) = &self.attached_vm {
            names.insert(vm.clone());
        }
        if let Ok(list) = VmStore::new(&self.config).list() {
            for vm in list {
                names.insert(vm.name);
            }
        }
        let store = VmStore::new(&self.config);
        let mut states = BTreeMap::new();
        for name in names {
            let Ok(vm_cfg) = store.load(&name) else {
                continue;
            };
            let state = update_state::load(&self.config, &vm_cfg).unwrap_or_default();
            states.insert(name, state);
        }
        self.update_states = states;
    }

    /// Badge text for a VM's update state.
    ///
    /// An in-flight apply wins with `↻`. Otherwise a pending guest update count
    /// shows `↑N`, independent of the policy mode (manual checks still surface
    /// updates when automatic checks are off). Zero or missing state is `None`.
    pub fn update_badge(&self, vm: &str) -> Option<String> {
        if self.update_busy.contains(vm) {
            return Some("↻".to_string());
        }
        let count = self.update_states.get(vm)?.entries.guest_update_count();
        (count > 0).then(|| format!("↑{count}"))
    }

    /// Uniform badge helper for UI renderers; mirrors [`Self::update_badge`].
    pub fn vm_update_badge(&self, vm: &str) -> Option<String> {
        self.update_badge(vm)
    }

    /// Persisted update state known to the app for `vm`.
    pub fn update_state_for(&self, vm: &str) -> Option<&UpdateState> {
        self.update_states.get(vm)
    }

    /// VM an update action applies to: the open VM screen wins, then the active
    /// project's VM, the filtered VM selection and the dashboard VM pane.
    pub(super) fn update_target_vm(&self) -> Option<String> {
        if let Some(vm) = &self.vm_open {
            return Some(vm.clone());
        }
        self.active_vm_name()
            .or_else(|| self.selected_vm().map(|vm| vm.name.clone()))
            .or_else(|| self.selected_dashboard_vm().map(|vm| vm.name.clone()))
    }

    fn load_update_context(&self, vm: &str) -> Result<(VmConfig, UpdateState), String> {
        let vm_cfg = VmStore::new(&self.config)
            .load(vm)
            .map_err(|err| format!("cannot read VM {vm}: {err:#}"))?;
        let state = update_state::load(&self.config, &vm_cfg)
            .map_err(|err| format!("cannot read update state for {vm}: {err:#}"))?;
        Ok((vm_cfg, state))
    }

    /// Open the update modal in checking state and request a manual check.
    pub(super) fn check_updates_action(&mut self) -> Vec<Effect> {
        let Some(vm) = self.update_target_vm() else {
            self.toast("no VM selected", ToastLevel::Warn);
            return Vec::new();
        };
        let vm_cfg = match VmStore::new(&self.config).load(&vm) {
            Ok(vm_cfg) => vm_cfg,
            Err(err) => {
                self.toast(format!("cannot read VM {vm}: {err:#}"), ToastLevel::Error);
                return Vec::new();
            }
        };
        let effective = self.config.updates.resolve(vm_cfg.updates.as_ref());
        let state = match update_state::load(&self.config, &vm_cfg) {
            Ok(state) => state,
            Err(err) => {
                self.toast(
                    format!("cannot read update state for {vm}: {err:#}"),
                    ToastLevel::Error,
                );
                UpdateState::default()
            }
        };
        self.update_states.insert(vm.clone(), state.clone());
        let mut modal = UpdateModalState::from_state(&vm, &state, effective.allow_major);
        modal.checking = true;
        modal.loaded = false;
        modal.error = None;
        modal.note = None;
        self.modal = Some(Modal::Updates(modal));
        vec![Effect::CheckUpdates { vm }]
    }

    /// Open the apply modal from the known state; never applies immediately.
    pub(super) fn open_apply_updates_action(&mut self) -> Vec<Effect> {
        let Some(vm) = self.update_target_vm() else {
            self.toast("no VM selected", ToastLevel::Warn);
            return Vec::new();
        };
        let (vm_cfg, state) = match self.load_update_context(&vm) {
            Ok(context) => context,
            Err(err) => {
                self.toast(err, ToastLevel::Error);
                return Vec::new();
            }
        };
        let effective = self.config.updates.resolve(vm_cfg.updates.as_ref());
        self.update_states.insert(vm.clone(), state.clone());
        if !state.entries.guest_updates() {
            self.toast(format!("no updates available for {vm}"), ToastLevel::Info);
            return Vec::new();
        }
        let modal = UpdateModalState::from_state(&vm, &state, effective.allow_major);
        self.modal = Some(Modal::Updates(modal));
        Vec::new()
    }

    /// Open a read-only update status view from the persisted state.
    pub(super) fn open_update_status_action(&mut self) -> Vec<Effect> {
        let Some(vm) = self.update_target_vm() else {
            self.toast("no VM selected", ToastLevel::Warn);
            return Vec::new();
        };
        let (vm_cfg, state) = match self.load_update_context(&vm) {
            Ok(context) => context,
            Err(err) => {
                self.toast(err, ToastLevel::Error);
                return Vec::new();
            }
        };
        let effective = self.config.updates.resolve(vm_cfg.updates.as_ref());
        self.update_states.insert(vm.clone(), state.clone());
        let mut modal = UpdateModalState::from_state(&vm, &state, effective.allow_major);
        modal.checking = false;
        modal.loaded = true;
        if state.checked_at.is_none() && state.fingerprint.is_none() {
            modal.note = Some("no update check recorded yet — press u to check".to_string());
        } else if let Some(reason) = &state.reason {
            modal.note = Some(reason.clone());
        }
        self.modal = Some(Modal::Updates(modal));
        Vec::new()
    }

    /// Record that the user has seen the current update fingerprint for `vm`.
    pub fn mark_update_prompted(&mut self, vm: &str) {
        let Ok(vm_cfg) = VmStore::new(&self.config).load(vm) else {
            return;
        };
        let mut state = match self.update_states.get(vm) {
            Some(state) => state.clone(),
            None => match update_state::load(&self.config, &vm_cfg) {
                Ok(state) => state,
                Err(err) => {
                    self.toast(
                        format!("cannot read update state for {vm}: {err:#}"),
                        ToastLevel::Warn,
                    );
                    return;
                }
            },
        };
        state.prompted_fingerprint = state.fingerprint.clone();
        match update_state::save(&self.config, &vm_cfg, &state) {
            Ok(()) => {
                self.update_states.insert(vm.to_string(), state);
            }
            Err(err) => self.toast(
                format!("could not record update prompt for {vm}: {err:#}"),
                ToastLevel::Warn,
            ),
        }
    }

    /// Close the update modal, mark its fingerprint prompted and resume any
    /// attach that was held back by the update gate.
    pub(super) fn close_update_modal(&mut self) -> Vec<Effect> {
        let Some(Modal::Updates(state)) = self.modal.take() else {
            return Vec::new();
        };
        self.mark_update_prompted(&state.vm);
        self.finish_pending_update_attach()
    }

    /// Feed the result of a background update check into the app.
    ///
    /// Updates the badge map and the open modal. When the check was triggered
    /// by the attach gate, a new fingerprint keeps the modal open so the user
    /// can decide; no new fingerprint, a missing helper or an error resumes the
    /// pending attach instead of blocking it.
    pub fn handle_update_check_finished(
        &mut self,
        vm: &str,
        outcome: Result<UpdateCheckOutcome, String>,
    ) -> Vec<Effect> {
        match outcome {
            Ok(outcome) => {
                let state = outcome.state;
                self.update_states.insert(vm.to_string(), state.clone());
                let first_load = matches!(
                    &self.modal,
                    Some(Modal::Updates(modal)) if modal.vm == vm && !modal.loaded
                );
                if let Some(Modal::Updates(modal)) = self.modal.as_mut()
                    && modal.vm == vm
                {
                    modal.checking = false;
                    modal.loaded = true;
                    modal.busy = false;
                    modal.entries = state.entries.clone();
                    modal.error = None;
                    modal.note = outcome.message.clone().or_else(|| {
                        (!outcome.helper_ready).then(|| {
                            "update helper not available — restart the VM to install it".to_string()
                        })
                    });
                    if first_load {
                        modal.preselect_available();
                    }
                }
                let new_fingerprint =
                    state.fingerprint.is_some() && state.fingerprint != state.prompted_fingerprint;
                if self
                    .pending_update_attach
                    .as_ref()
                    .is_some_and(|pending| pending.vm == vm)
                {
                    if outcome.helper_ready && new_fingerprint {
                        return Vec::new();
                    }
                    if let Some(Modal::Updates(modal)) = &self.modal
                        && modal.vm == vm
                    {
                        self.modal = None;
                    }
                    if let Some(message) = &outcome.message {
                        self.toast(message.clone(), ToastLevel::Info);
                    }
                    if !outcome.helper_ready {
                        self.toast(
                            format!("update helper missing for {vm}; continuing attach"),
                            ToastLevel::Warn,
                        );
                    }
                    return self.finish_pending_update_attach();
                }
                Vec::new()
            }
            Err(error) => {
                self.toast(format!("update check failed: {error}"), ToastLevel::Error);
                if let Some(Modal::Updates(modal)) = self.modal.as_mut()
                    && modal.vm == vm
                {
                    modal.checking = false;
                    modal.loaded = true;
                    modal.busy = false;
                    modal.error = Some(error);
                }
                if self
                    .pending_update_attach
                    .as_ref()
                    .is_some_and(|pending| pending.vm == vm)
                {
                    if let Some(Modal::Updates(modal)) = &self.modal
                        && modal.vm == vm
                    {
                        self.modal = None;
                    }
                    return self.finish_pending_update_attach();
                }
                Vec::new()
            }
        }
    }

    /// Feed the result of a background update apply into the app.
    ///
    /// Success closes the modal and resumes a held attach; failure keeps the
    /// modal open with the error so the user can retry or close it.
    pub fn handle_update_apply_finished(
        &mut self,
        vm: &str,
        outcome: Result<ApplyOutcome, String>,
    ) -> Vec<Effect> {
        self.update_busy.remove(vm);
        match outcome {
            Ok(outcome) => {
                self.update_states
                    .insert(vm.to_string(), outcome.state.clone());
                if outcome.ok && !outcome.rolled_back {
                    if let Some(Modal::Updates(modal)) = &self.modal
                        && modal.vm == vm
                    {
                        self.modal = None;
                    }
                    let message = if outcome.messages.is_empty() {
                        format!("updates applied to {vm}")
                    } else {
                        format!("updates applied to {vm}: {}", outcome.messages.join("; "))
                    };
                    self.toast(message, ToastLevel::Info);
                    if self
                        .pending_update_attach
                        .as_ref()
                        .is_some_and(|pending| pending.vm == vm)
                    {
                        self.finish_pending_update_attach()
                    } else {
                        Vec::new()
                    }
                } else {
                    let detail = if outcome.messages.is_empty() {
                        format!("update failed for {vm}")
                    } else {
                        format!("update failed for {vm}: {}", outcome.messages.join("; "))
                    };
                    self.toast(detail.clone(), ToastLevel::Error);
                    if let Some(Modal::Updates(modal)) = self.modal.as_mut()
                        && modal.vm == vm
                    {
                        modal.busy = false;
                        modal.checking = false;
                        modal.loaded = true;
                        modal.error = Some(detail);
                    }
                    Vec::new()
                }
            }
            Err(error) => {
                self.toast(format!("update apply failed: {error}"), ToastLevel::Error);
                if let Some(Modal::Updates(modal)) = self.modal.as_mut()
                    && modal.vm == vm
                {
                    modal.busy = false;
                    modal.checking = false;
                    modal.loaded = true;
                    modal.error = Some(error);
                }
                Vec::new()
            }
        }
    }
}
