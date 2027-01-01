//! Dashboard and VM state: loading project lists, filters, selection and the
//! periodic poll.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::time::Instant;

use hegn_config::Config;
use hegn_project as project;
use hegn_project::state::StateStore;
use hegn_project::{GitSummary, Project, ProjectEntry, ProjectKind, ProjectMeta, ProjectRegistry};
use hegn_security::SecurityEngine;
use hegn_session::snapshot::SnapshotStore;
use hegn_session::terminal::TerminalBuffer;
use hegn_vm::VmPaths;
use hegn_vm::registry::VmSummary;

use super::util::clamp_index;
use super::*;

fn load_vm_profiles(config: &Config) -> HashMap<String, Vec<String>> {
    hegn_config::vm::VmStore::new(config)
        .list()
        .map(|vms| vms.into_iter().map(|vm| (vm.name, vm.profiles)).collect())
        .unwrap_or_default()
}

impl App {
    pub fn new(config: Config) -> Self {
        let store = StateStore::load(config.state_dir.join("state.json"));
        let snapshots = SnapshotStore::new(&config.snapshots_dir)
            .list()
            .unwrap_or_default();
        let vms = hegn_vm::registry::VmRegistry::new(config.clone())
            .summaries()
            .unwrap_or_default();
        let project_entries = ProjectRegistry::load(&config.state_dir)
            .map(|registry| registry.entries().to_vec())
            .unwrap_or_default();
        let assets_ready = config.vm_assets_ready();
        let vm_profiles = load_vm_profiles(&config);
        let vm = VmStatus::from_config(&config);
        let security_engine = SecurityEngine::new(config.security);
        let mut app = Self {
            config,
            store,
            projects: Vec::new(),
            visible: Vec::new(),
            selected: 0,
            query: String::new(),
            searching: false,
            focus: Focus::Projects,
            screen: Screen::Dashboard,
            open_project: None,
            vm_open: None,
            project_view: ProjectView::Split,
            terminal_focus: false,
            section_hits: Vec::new(),
            vm_section_hits: Vec::new(),
            terminal_hit: None,
            terminal_strip_hit: None,
            modal: None,
            vm,
            attached_vm: None,
            health: None,
            snapshots,
            selected_snapshot: 0,
            project_snapshots: Vec::new(),
            project_snapshot_selected: 0,
            vm_snapshots: Vec::new(),
            vm_snapshot_selected: 0,
            snapshot_rows: Vec::new(),
            project_entries,
            vms,
            vm_visible: Vec::new(),
            vm_selected: 0,
            dashboard_vm_selected: 0,
            dashboard_vm_rows: Vec::new(),
            dashboard_panes: Vec::new(),
            vm_project: None,
            vm_rows: Vec::new(),
            vm_members: Vec::new(),
            vm_member_selected: 0,
            vm_member_rows: Vec::new(),
            project_rows: Vec::new(),
            project_meta: ProjectMeta::default(),
            session: None,
            terminal: TerminalBuffer::default(),
            input: String::new(),
            terminal_mode: TerminalMode::Normal,
            scroll: 0,
            toast: None,
            pending_apply: BTreeSet::new(),
            update_states: BTreeMap::new(),
            update_busy: BTreeSet::new(),
            pending_update_attach: None,
            pending_shell_dotfile_attach: None,
            download: None,
            provision: None,
            pending_launch: None,
            pending_attach: None,
            ssh_attach_in_flight: None,
            pending_file_manager: None,
            ssh_attach_sequence: 0,
            provision_running: false,
            provision_ready_seen: false,
            footer_hits: Vec::new(),
            config_rows: Vec::new(),
            config_steppers: Vec::new(),
            config_tabs: Vec::new(),
            modal_fields: Vec::new(),
            modal_rows: Vec::new(),
            config_hover: None,
            hovered: None,
            pending_quit: None,
            modal_scroll: None,
            scroll_hover: false,
            scroll_dragging: false,
            should_quit: false,
            loading: true,
            loading_since: Some(Instant::now()),
            session_closed_reported: false,
            viewport: (120, 40),
            tick: 0,
            security_engine,
            pending_clone: None,
            clone_modal: None,
            clone_started: None,
            busy_jobs: Vec::new(),
            busy_sequence: 0,
            guest_paths: HashMap::new(),
            vm_profiles,
            assets_ready,
            project_entry_index: HashMap::new(),
            project_alias_index: HashMap::new(),
            zoxide_cache: None,
            pending_completions_prompt: None,
            last_click: None,
        };
        app.rebuild_project_entry_index();
        app.refresh_guest_paths();
        app.refresh_update_states();
        app
    }

    /// Install a fresh project list (usually from the background scanner).
    pub fn set_projects(&mut self, mut projects: Vec<Project>) {
        projects.retain(|project| !self.store.is_hidden(&project.path));
        let opened = self.store.state().opened_at();
        for project in &mut projects {
            project.last_opened = opened.get(&project.path).copied();
        }
        let previous = self.selected_project().map(|p| p.path.clone());
        self.projects = projects;
        self.loading = false;
        self.loading_since = None;
        self.refresh_project_entries();
        self.merge_registry_projects();
        self.refresh_filter();
        let preferred = previous.or_else(|| self.store.state().last_project.clone());
        if let Some(path) = preferred
            && let Some(index) = self
                .visible
                .iter()
                .position(|&i| hegn_vm::same_project(&self.projects[i].path, &path))
        {
            self.selected = index;
        }
        self.refresh_guest_paths();
    }

    pub fn add_project(&mut self, project: Project) {
        let path = project.path.clone();
        // Creating or importing a project that was previously removed with
        // "keep files" makes it visible again.
        if let Err(err) = self.store.set_project_hidden(&path, false) {
            self.toast(
                format!("could not update the project list: {err}"),
                ToastLevel::Warn,
            );
        }
        self.projects.retain(|p| p.path != project.path);
        self.projects.push(project);
        self.projects
            .sort_by_key(|project| project.name.to_lowercase());
        self.loading = false;
        self.loading_since = None;
        self.query.clear();
        self.refresh_project_entries();
        self.merge_registry_projects();
        self.refresh_filter();
        if let Some(index) = self
            .visible
            .iter()
            .position(|&i| hegn_vm::same_project(&self.projects[i].path, &path))
        {
            self.selected = index;
        }
        self.refresh_guest_paths();
    }

    /// Reload the private project registry (assignment and membership).
    pub fn refresh_project_entries(&mut self) {
        self.project_entries = ProjectRegistry::load(&self.config.state_dir)
            .map(|registry| registry.entries().to_vec())
            .unwrap_or_default();
        self.rebuild_project_entry_index();
    }

    pub(super) fn rebuild_project_entry_index(&mut self) {
        let mut index = HashMap::with_capacity(self.project_entries.len() * 2);
        for (i, entry) in self.project_entries.iter().enumerate() {
            index.entry(entry.path.clone()).or_insert(i);
            if let Ok(canonical) = entry.path.canonicalize() {
                index.entry(canonical).or_insert(i);
            }
        }
        // Also map raw picker paths (e.g. import symlinks) to their canonical entry
        // so rendering `self.projects` hits O(1) without calling `canonicalize()`.
        for project in &self.projects {
            if !index.contains_key(&project.path)
                && let Ok(canonical) = project.path.canonicalize()
                && let Some(&entry_idx) = index.get(&canonical)
            {
                index.insert(project.path.clone(), entry_idx);
            }
        }
        self.project_entry_index = index;
    }

    pub(super) fn rebuild_project_alias_index(&mut self) {
        let mut index = HashMap::with_capacity(self.projects.len() * 2);
        for (i, project) in self.projects.iter().enumerate() {
            index.entry(project.path.clone()).or_insert(i);
            if let Ok(canonical) = project.path.canonicalize() {
                index.entry(canonical).or_insert(i);
            }
        }
        self.project_alias_index = index;
    }

    /// Whether `path` is still the key an index maps to `idx`.
    ///
    /// The indexes are built from the exact entry path plus its canonical and
    /// picker-alias keys, all pointing at the same entry. A hit is therefore
    /// only trustworthy while the entry stored at `idx` still owns its own
    /// path key: after the list was mutated without a rebuild, the old slot
    /// holds a different entry and this check fails. Keeping the check in the
    /// index avoids re-canonicalizing every alias lookup on the render path.
    fn index_slot_is_current(index: &HashMap<PathBuf, usize>, path: &Path, idx: usize) -> bool {
        index.get(path) == Some(&idx)
    }

    /// Merge registry-only External projects that discovery cannot see.
    ///
    /// `hegn project assign ~/code/parser --vm rust` registers a project outside
    /// the projects root without creating a picker link. Those rows still belong
    /// in the dashboard, deduped by canonical path against discovery.
    pub fn merge_registry_projects(&mut self) {
        let opened = self.store.state().opened_at();
        let root = self
            .config
            .projects_root
            .canonicalize()
            .unwrap_or_else(|_| self.config.projects_root.clone());
        let mut known_canonical: std::collections::HashSet<PathBuf> = self
            .projects
            .iter()
            .map(|p| p.path.canonicalize().unwrap_or_else(|_| p.path.clone()))
            .collect();
        for entry in self.project_entries.clone() {
            if entry.kind != ProjectKind::External || entry.hidden {
                continue;
            }
            let path = entry.path.clone();
            let canonical = path.canonicalize().unwrap_or_else(|_| path.clone());
            if canonical.starts_with(&root) {
                continue;
            }
            if !known_canonical.insert(canonical.clone()) {
                continue;
            }
            let mut project = Project::load(canonical.clone());
            project.name = entry.name.clone();
            project.last_opened = opened.get(&canonical).copied();
            self.projects.push(project);
        }
        self.rebuild_project_alias_index();
        self.rebuild_project_entry_index();
    }

    /// Registry entry for a project path, tolerating a symlinked projects root.
    pub fn project_entry(&self, path: &std::path::Path) -> Option<&ProjectEntry> {
        if let Some(&idx) = self.project_entry_index.get(path)
            && let Some(entry) = self.project_entries.get(idx)
            && (entry.path == path
                || Self::index_slot_is_current(&self.project_entry_index, &entry.path, idx))
        {
            return Some(entry);
        }
        if let Some(entry) = self.project_entries.iter().find(|entry| entry.path == path) {
            return Some(entry);
        }
        // If `project_entries` was mutated directly (e.g. in tests) without
        // rebuilding the index, fall back to `same_project`.
        let index_stale = self
            .project_entries
            .iter()
            .any(|entry| !self.project_entry_index.contains_key(&entry.path));
        if index_stale {
            return self
                .project_entries
                .iter()
                .find(|entry| hegn_vm::same_project(&entry.path, path));
        }
        if !self.project_alias_index.contains_key(path)
            && let Ok(canonical) = path.canonicalize()
            && let Some(&idx) = self.project_entry_index.get(&canonical)
            && let Some(entry) = self.project_entries.get(idx)
            && Self::index_slot_is_current(&self.project_entry_index, &entry.path, idx)
        {
            return Some(entry);
        }
        None
    }

    /// Picker name of the project that aliases `path`, when one exists.
    ///
    /// Registry entries keep the canonical name while the picker may list the
    /// same directory under a differently named symlink; use this for display
    /// only and keep the registry entry for assignment and security decisions.
    pub fn project_alias(&self, path: &std::path::Path) -> Option<&str> {
        if let Some(&idx) = self.project_alias_index.get(path)
            && let Some(project) = self.projects.get(idx)
            && (project.path == path
                || Self::index_slot_is_current(&self.project_alias_index, &project.path, idx))
        {
            return Some(project.name.as_str());
        }
        if let Some(project) = self.projects.iter().find(|project| project.path == path) {
            return Some(project.name.as_str());
        }
        let index_stale = self
            .projects
            .iter()
            .any(|project| !self.project_alias_index.contains_key(&project.path));
        if index_stale {
            return self
                .projects
                .iter()
                .find(|project| hegn_vm::same_project(&project.path, path))
                .map(|project| project.name.as_str());
        }
        if let Ok(canonical) = path.canonicalize()
            && let Some(&idx) = self.project_alias_index.get(&canonical)
            && let Some(project) = self.projects.get(idx)
            && Self::index_slot_is_current(&self.project_alias_index, &project.path, idx)
        {
            return Some(project.name.as_str());
        }
        None
    }

    /// Name of the VM a project is assigned to.
    pub fn project_vm_name(&self, path: &std::path::Path) -> Option<&str> {
        self.project_entry(path)
            .and_then(|entry| entry.vm.as_deref())
    }

    /// Summary of the VM a project is assigned to.
    pub fn project_vm(&self, path: &std::path::Path) -> Option<&VmSummary> {
        let name = self.project_vm_name(path)?;
        self.vms.iter().find(|summary| summary.name == name)
    }

    /// VM of the open project, the open VM screen, or the selected project.
    pub fn active_vm_name(&self) -> Option<String> {
        if self.screen == Screen::Vm {
            return self.vm_open.clone();
        }
        let project = self
            .active_project()
            .map(|project| project.path.clone())
            .or_else(|| self.open_project.clone())?;
        self.project_vm_name(&project).map(str::to_string)
    }

    /// The one VM the UI may act on without asking, if any.
    ///
    /// An explicitly attached console, the VM screen's open VM, or the VM
    /// assigned to the active/selected project is unambiguous. The dashboard's
    /// filtered VM list and the first entry are not: using them let
    /// delete/config/launch act on an arbitrary VM.
    pub fn active_vm_summary(&self) -> Option<&VmSummary> {
        let name = self.attached_vm.clone().or_else(|| self.active_vm_name())?;
        self.vms.iter().find(|summary| summary.name == name)
    }

    /// Recompute the cached guest mount paths for the VMs this session knows.
    ///
    /// [`hegn_vm::manager::BootPlan::build`] reads the VM config and the
    /// membership manifest. Keeping it here means neither `draw()` nor effect
    /// dispatch ever builds a boot plan; callers refresh after VM start/stop,
    /// assignment/detach and membership changes, and once a screen opens.
    pub fn refresh_guest_paths(&mut self) {
        let mut names = BTreeSet::new();
        if let Some(vm) = &self.attached_vm {
            names.insert(vm.clone());
        }
        if let Some(vm) = self.session.as_ref().map(|session| session.vm_name()) {
            names.insert(vm.to_string());
        }
        if let Some(vm) = &self.vm_open {
            names.insert(vm.clone());
        }
        if let Some(vm) = self.active_vm_name() {
            names.insert(vm);
        }
        for vm in &self.vms {
            names.insert(vm.name.clone());
        }
        for entry in &self.project_entries {
            if let Some(vm) = &entry.vm {
                names.insert(vm.clone());
            }
        }
        let store = hegn_config::vm::VmStore::new(&self.config);
        let Ok(registry) = ProjectRegistry::load(&self.config.state_dir) else {
            self.guest_paths.clear();
            return;
        };
        let mut cache = HashMap::with_capacity(names.len());
        for name in names {
            let paths = self.resolve_vm_guest_paths(&store, &registry, &name);
            cache.insert(name, paths);
        }
        self.guest_paths = cache;
    }

    /// Resolve the guest paths of one VM from disk. Only cache refreshes call
    /// this; the renderer and effect dispatcher read [`App::guest_paths`].
    fn resolve_vm_guest_paths(
        &self,
        store: &hegn_config::vm::VmStore,
        registry: &ProjectRegistry,
        vm: &str,
    ) -> HashMap<String, String> {
        if let Ok(config) = store.load(vm) {
            let paths = VmPaths::from_vm(&self.config, &config);
            if let Ok(plan) =
                hegn_vm::manager::BootPlan::build(&self.config, &config, store, registry, &paths)
            {
                return plan
                    .members
                    .into_iter()
                    .map(|member| (member.name, member.guest_path))
                    .collect();
            }
        }
        registry
            .exported_members(vm)
            .into_iter()
            .map(|entry| {
                (
                    entry.name.clone(),
                    format!(
                        "{}/{}",
                        self.config.guest_projects_base,
                        hegn_vm::manager::slugify(&entry.name)
                    ),
                )
            })
            .collect()
    }

    /// Guest paths of every exported member of a VM, from the cache.
    pub fn vm_guest_paths(&self, vm: &str) -> HashMap<String, String> {
        self.guest_paths.get(vm).cloned().unwrap_or_default()
    }

    /// Guest path of one project, when it is an exported member.
    ///
    /// Cache-only: this is called from `draw()`, so it must never touch disk.
    pub fn project_guest_path(&self, path: &std::path::Path) -> Option<String> {
        let entry = self.project_entry(path)?;
        let vm = entry.vm.as_deref()?;
        self.guest_paths.get(vm)?.get(&entry.name).cloned()
    }

    /// VM badge shown next to a dashboard project row.
    pub fn project_vm_badge(&self, path: &std::path::Path) -> String {
        match self.project_vm_name(path) {
            Some(name) => {
                let members = self
                    .vms
                    .iter()
                    .find(|summary| summary.name == name)
                    .map(|summary| summary.members)
                    .unwrap_or(0);
                if members > 1 {
                    format!("⬢ {name} · {members}p")
                } else {
                    format!("⬢ {name}")
                }
            }
            None => "unassigned".to_string(),
        }
    }

    /// Newest snapshot owned by `vm`.
    pub fn newest_snapshot_for_vm(
        &self,
        vm: &str,
    ) -> Option<&hegn_session::snapshot::SnapshotMeta> {
        self.snapshots
            .iter()
            .filter(|snapshot| snapshot.vm() == Some(vm))
            .max_by_key(|snapshot| snapshot.created_at)
    }

    /// Open the reusable VM screen.
    pub fn open_vm_screen(&mut self, name: String) -> Vec<Effect> {
        if !self.vms.iter().any(|summary| summary.name == name) {
            self.toast(format!("unknown VM {name}"), ToastLevel::Warn);
            return Vec::new();
        }
        let preferred = self.active_project().map(|project| project.path.clone());
        self.vm_open = Some(name);
        self.screen = Screen::Vm;
        self.focus = Focus::Projects;
        self.terminal_focus = false;
        self.refresh_vm_members();
        if let Some(path) = preferred {
            self.select_vm_member(&path);
        }
        self.refresh_vm_snapshots();
        self.refresh_guest_paths();
        Vec::new()
    }

    /// Load the member list of the open VM or the active project's VM.
    ///
    /// The project screen does not set [`App::vm_open`], so using it alone
    /// cleared the member list on every poll and made a multi-member VM look
    /// like it had no siblings.
    pub fn refresh_vm_members(&mut self) {
        let Some(vm) = self.vm_open.clone().or_else(|| self.active_vm_name()) else {
            self.clear_vm_members();
            return;
        };
        self.refresh_vm_members_for(&vm);
    }

    /// Load the member list of `vm` without opening its screen.
    pub(super) fn refresh_vm_members_for(&mut self, vm: &str) {
        let previous = self
            .vm_members
            .get(self.vm_member_selected)
            .map(|member| member.path.clone());
        self.vm_members = ProjectRegistry::load(&self.config.state_dir)
            .map(|registry| {
                registry
                    .members(vm)
                    .into_iter()
                    .cloned()
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        if let Some(path) = previous {
            self.select_vm_member(&path);
        }
        if self.vm_member_selected >= self.vm_members.len() {
            self.vm_member_selected = self.vm_members.len().saturating_sub(1);
        }
    }

    /// Select the member row whose project path matches `path`.
    pub(super) fn select_vm_member(&mut self, path: &Path) {
        if let Some(index) = self
            .vm_members
            .iter()
            .position(|member| hegn_vm::same_project(&member.path, path))
        {
            self.vm_member_selected = index;
        }
    }

    /// Drop a member list whose project is not assigned to a VM.
    pub(super) fn clear_vm_members(&mut self) {
        self.vm_members.clear();
        self.vm_member_selected = 0;
    }

    /// Rebuild the VM-scoped snapshot list.
    pub fn refresh_vm_snapshots(&mut self) {
        let Some(vm) = self.vm_open.clone() else {
            self.vm_snapshots.clear();
            self.vm_snapshot_selected = 0;
            return;
        };
        self.vm_snapshots = self
            .snapshots
            .iter()
            .enumerate()
            .filter(|(_, snapshot)| snapshot.vm() == Some(vm.as_str()))
            .map(|(index, _)| index)
            .collect();
        if self.vm_snapshot_selected >= self.vm_snapshots.len() {
            self.vm_snapshot_selected = self.vm_snapshots.len().saturating_sub(1);
        }
    }

    /// Read the last `hegn-health` line from the active VM's log.
    ///
    /// The guest writes it at boot; the host never queries the guest from the
    /// renderer. A missing or stale line is shown as `not checked`.
    pub fn refresh_health(&mut self) {
        let serial = self
            .active_vm_summary()
            .and_then(|summary| summary.serial_log.clone())
            .or_else(|| {
                self.selected_vm()
                    .and_then(|summary| summary.serial_log.clone())
            });
        let Some(path) = serial else {
            self.health = None;
            return;
        };
        let bytes = hegn_session::logs::tail_bytes(&path, 200).unwrap_or_default();
        let text = String::from_utf8_lossy(&bytes);
        self.health = VmHealth::parse(&text);
    }

    pub fn refresh_filter(&mut self) {
        self.visible = project::filter_projects(&self.projects, &self.query);
        if self.visible.is_empty() {
            self.selected = 0;
        } else if self.selected >= self.visible.len() {
            self.selected = self.visible.len() - 1;
        }
        self.refresh_vm_filter();
    }

    pub fn selected_project(&self) -> Option<&Project> {
        self.visible
            .get(self.selected)
            .and_then(|&i| self.projects.get(i))
    }

    /// Project shown on the project screen, frozen when it was entered.
    ///
    /// The picker (symlink alias) and the registry (canonical path) may name
    /// the same directory differently, so every stage compares paths through
    /// [`hegn_vm::same_project`].
    pub fn active_project(&self) -> Option<&Project> {
        match &self.open_project {
            Some(path) => {
                if let Some(project) = self
                    .projects
                    .iter()
                    .find(|project| hegn_vm::same_project(&project.path, path))
                {
                    return Some(project);
                }
                // Clone consoles record their private workspace as the session
                // project. Map it back to the original project for the chrome.
                let project_path = self
                    .project_entries
                    .iter()
                    .find(|entry| hegn_vm::same_project(&entry.path, path))
                    .map(|entry| entry.path.clone())
                    .or_else(|| {
                        self.vms
                            .iter()
                            .find(|vm| {
                                hegn_vm::same_project(&vm.workspace, path)
                                    || hegn_vm::same_project(&vm.project, path)
                            })
                            .map(|vm| vm.project.clone())
                    })?;
                self.projects
                    .iter()
                    .find(|project| hegn_vm::same_project(&project.path, &project_path))
            }
            None => self.selected_project(),
        }
    }

    pub fn selected_vm(&self) -> Option<&VmSummary> {
        self.vm_visible
            .get(self.vm_selected)
            .and_then(|&index| self.vms.get(index))
    }

    /// VM selected in the dashboard's all-VM pane.
    pub fn selected_dashboard_vm(&self) -> Option<&VmSummary> {
        self.vms.get(self.dashboard_vm_selected)
    }

    /// Whether the cached VM summary list reports `vm` as running.
    pub fn vm_is_running(&self, vm: &str) -> bool {
        self.vms
            .iter()
            .any(|summary| summary.name == vm && summary.state == "running")
    }

    /// Keep the dashboard VM selection inside the list after a refresh.
    pub fn clamp_dashboard_vm_selection(&mut self) {
        if self.vms.is_empty() {
            self.dashboard_vm_selected = 0;
        } else if self.dashboard_vm_selected >= self.vms.len() {
            self.dashboard_vm_selected = self.vms.len() - 1;
        }
    }

    /// Rebuild the VM list so it only contains the VM of the project selected
    /// in the project list.
    pub fn refresh_vm_filter(&mut self) {
        let selected = self.selected_vm().map(|vm| vm.name.clone());
        self.refresh_vm_filter_named(selected);
    }

    /// Rebuild the filter while preserving `selected` by name. The name must be
    /// captured before [`App::vms`] is replaced: the visible indices point
    /// into the old vector.
    pub(super) fn refresh_vm_filter_named(&mut self, selected: Option<String>) {
        let project = self
            .active_project()
            .map(|project| project.path.clone())
            .or_else(|| self.open_project.clone());
        let project_changed = self.vm_project != project;
        self.vm_project = project.clone();

        let vm = project
            .as_deref()
            .and_then(|project| self.project_vm_name(project))
            .map(str::to_string)
            .or_else(|| {
                // The registry may not have loaded yet (for example right after
                // a scan). A VM whose summary names this exact project is still
                // an unambiguous match; never pick the first VM instead.
                let project = project.as_deref()?;
                let mut matches = self
                    .vms
                    .iter()
                    .filter(|summary| hegn_vm::same_project(&summary.project, project));
                let first = matches.next()?;
                matches.next().is_none().then(|| first.name.clone())
            });
        self.vm_visible = match vm {
            Some(vm) => self
                .vms
                .iter()
                .enumerate()
                .filter(|(_, summary)| summary.name == vm)
                .map(|(index, _)| index)
                .collect(),
            None => Vec::new(),
        };

        if !project_changed
            && let Some(name) = selected
            && let Some(index) = self
                .vm_visible
                .iter()
                .position(|&index| self.vms[index].name == name)
        {
            self.vm_selected = index;
            return;
        }
        self.vm_selected = 0;
    }

    /// Refresh the VM list from disk/process state. Cheap enough for the UI
    /// tick; it only reads files and `/proc`.
    pub fn refresh_vms(&mut self) {
        let selected = self.selected_vm().map(|vm| vm.name.clone());
        let selected_project = self.selected_project().map(|project| project.path.clone());
        let registry = hegn_vm::registry::VmRegistry::new(self.config.clone());
        if let Ok(vms) = registry.summaries() {
            self.vms = vms;
        }
        self.vm_profiles = load_vm_profiles(&self.config);
        self.assets_ready = self.config.vm_assets_ready();
        self.refresh_project_entries();
        self.merge_registry_projects();
        self.refresh_filter();
        if let Some(path) = selected_project
            && let Some(index) = self
                .visible
                .iter()
                .position(|&i| hegn_vm::same_project(&self.projects[i].path, &path))
        {
            self.selected = index;
        }
        self.refresh_vm_filter_named(selected);
        self.clamp_dashboard_vm_selection();
        self.refresh_vm_members();
        self.refresh_project_snapshots();
        self.refresh_vm_snapshots();
        let active = self.active_vm_summary().cloned();
        if let Some(summary) = active {
            self.vm.vcpus = summary.vcpus;
            self.vm.memory_mib = summary.memory_mib;
            // Do not overwrite the optimistic Starting state while the attach
            // thread is still booting; it would re-enable double starts.
            if self.vm.state != VmUiState::Starting {
                self.vm.state = match summary.state.as_str() {
                    "running" => VmUiState::Running,
                    "paused" => VmUiState::Paused,
                    _ => VmUiState::Stopped,
                };
            }
        } else if self.session.is_none() && self.vm.state != VmUiState::Starting {
            self.vm.state = VmUiState::Stopped;
            self.vm.started_at = None;
            self.vm.note = None;
            self.vm.socket = None;
        }
        self.refresh_health();
        self.refresh_update_states();
    }

    pub fn focus_next(&mut self) {
        if self.screen == Screen::Dashboard {
            self.focus = match self.focus {
                Focus::Projects => Focus::Vms,
                Focus::Vms => Focus::Details,
                Focus::Details => Focus::Preview,
                _ => Focus::Projects,
            };
            return;
        }
        if self.screen == Screen::Vm {
            self.focus = match self.focus {
                Focus::Projects => Focus::Snapshots,
                Focus::Snapshots => Focus::Tools,
                Focus::Tools => Focus::Health,
                _ => Focus::Projects,
            };
            return;
        }
        self.focus = match self.focus {
            Focus::Projects | Focus::Vm => Focus::Snapshots,
            Focus::Snapshots => Focus::Health,
            Focus::Health => Focus::Git,
            _ => Focus::Vm,
        };
    }

    /// Move focus one pane/section backwards, mirroring [`Self::focus_next`].
    pub fn focus_prev(&mut self) {
        if self.screen == Screen::Dashboard {
            self.focus = match self.focus {
                Focus::Projects => Focus::Preview,
                Focus::Vms => Focus::Projects,
                Focus::Details => Focus::Vms,
                _ => Focus::Details,
            };
            return;
        }
        if self.screen == Screen::Vm {
            self.focus = match self.focus {
                Focus::Projects => Focus::Health,
                Focus::Snapshots => Focus::Projects,
                Focus::Tools => Focus::Snapshots,
                _ => Focus::Tools,
            };
            return;
        }
        self.focus = match self.focus {
            Focus::Snapshots => Focus::Vm,
            Focus::Health => Focus::Snapshots,
            Focus::Git => Focus::Health,
            _ => Focus::Git,
        };
    }

    pub fn select_next(&mut self, delta: isize) {
        match self.focus {
            Focus::Projects => {
                if self.screen == Screen::Vm {
                    if self.vm_members.is_empty() {
                        return;
                    }
                    let max = self.vm_members.len() - 1;
                    self.vm_member_selected = clamp_index(self.vm_member_selected, delta, max);
                    return;
                }
                if self.visible.is_empty() {
                    return;
                }
                let max = self.visible.len() - 1;
                self.selected = clamp_index(self.selected, delta, max);
                self.refresh_vm_filter();
            }
            Focus::Vms => {
                if self.screen == Screen::Dashboard && !self.vms.is_empty() {
                    let max = self.vms.len() - 1;
                    self.dashboard_vm_selected =
                        clamp_index(self.dashboard_vm_selected, delta, max);
                }
            }
            Focus::Vm | Focus::Tools | Focus::Details | Focus::Preview => {}
            Focus::Snapshots => {
                let (selected, len, screen) = if self.screen == Screen::Vm {
                    (
                        self.vm_snapshot_selected,
                        self.vm_snapshots.len(),
                        Screen::Vm,
                    )
                } else if self.screen == Screen::Project {
                    (
                        self.project_snapshot_selected,
                        self.project_snapshots.len(),
                        Screen::Project,
                    )
                } else {
                    (
                        self.selected_snapshot,
                        self.snapshots.len(),
                        Screen::Dashboard,
                    )
                };
                if len == 0 {
                    return;
                }
                let next = clamp_index(selected, delta, len - 1);
                match screen {
                    Screen::Vm => self.vm_snapshot_selected = next,
                    Screen::Project => self.project_snapshot_selected = next,
                    Screen::Dashboard => self.selected_snapshot = next,
                }
            }
            Focus::Health | Focus::Git => {}
        }
    }

    pub fn toast(&mut self, text: impl Into<String>, level: ToastLevel) {
        self.toast = Some(Toast::new(text, level));
    }

    /// Open a scrollable error modal so long diagnostics are never clipped.
    pub fn show_error(&mut self, title: impl Into<String>, message: impl Into<String>) {
        self.modal = Some(Modal::Error {
            title: title.into(),
            message: message.into(),
            scroll: 0,
        });
    }

    /// Queue a successfully mounted VM path for the event loop to open.
    pub fn queue_file_manager(
        &mut self,
        vm: String,
        mountpoint: std::path::PathBuf,
        target_path: std::path::PathBuf,
    ) {
        self.pending_file_manager = Some(PendingFileManager {
            vm,
            mountpoint,
            target_path,
        });
    }

    /// Take the mounted VM path waiting for the file manager, if any.
    pub fn take_pending_file_manager(&mut self) -> Option<PendingFileManager> {
        self.pending_file_manager.take()
    }

    /// Ask whether to restart `vm` so a new assignment takes effect.
    ///
    /// When another modal is already open the prompt would be lost, so the VM
    /// is only marked pending and the user is told how to apply it later.
    pub fn prompt_apply(&mut self, vm: &str) {
        if self.modal.is_some() {
            self.pending_apply.insert(vm.to_string());
            self.toast(
                format!("VM {vm} needs apply; run hegn vm apply {vm}"),
                ToastLevel::Warn,
            );
            return;
        }
        self.modal = Some(Modal::Confirm(ConfirmPrompt {
            title: "Restart VM?".into(),
            message: format!(
                "The project assignment changed. Applying restarts VM {vm} and ends its \
                 running sessions."
            ),
            confirm_label: "Apply now".into(),
            action: ConfirmAction::ApplyVm(vm.to_string()),
            scroll: 0,
        }));
    }

    /// True while `vm` still needs `hegn vm apply`.
    pub fn apply_pending(&self, vm: &str) -> bool {
        self.pending_apply.contains(vm)
    }

    /// Ask to install CLI completions on the first TUI launch in bash, zsh, or
    /// fish (unless completions are already present or the user already answered).
    pub fn prepare_completions_prompt(&mut self) {
        self.prepare_completions_prompt_for(
            hegn_completions::detect_shell(),
            hegn_completions::is_installed,
        );
    }

    pub(super) fn prepare_completions_prompt_for(
        &mut self,
        shell: Option<hegn_completions::CompletionShell>,
        is_installed: impl FnOnce(hegn_completions::CompletionShell) -> bool,
    ) {
        if self.store.state().completions_prompted {
            return;
        }
        let Some(shell) = shell else {
            return;
        };
        if is_installed(shell) {
            return;
        }
        if self.modal.is_none() {
            self.open_completions_prompt(shell);
        } else {
            self.pending_completions_prompt = Some(shell);
        }
    }

    pub(super) fn open_completions_prompt(&mut self, shell: hegn_completions::CompletionShell) {
        let target = hegn_completions::user_install_path(shell)
            .map(|path| hegn_shared::paths::contract_home(&path))
            .unwrap_or_else(|_| format!("user {} completion directory", shell.as_str()));
        self.modal = Some(Modal::Confirm(ConfirmPrompt {
            title: "Shell completions".into(),
            message: format!(
                "Detected shell: {}\nInstall CLI completions to:\n  {target}\n\n\
                 You can also run 'hegn completions' anytime.",
                shell.as_str(),
            ),
            confirm_label: format!("Install {} completions", shell.as_str()),
            action: ConfirmAction::InstallCompletions(shell),
            scroll: 0,
        }));
    }

    pub(super) fn flush_pending_completions_prompt(&mut self, effects: &[Effect]) {
        if self.modal.is_none()
            && !self.should_quit
            && effects.is_empty()
            && self.busy_jobs.is_empty()
            && let Some(shell) = self.pending_completions_prompt.take()
        {
            self.open_completions_prompt(shell);
        }
    }

    /// Record the latest image download progress shown in the notification.
    pub fn set_download_progress(&mut self, progress: hegn_images::DownloadProgress) {
        self.download = Some(progress);
    }

    /// Drop the download notification once the worker has reported back.
    pub fn clear_download_progress(&mut self) {
        self.download = None;
    }

    pub fn set_viewport(&mut self, cols: u16, rows: u16) {
        if self.viewport == (cols, rows) {
            return;
        }
        self.viewport = (cols, rows);
    }

    /// Mark the project scanner as active.
    pub fn start_project_scan(&mut self) {
        self.loading = true;
        self.loading_since = Some(Instant::now());
    }

    /// Mark the project scanner as finished.
    pub fn finish_project_scan(&mut self) {
        self.loading = false;
        self.loading_since = None;
    }

    /// Register an in-flight background job for the bottom-right wait indicator.
    pub fn start_busy(&mut self, label: impl Into<String>) -> u64 {
        self.push_busy(label, false)
    }

    /// Register an image download job, hidden once [`App::download`] reports bytes.
    pub fn start_busy_download(&mut self, label: impl Into<String>) -> u64 {
        self.push_busy(label, true)
    }

    fn push_busy(&mut self, label: impl Into<String>, is_download: bool) -> u64 {
        self.busy_sequence = self.busy_sequence.wrapping_add(1);
        let id = self.busy_sequence;
        self.busy_jobs.push(BusyJob {
            id,
            label: label.into(),
            started: Instant::now(),
            is_download,
        });
        id
    }

    /// Remove a completed or failed background job.
    ///
    /// A download worker normally clears its byte progress with a `Doctor`
    /// message before it exits. When it panics instead, only this path can
    /// drop the stale progress box; otherwise it would keep the UI redrawing
    /// forever.
    pub fn finish_busy(&mut self, id: u64) {
        let finished_download = self
            .busy_jobs
            .iter()
            .any(|job| job.id == id && job.is_download);
        self.busy_jobs.retain(|job| job.id != id);
        if finished_download && !self.busy_jobs.iter().any(|job| job.is_download) {
            self.download = None;
        }
    }

    /// Active wait / loading operations to render in the bottom-right corner.
    pub fn wait_indicators(&self) -> Vec<WaitIndicator> {
        let mut items = Vec::new();
        if let Some(ssh) = &self.ssh_attach_in_flight {
            items.push(WaitIndicator {
                label: format!("preparing SSH attach to {}", ssh.vm),
                started: Some(ssh.started),
            });
        }
        if self.vm.state == VmUiState::Starting {
            let label = self.vm.starting_label.clone().unwrap_or_else(|| {
                self.active_vm_name().map_or_else(
                    || "starting VM".to_string(),
                    |vm| format!("starting VM {vm}"),
                )
            });
            items.push(WaitIndicator {
                label,
                started: self.vm.starting_since,
            });
        }
        for job in self.busy_jobs.iter().rev() {
            if job.is_download && self.download.is_some() {
                continue;
            }
            items.push(WaitIndicator {
                label: job.label.clone(),
                started: Some(job.started),
            });
        }
        if let Some(form) = &self.clone_modal {
            let name = form.name.trim();
            let label = if name.is_empty() {
                "cloning repository".to_string()
            } else {
                format!("cloning {name}")
            };
            items.push(WaitIndicator {
                label,
                started: self.clone_started,
            });
        }
        if self.provision.is_none()
            && let Some(pending) = &self.pending_launch
        {
            items.push(WaitIndicator {
                label: format!("waiting to launch {} on {}", pending.spec.name, pending.vm),
                started: Some(pending.since),
            });
        }
        if self.loading {
            items.push(WaitIndicator {
                label: "scanning projects".to_string(),
                started: self.loading_since,
            });
        }
        items
    }

    /// Whether the open update modal is waiting on a background check or apply
    /// and therefore shows a live spinner.
    fn update_modal_animating(&self) -> bool {
        matches!(
            &self.modal,
            Some(Modal::Updates(state)) if state.checking || state.busy
        )
    }

    /// Whether the UI has an active spinner, download, provisioning progress,
    /// attached console, or toast that requires regular tick wakeups.
    pub fn needs_animation_tick(&self) -> bool {
        self.loading
            || self.download.is_some()
            || self.provision.is_some()
            || self.provision_running
            || self.vm.state == VmUiState::Starting
            || self.ssh_attach_in_flight.is_some()
            || self.session.is_some()
            || self.toast.is_some()
            || self.clone_modal.is_some()
            || self.pending_launch.is_some()
            || !self.busy_jobs.is_empty()
            || self.update_modal_animating()
    }

    /// Advance one tick. Returns `true` when visible state changed and the
    /// terminal should be redrawn.
    pub fn poll(&mut self) -> bool {
        self.tick = self.tick.wrapping_add(1);
        let mut changed = self.loading
            || self.download.is_some()
            || self.provision.is_some()
            || self.vm.state == VmUiState::Starting
            || self.ssh_attach_in_flight.is_some()
            || self.clone_modal.is_some()
            || self.pending_launch.is_some()
            || !self.busy_jobs.is_empty()
            || self.update_modal_animating();
        if self.tick.is_multiple_of(40) {
            self.refresh_vms();
            changed = true;
        }
        let mut closed = false;
        if let Some(session) = &mut self.session {
            let drained = session.drain();
            if !drained.is_empty() {
                changed = true;
                for bytes in drained {
                    self.terminal.push_bytes(&bytes);
                }
            }
            if session.is_exited() {
                closed = true;
            }
        }
        if closed && !self.session_closed_reported {
            self.session_closed_reported = true;
            // The guest shut down or the relay disappeared: drop the dead
            // console so the next attach boots or reconnects instead of
            // focusing a terminal that can never produce output again.
            self.session = None;
            self.attached_vm = None;
            self.vm.state = VmUiState::Stopped;
            self.vm.started_at = None;
            self.vm.note = None;
            self.vm.socket = None;
            self.terminal_focus = false;
            self.terminal_mode = TerminalMode::Normal;
            self.clear_provision();
            self.toast("session exited", ToastLevel::Info);
            changed = true;
        }
        if self
            .toast
            .as_ref()
            .is_some_and(|toast| toast.expired(Instant::now()))
        {
            self.toast = None;
            changed = true;
        }
        if self.modal.is_none()
            && !self.should_quit
            && self.busy_jobs.is_empty()
            && let Some(shell) = self.pending_completions_prompt.take()
        {
            self.open_completions_prompt(shell);
            changed = true;
        }
        changed
    }

    pub fn tick(&self) -> u64 {
        self.tick
    }

    /// Terminal window title. The project screen shows `project · vm` once a
    /// VM is assigned, matching the header.
    pub fn window_title(&self) -> String {
        match self.screen {
            Screen::Vm => match &self.vm_open {
                Some(vm) => format!("hegn — {vm}"),
                None => "hegn".to_string(),
            },
            Screen::Project => {
                let project = self.active_project();
                match (project, self.active_vm_name()) {
                    (Some(project), Some(vm)) => format!("hegn — {} · {vm}", project.name),
                    (Some(project), None) => format!("hegn — {}", project.name),
                    _ => "hegn".to_string(),
                }
            }
            Screen::Dashboard => "hegn".to_string(),
        }
    }

    pub fn project_section(&self) -> ProjectSection {
        ProjectSection::from_focus(self.focus)
    }

    pub fn vm_section(&self) -> VmSection {
        VmSection::from_focus(self.focus)
    }

    pub fn project_git(&self) -> Option<&GitSummary> {
        self.selected_project().map(|p| &p.git)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::test_support::*;

    #[test]
    fn starts_loading_with_no_projects() {
        let (_dir, app) = test_app();
        assert!(app.loading);
        assert!(app.visible.is_empty());
    }

    #[test]
    fn set_projects_applies_recency_and_filters() {
        let (_dir, mut app) = test_app();
        let mut a = fake_project("alpha");
        a.path = app.config.projects_root.join("alpha");
        let mut b = fake_project("hegn-tui");
        b.path = app.config.projects_root.join("hegn-tui");
        app.store.touch(&b.path).unwrap();
        app.set_projects(vec![a, b]);
        assert!(!app.loading);
        assert_eq!(app.visible.len(), 2);
        assert_eq!(app.selected_project().unwrap().name, "hegn-tui");

        app.query = "alpha".into();
        app.refresh_filter();
        assert_eq!(app.visible.len(), 1);
        assert_eq!(app.selected_project().unwrap().name, "alpha");
    }

    #[test]
    fn hidden_projects_stay_out_of_the_dashboard() {
        let (_dir, mut app) = test_app();
        let mut a = fake_project("alpha");
        a.path = app.config.projects_root.join("alpha");
        let mut b = fake_project("beta");
        b.path = app.config.projects_root.join("beta");
        app.store.set_project_hidden(&b.path, true).unwrap();
        app.set_projects(vec![a.clone(), b]);
        assert_eq!(app.visible.len(), 1);
        assert_eq!(app.selected_project().unwrap().name, "alpha");

        app.forget_project_locally(&a.path);
        assert!(app.projects.is_empty());
        assert!(app.visible.is_empty());
    }

    #[test]
    fn vm_list_is_scoped_to_the_selected_projects_vm() {
        let (_dir, mut app) = test_app();
        let demo = app.config.projects_root.join("demo");
        let other = app.config.projects_root.join("other");
        std::fs::create_dir_all(&demo).unwrap();
        std::fs::create_dir_all(&other).unwrap();

        let mut base = fake_vm(&app, "demo", demo.clone());
        base.project = demo.clone();
        let mut other_vm = fake_vm(&app, "other", other.clone());
        other_vm.project = other.clone();

        let demo_project = Project {
            name: "demo".into(),
            path: demo.clone(),
            git: GitSummary::default(),
            last_opened: None,
        };
        let other_project = Project {
            name: "other".into(),
            path: other.clone(),
            ..demo_project.clone()
        };
        app.set_projects(vec![demo_project, other_project]);
        app.vms = vec![base, other_vm];

        app.selected = app
            .visible
            .iter()
            .position(|&index| app.projects[index].path == demo)
            .unwrap();
        assign_fake_project(&mut app, &demo, "demo");
        app.refresh_vm_filter();
        assert_eq!(app.vm_visible.len(), 1);
        assert_eq!(app.selected_vm().unwrap().name, "demo");

        app.selected = app
            .visible
            .iter()
            .position(|&index| app.projects[index].path == other)
            .unwrap();
        assign_fake_project(&mut app, &other, "other");
        app.refresh_vm_filter();
        assert_eq!(app.vm_visible.len(), 1);
        assert_eq!(app.selected_vm().unwrap().name, "other");
    }

    #[test]
    fn vm_screen_selects_the_active_member_not_the_first_sorted_row() {
        let (_dir, mut app) = test_app();
        let disp = app.config.projects_root.join("disp");
        let hegn = app.config.projects_root.join("hegn-tui");
        std::fs::create_dir_all(&disp).unwrap();
        std::fs::create_dir_all(&hegn).unwrap();
        assign_fake_project(&mut app, &disp, "main");
        assign_fake_project(&mut app, &hegn, "main");
        app.vms = vec![fake_vm(&app, "main", hegn.clone())];
        app.set_projects(vec![
            Project {
                name: "disp".into(),
                path: disp.clone(),
                git: GitSummary::default(),
                last_opened: None,
            },
            Project {
                name: "hegn-tui".into(),
                path: hegn.clone(),
                git: GitSummary::default(),
                last_opened: None,
            },
        ]);

        app.selected = app
            .visible
            .iter()
            .position(|&index| app.projects[index].path == hegn)
            .unwrap();
        app.open_vm_screen("main".into());
        let selected = &app.vm_members[app.vm_member_selected];
        assert!(
            hegn_vm::same_project(&selected.path, &hegn),
            "selected {} instead of {}",
            selected.path.display(),
            hegn.display()
        );

        app.refresh_vm_members();
        let selected = &app.vm_members[app.vm_member_selected];
        assert!(
            hegn_vm::same_project(&selected.path, &hegn),
            "a refresh must preserve the selected member"
        );

        app.enter_project(disp.clone());
        assert_eq!(
            app.vm_members.len(),
            2,
            "entering a project must keep every VM member"
        );
        let selected = &app.vm_members[app.vm_member_selected];
        assert!(
            hegn_vm::same_project(&selected.path, &disp),
            "entering a project must select its member row"
        );

        app.refresh_vm_members();
        assert_eq!(
            app.vm_members.len(),
            2,
            "the periodic refresh must not clear members while a project is open"
        );
        let selected = &app.vm_members[app.vm_member_selected];
        assert!(
            hegn_vm::same_project(&selected.path, &disp),
            "the periodic refresh must keep the open project selected"
        );
    }

    #[test]
    fn filtering_clamps_the_selection_to_the_visible_rows() {
        let (_dir, mut app) = test_app();
        let projects = ["alpha", "beta", "gamma"]
            .into_iter()
            .map(|name| {
                let mut project = fake_project(name);
                project.path = app.config.projects_root.join(name);
                project
            })
            .collect();
        app.set_projects(projects);
        app.selected = 2;

        app.query = "alpha".into();
        app.refresh_filter();
        assert_eq!(app.visible.len(), 1);
        assert_eq!(app.selected, 0);
        assert_eq!(app.selected_project().unwrap().name, "alpha");

        app.query.clear();
        app.refresh_filter();
        assert_eq!(app.visible.len(), 3);
        app.select_next(10);
        assert_eq!(app.selected, 2, "selection never exceeds the list");
        app.select_next(-10);
        assert_eq!(app.selected, 0, "selection never goes below zero");
    }

    #[test]
    fn refreshing_vms_keeps_the_selection_by_name() {
        let (_dir, mut app) = test_app();
        let demo = app.config.projects_root.join("demo");
        std::fs::create_dir_all(&demo).unwrap();
        let mut base = fake_vm(&app, "demo", demo.clone());
        base.project = demo.clone();

        app.set_projects(vec![Project {
            name: "demo".into(),
            path: demo.clone(),
            git: GitSummary::default(),
            last_opened: None,
        }]);
        app.vms = vec![base];
        assign_fake_project(&mut app, &demo, "demo");
        app.refresh_vm_filter();
        assert_eq!(app.selected_vm().unwrap().name, "demo");

        app.vms.reverse();
        app.refresh_vm_filter_named(Some("demo".into()));
        assert_eq!(app.selected_vm().unwrap().name, "demo");
    }

    #[test]
    fn readding_a_hidden_project_makes_it_visible_again() {
        let (_dir, mut app) = test_app();
        let mut project = fake_project("hidden");
        project.path = app.config.projects_root.join("hidden");
        app.store.set_project_hidden(&project.path, true).unwrap();
        app.set_projects(vec![project.clone()]);
        assert!(app.visible.is_empty());
        assert!(app.store.is_hidden(&project.path));

        app.add_project(project.clone());

        assert!(!app.store.is_hidden(&project.path));
        assert_eq!(app.visible.len(), 1);
        assert_eq!(app.selected_project().unwrap().name, "hidden");
    }

    fn pending_launch(since: Instant, provision_seen: bool, ready: bool) -> PendingLaunch {
        PendingLaunch {
            spec: hegn_agent::launch::LaunchSpec {
                name: "opencode".into(),
                command: "opencode".into(),
                integration: hegn_config::launch::Integration::External,
                bar: true,
            },
            vm: "demo".into(),
            project: PathBuf::from("/projects/demo"),
            since,
            provision_seen,
            ready,
        }
    }

    #[test]
    fn due_launch_waits_for_the_ready_marker_or_the_grace_period() {
        let (_dir, mut app) = test_app();
        // Without cloud-init, a prompt should appear within seconds.
        app.config.cloud_init = false;
        app.pending_launch = Some(pending_launch(
            Instant::now() - std::time::Duration::from_secs(10),
            false,
            false,
        ));
        let (spec, vm, _project) = app.take_due_launch().expect("grace elapsed");
        assert_eq!(spec.command, "opencode");
        assert_eq!(vm, "demo");
        assert!(app.pending_launch.is_none(), "a release is consumed once");

        // A cloud image must not race cloud-init/provisioning.
        app.config.cloud_init = true;
        app.pending_launch = Some(pending_launch(
            Instant::now() - std::time::Duration::from_secs(10),
            false,
            false,
        ));
        assert!(app.take_due_launch().is_none());
        assert!(app.pending_launch.is_some());

        // An explicit ready marker releases immediately.
        if let Some(pending) = app.pending_launch.as_mut() {
            pending.ready = true;
        }
        assert!(app.take_due_launch().is_some());
    }

    #[test]
    fn provisioning_in_progress_never_releases_on_a_timeout() {
        let (_dir, mut app) = test_app();
        app.config.cloud_init = false;
        app.pending_launch = Some(pending_launch(
            Instant::now() - std::time::Duration::from_secs(3600),
            true,
            false,
        ));
        assert!(
            app.take_due_launch().is_none(),
            "the installer must finish before an agent starts"
        );
        assert!(app.pending_launch.is_some());
    }

    #[test]
    fn poll_reports_a_closed_session_once() {
        let (_dir, mut app) = test_app();
        let log = ConsoleLog::default();
        app.attach_console(log.console("/projects/demo"));
        log.push_output(b"hello\nworld\n");
        log.set_exited(true);

        app.poll();
        assert_eq!(app.vm.state, VmUiState::Stopped);
        assert!(
            app.session.is_none(),
            "a closed console must be dropped so the next attach starts a VM"
        );
        assert!(app.attached_vm.is_none());
        assert!(!app.terminal_focus);
        assert!(app.terminal.len() >= 2);
        assert!(
            app.toast
                .as_ref()
                .is_some_and(|toast| toast.text.contains("session exited"))
        );

        app.toast = None;
        app.poll();
        assert!(
            app.toast.is_none(),
            "a closed session is reported only once"
        );
    }

    #[test]
    fn refresh_does_not_clear_the_starting_state() {
        let (_dir, mut app) = test_app();
        app.vm.state = VmUiState::Starting;
        app.refresh_vms();
        assert_eq!(app.vm.state, VmUiState::Starting);
    }

    #[test]
    fn active_vm_summary_does_not_fall_back_to_an_arbitrary_vm() {
        let (_dir, mut app) = test_app();
        let one = app.config.projects_root.join("one");
        let two = app.config.projects_root.join("two");
        app.vms = vec![fake_vm(&app, "one", one), fake_vm(&app, "two", two)];

        assert!(
            app.active_vm_summary().is_none(),
            "a dashboard list selection is not an unambiguous target"
        );

        app.attached_vm = Some("two".into());
        assert_eq!(app.active_vm_summary().unwrap().name, "two");

        app.attached_vm = None;
        app.screen = Screen::Vm;
        app.vm_open = Some("one".into());
        assert_eq!(app.active_vm_summary().unwrap().name, "one");

        app.screen = Screen::Project;
        let project = app.config.projects_root.join("demo");
        std::fs::create_dir_all(&project).unwrap();
        assign_fake_project(&mut app, &project, "two");
        app.open_project = Some(project);
        assert_eq!(
            app.active_vm_summary().unwrap().name,
            "two",
            "the project screen's assigned VM is an unambiguous target"
        );
    }

    #[test]
    fn cached_guest_paths_do_not_read_disk_on_lookup() {
        let (_dir, mut app) = test_app();
        let project = app.config.projects_root.join("demo");
        std::fs::create_dir_all(&project).unwrap();
        let canonical = project.canonicalize().unwrap();
        hegn_config::vm::VmStore::new(&app.config)
            .save(&hegn_config::vm::VmConfig::from_config(
                &app.config,
                "rust",
                None,
            ))
            .unwrap();
        assign_fake_project(&mut app, &project, "rust");
        app.guest_paths.clear();

        assert!(
            app.project_guest_path(&canonical).is_none(),
            "the render-path lookup is cache-only"
        );

        app.refresh_guest_paths();
        let cached = app
            .project_guest_path(&canonical)
            .expect("refresh resolves the guest path");

        std::fs::remove_file(app.config.vms_dir.join("rust/vm.toml")).unwrap();
        assert_eq!(
            app.project_guest_path(&canonical).as_deref(),
            Some(cached.as_str()),
            "lookups keep using the cache after the VM config disappears"
        );
    }

    #[test]
    fn vm_status_reflects_config() {
        let (_dir, app) = test_app();
        assert_eq!(app.vm.state, VmUiState::Stopped);
        assert_eq!(app.vm.backend, "cloud-hypervisor");
        assert_eq!(app.vm.vcpus, app.config.vcpus);
    }

    #[cfg(unix)]
    #[test]
    fn active_project_resolves_symlink_alias_and_canonical_path() {
        let AliasFixture {
            dir: _dir,
            mut app,
            alias,
            canonical,
        } = symlink_alias_app();

        app.open_project = Some(alias.clone());
        let project = app.active_project().expect("alias entry resolves");
        assert_eq!(project.name, "display-tui");
        assert_eq!(project.path, alias);

        app.open_project = Some(canonical.clone());
        let project = app
            .active_project()
            .expect("canonical registry path resolves through the picker alias");
        assert_eq!(project.name, "display-tui");
        assert_eq!(project.path, alias);
        assert_eq!(app.project_alias(&canonical), Some("display-tui"));
        assert_eq!(app.project_vm_name(&alias), Some("main"));
    }

    #[cfg(unix)]
    #[test]
    fn project_lookups_hit_exact_canonical_and_picker_alias_paths() {
        let AliasFixture {
            dir: _dir,
            mut app,
            alias,
            canonical,
        } = symlink_alias_app();
        // Production rebuilds both indexes after discovery replaces `projects`.
        app.rebuild_project_entry_index();
        app.rebuild_project_alias_index();

        let entry = app
            .project_entry(&canonical)
            .expect("the registry entry is indexed by its canonical path");
        assert_eq!(entry.name, "disp");
        assert_eq!(entry.vm.as_deref(), Some("main"));

        let entry = app
            .project_entry(&alias)
            .expect("the picker symlink resolves to the registry entry");
        assert_eq!(entry.name, "disp");
        assert_eq!(app.project_alias(&canonical), Some("display-tui"));
        assert_eq!(app.project_alias(&alias), Some("display-tui"));
        assert_eq!(app.project_vm_name(&alias), Some("main"));
    }

    #[test]
    fn stale_entry_index_falls_back_to_the_exact_path() {
        let (_dir, mut app) = test_app();
        let alpha = app.config.projects_root.join("alpha");
        let beta = app.config.projects_root.join("beta");
        std::fs::create_dir_all(&alpha).unwrap();
        std::fs::create_dir_all(&beta).unwrap();
        assign_fake_project(&mut app, &alpha, "main");
        assign_fake_project(&mut app, &beta, "main");
        assert_eq!(app.project_entries.len(), 2);

        // Reorder the entries without rebuilding the index: every slot now
        // holds the other project.
        app.project_entries.swap(0, 1);

        let entry = app
            .project_entry(&alpha)
            .expect("alpha is still registered");
        assert_eq!(entry.name, "alpha");
        let entry = app.project_entry(&beta).expect("beta is still registered");
        assert_eq!(entry.name, "beta");
    }

    #[test]
    fn stale_entry_index_returns_none_when_the_project_is_gone() {
        let (_dir, mut app) = test_app();
        let alpha = app.config.projects_root.join("alpha");
        let beta = app.config.projects_root.join("beta");
        std::fs::create_dir_all(&alpha).unwrap();
        std::fs::create_dir_all(&beta).unwrap();
        assign_fake_project(&mut app, &alpha, "main");
        assign_fake_project(&mut app, &beta, "main");

        // Remove alpha behind the index's back, leaving beta in alpha's slot.
        let position = app
            .project_entries
            .iter()
            .position(|entry| hegn_vm::same_project(&entry.path, &alpha))
            .expect("alpha is registered");
        app.project_entries.swap(0, position);
        app.project_entries.remove(0);

        assert!(
            app.project_entry(&alpha).is_none(),
            "a stale slot must not resolve to a different project"
        );
        assert_eq!(
            app.project_entry(&beta).map(|entry| entry.name.as_str()),
            Some("beta")
        );
    }

    #[test]
    fn stale_alias_index_falls_back_to_the_exact_path() {
        let (_dir, mut app) = test_app();
        let mut alpha = fake_project("alpha");
        alpha.path = PathBuf::from("/projects/alpha");
        let mut beta = fake_project("beta");
        beta.path = PathBuf::from("/projects/beta");
        app.projects = vec![alpha, beta];
        app.rebuild_project_alias_index();

        // Reorder the picker list without rebuilding: the old slots now hold
        // the other project.
        app.projects.swap(0, 1);

        assert_eq!(
            app.project_alias(Path::new("/projects/alpha")),
            Some("alpha")
        );
        assert_eq!(app.project_alias(Path::new("/projects/beta")), Some("beta"));
    }

    #[test]
    fn window_title_shows_project_and_vm_once_assigned() {
        let (_dir, mut app) = test_app();
        assert_eq!(app.window_title(), "hegn");
        let project = app.config.projects_root.join("demo");
        std::fs::create_dir_all(&project).unwrap();
        app.vms = vec![fake_vm(&app, "rust", project.clone())];
        assign_fake_project(&mut app, &project, "rust");
        app.projects = vec![Project {
            name: "demo".into(),
            path: project.clone(),
            git: GitSummary::default(),
            last_opened: None,
        }];
        app.visible = vec![0];
        app.selected = 0;
        app.screen = Screen::Project;
        app.open_project = Some(project);
        assert_eq!(app.window_title(), "hegn — demo · rust");
    }

    #[test]
    fn registry_only_outside_projects_appear_with_vm_badge_and_open() {
        let (_dir, mut app) = test_app();
        let outside = app
            .config
            .projects_root
            .parent()
            .unwrap()
            .join("code/parser");
        std::fs::create_dir_all(&outside).unwrap();
        let canonical = outside.canonicalize().unwrap();
        let mut registry = ProjectRegistry::load(&app.config.state_dir).unwrap();
        registry
            .upsert(ProjectEntry {
                name: "parser".into(),
                path: canonical.clone(),
                vm: None,
                read_only: false,
                kind: ProjectKind::External,
                parent: None,
                managed: false,
                hidden: false,
                created_at: chrono::Utc::now(),
            })
            .unwrap();
        registry.assign("parser", "rust", false).unwrap();
        app.vms = vec![fake_vm(&app, "rust", canonical.clone())];

        app.set_projects(Vec::new());

        let index = app
            .projects
            .iter()
            .position(|project| project.name == "parser")
            .expect("outside registry project is merged into the picker");
        assert_eq!(app.project_vm_badge(&app.projects[index].path), "⬢ rust");
        app.selected = app
            .visible
            .iter()
            .position(|&visible| visible == index)
            .expect("merged project is visible");
        app.open_project();
        assert_eq!(app.screen, Screen::Project);
        assert_eq!(app.open_project.as_deref(), Some(canonical.as_path()));
    }

    #[test]
    fn vm_badges_and_preview_fields_resolve_registry_assignments() {
        let (_dir, mut app) = test_app();
        let demo = app.config.projects_root.join("demo");
        std::fs::create_dir_all(&demo).unwrap();
        let mut summary = fake_vm(&app, "rust", demo.clone());
        summary.members = 2;
        summary.harness = Some(hegn_config::Harness::Opencode);
        summary.state = "running".into();
        app.vms = vec![summary];
        assign_fake_project(&mut app, &demo, "rust");

        assert_eq!(app.project_vm_name(&demo), Some("rust"));
        assert_eq!(app.project_vm_badge(&demo), "⬢ rust · 2p");
        assert_eq!(
            app.project_vm_badge(&app.config.projects_root.join("other")),
            "unassigned"
        );
        assert!(app.project_guest_path(&demo).is_some());
    }

    #[test]
    fn wait_indicators_and_animation_ticks_track_all_in_flight_work() {
        let (_dir, mut app) = test_app();
        // Initial startup scan is active.
        assert!(app.needs_animation_tick());
        assert!(
            app.wait_indicators()
                .iter()
                .any(|item| item.label == "scanning projects")
        );

        app.finish_project_scan();
        assert!(!app.needs_animation_tick());
        assert!(app.wait_indicators().is_empty());

        let job = app.start_busy("restarting VM rust");
        assert!(app.needs_animation_tick());
        assert!(app.poll());
        assert_eq!(
            app.wait_indicators()
                .iter()
                .map(|item| item.label.as_str())
                .collect::<Vec<_>>(),
            vec!["restarting VM rust"]
        );

        let dl_job = app.start_busy_download("downloading VM images");
        assert_eq!(app.wait_indicators().len(), 2);
        app.set_download_progress(hegn_images::DownloadProgress {
            asset: "kernel",
            received: 512,
            total: Some(1024),
        });
        assert_eq!(
            app.wait_indicators().len(),
            1,
            "byte-level download progress hides the generic download wait box"
        );
        app.clear_download_progress();
        app.finish_busy(dl_job);
        app.finish_busy(job);
        assert!(app.wait_indicators().is_empty());
        assert!(!app.needs_animation_tick());

        app.queue_auto_launch(
            "rust",
            Some(Harness::Opencode),
            Path::new("/missing/demo"),
            true,
        );
        app.config.launch.auto_start = true;
        app.config.launch.default = Some("opencode".into());
        app.queue_auto_launch(
            "rust",
            Some(Harness::Opencode),
            Path::new("/missing/demo"),
            true,
        );
        assert!(app.needs_animation_tick());
        assert!(
            app.wait_indicators()
                .iter()
                .any(|item| item.label.contains("waiting to launch"))
        );
        let plan = hegn_agent::provision::ProvisionPlan::new(Some(Harness::Opencode), &[]).unwrap();
        app.set_provision_progress(hegn_agent::provision::ProvisionProgress::new(&plan));
        assert!(
            !app.wait_indicators()
                .iter()
                .any(|item| item.label.contains("waiting to launch")),
            "provisioning bar supersedes the generic launch wait box"
        );
    }

    #[test]
    fn finish_busy_clears_download_progress_left_by_a_panicking_worker() {
        let (_dir, mut app) = test_app();
        app.finish_project_scan();
        let download = app.start_busy_download("downloading VM images");
        let other = app.start_busy("restoring snap-1");
        app.set_download_progress(hegn_images::DownloadProgress {
            asset: "kernel",
            received: 512,
            total: Some(1024),
        });

        app.finish_busy(other);
        assert!(
            app.download.is_some(),
            "finishing an unrelated job must not clear byte progress"
        );

        // Simulate a download worker that panicked after emitting progress:
        // no Doctor message arrives, so finish_busy owns the cleanup.
        app.finish_busy(download);
        assert!(app.download.is_none());
        assert!(app.wait_indicators().is_empty());
        assert!(!app.needs_animation_tick());
    }

    #[test]
    fn completions_prompt_runs_once_for_supported_shells_and_defers_behind_doctor() {
        let (_dir, mut app) = test_app();

        // Unsupported shell: no prompt.
        app.prepare_completions_prompt_for(None, |_| false);
        assert!(app.modal.is_none());

        // Already installed: no prompt.
        app.prepare_completions_prompt_for(Some(hegn_completions::CompletionShell::Zsh), |_| true);
        assert!(app.modal.is_none());

        // Doctor modal open on first start: defer prompt until it closes.
        app.modal = Some(Modal::Help(HelpState::default()));
        app.prepare_completions_prompt_for(Some(hegn_completions::CompletionShell::Fish), |_| {
            false
        });
        assert!(matches!(app.modal, Some(Modal::Help(_))));
        assert_eq!(
            app.pending_completions_prompt,
            Some(hegn_completions::CompletionShell::Fish)
        );

        app.handle_key(key(KeyCode::Esc));
        match &app.modal {
            Some(Modal::Confirm(prompt)) => assert!(matches!(
                prompt.action,
                ConfirmAction::InstallCompletions(hegn_completions::CompletionShell::Fish)
            )),
            other => panic!("expected completions confirm modal, got {other:?}"),
        }

        // Accepting persists completions_prompted and emits the install effect.
        let effects = app.handle_key(key(KeyCode::Char('y')));
        assert!(matches!(
            effects.as_slice(),
            [Effect::InstallCompletions(
                hegn_completions::CompletionShell::Fish
            )]
        ));
        assert!(app.store.state().completions_prompted);

        // Subsequent startups do not prompt again.
        app.prepare_completions_prompt_for(Some(hegn_completions::CompletionShell::Fish), |_| {
            false
        });
        assert!(app.modal.is_none());
    }

    #[test]
    fn update_modal_check_and_apply_keep_animation_ticks_alive() {
        let (_dir, mut app) = test_app();
        app.finish_project_scan();
        assert!(!app.needs_animation_tick());

        let mut modal = UpdateModalState::from_state(
            "demo",
            &hegn_agent::update::UpdateState::default(),
            false,
        );
        modal.checking = true;
        modal.loaded = false;
        app.modal = Some(Modal::Updates(modal));
        assert!(app.needs_animation_tick());
        assert!(app.poll());

        if let Some(Modal::Updates(modal)) = app.modal.as_mut() {
            modal.checking = false;
            modal.loaded = true;
            modal.busy = true;
        }
        assert!(app.needs_animation_tick(), "busy apply animates too");
        assert!(app.poll());

        if let Some(Modal::Updates(modal)) = app.modal.as_mut() {
            modal.busy = false;
        }
        assert!(!app.needs_animation_tick());
    }
}
