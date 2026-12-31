//! Multi-VM registry and project-selector resolution.
//!
//! Each VM owns its `vm.toml`, runtime directory and workspaces; membership
//! lives in the private [`ProjectRegistry`]. This module is the small
//! convenience layer the CLI and TUI use to list, resolve, create (transitional
//! solo VMs) and delete VMs.

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use chrono::{DateTime, Utc};

use crate::manager::{StopOptions, VmManager, backup, update_state};
use hegn_config::vm::{VmConfig, VmStore};
use hegn_config::{Config, Harness, Shell};
use hegn_network as network;
use hegn_project::{ProjectEntry, ProjectKind, ProjectRegistry};
use hegn_session::ssh::SshIdentity;

use super::manager::process_matches;

/// A VM entry shown in the CLI and TUI.
///
/// `project` and `workspace` are transitional single-project views of the VM's
/// primary member; Phase 6 replaces them with the full membership list.
#[derive(Debug, Clone, serde::Serialize)]
pub struct VmSummary {
    pub name: String,
    #[serde(serialize_with = "hegn_config::harness_serde::serialize")]
    pub harness: Option<Harness>,
    pub shell: Shell,
    /// Picker name of the primary project, if one is assigned.
    pub primary: Option<String>,
    /// Number of separately exported projects.
    pub members: usize,
    /// Primary (or first) exported project path; empty when the VM is empty.
    pub project: PathBuf,
    /// Transitional alias of `project`.
    pub workspace: PathBuf,
    pub state: String,
    pub vm_pid: Option<u32>,
    pub serial_log: Option<PathBuf>,
    pub config_path: PathBuf,
    pub vcpus: u8,
    pub memory_mib: u32,
    pub created_at: DateTime<Utc>,
    pub error: Option<String>,
}

/// Result of deleting a VM directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeleteOutcome {
    pub removed: bool,
    /// Workspace root kept on disk when files were not deleted.
    pub kept_workspace: Option<PathBuf>,
}

/// Delete a VM's private rootfs so the next start copies a fresh base image.
///
/// Only the per-VM copy below `vms_dir/<name>` is eligible. An explicit
/// `rootfs_image` is shared state and is always refused. The file must be a
/// regular, non-symlinked `rootfs.<format>` directly inside the VM directory;
/// workspaces and every other VM file are left untouched.
///
/// The private SSH identity is reset together with the rootfs: the rebuilt
/// guest no longer knows the old client key, so the next start generates a
/// fresh keypair and an empty `known_hosts`. Missing identity files are fine.
///
/// Update backups, persisted update state, base-image provenance and shell
/// dotfile state are removed as well so the rebuilt guest starts with a fresh
/// update, provenance and shell-dotfile baseline. Directories at those state
/// paths are refused, never deleted.
pub fn remove_private_rootfs(config: &Config, vm: &VmConfig) -> Result<Option<PathBuf>> {
    if let Some(image) = &vm.rootfs_image {
        bail!(
            "VM '{}' uses the explicit rootfs_image {}; rebuild only manages a private copy",
            vm.name,
            image.display()
        );
    }
    let dir = vm.dir(&config.vms_dir);
    match fs::symlink_metadata(&dir) {
        Ok(metadata) if metadata.file_type().is_symlink() => {
            bail!("refusing symlinked VM directory {}", dir.display());
        }
        Ok(metadata) if !metadata.is_dir() => {
            bail!("VM path {} is not a directory", dir.display());
        }
        Ok(_) => {}
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(err) => {
            return Err(err).with_context(|| format!("failed to inspect {}", dir.display()));
        }
    }

    let dest = vm.rootfs_path(config);
    if dest.parent() != Some(dir.as_path()) {
        bail!(
            "refusing to delete rootfs {}: expected it directly inside {}",
            dest.display(),
            dir.display()
        );
    }
    let expected = format!("rootfs.{}", config.rootfs_format.as_str());
    if dest.file_name().and_then(|name| name.to_str()) != Some(expected.as_str()) {
        bail!(
            "refusing to delete rootfs {}: expected the private file name {expected}",
            dest.display()
        );
    }

    let rootfs_exists = match fs::symlink_metadata(&dest) {
        Ok(metadata) if metadata.file_type().is_symlink() => {
            bail!("refusing to delete symlinked rootfs {}", dest.display());
        }
        Ok(metadata) if !metadata.is_file() => {
            bail!("rootfs {} is not a regular file", dest.display());
        }
        Ok(_) => true,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => false,
        Err(err) => {
            return Err(err).with_context(|| format!("failed to inspect {}", dest.display()));
        }
    };
    // The rebuilt guest starts fresh. Cleanup that can fail runs before any
    // destructive step, starting with the shell-dotfile state (which refuses
    // directories), so a refusal leaves backups, update state, provenance,
    // identity and rootfs intact for a later retry.
    hegn_agent::shell_dotfiles::reset_state(config, vm)
        .with_context(|| format!("failed to remove shell dotfile state of VM '{}'", vm.name))?;
    backup::remove_all(config, vm)
        .with_context(|| format!("failed to remove update backups of VM '{}'", vm.name))?;
    remove_state_file(&update_state::path(config, vm), "update state")?;
    remove_state_file(
        &hegn_images::provenance::path(config, vm),
        "base-image provenance",
    )?;
    if !rootfs_exists {
        return Ok(None);
    }
    // Reset the identity before the rootfs so a failure leaves both intact and
    // a later rebuild can retry instead of keeping a stale key.
    SshIdentity::new(&config.vms_dir, &vm.name)
        .remove_all()
        .with_context(|| format!("failed to delete the SSH identity of VM '{}'", vm.name))?;
    fs::remove_file(&dest)
        .with_context(|| format!("failed to delete rootfs {}", dest.display()))?;
    Ok(Some(dest))
}

/// Remove one optional state file, refusing to touch directories.
fn remove_state_file(path: &Path, label: &str) -> Result<()> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_dir() && !metadata.file_type().is_symlink() => {
            bail!(
                "refusing to delete {label} directory {}; expected a regular file",
                path.display()
            );
        }
        Ok(_) => fs::remove_file(path)
            .with_context(|| format!("failed to delete {label} {}", path.display())),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(err).with_context(|| format!("failed to inspect {}", path.display())),
    }
}

/// Multi-VM registry; the global [`Config`] supplies machine-wide settings.
#[derive(Debug, Clone)]
pub struct VmRegistry {
    config: Config,
    store: VmStore,
}

impl VmRegistry {
    pub fn new(config: Config) -> Self {
        let store = VmStore::new(&config);
        Self { config, store }
    }

    pub fn config(&self) -> &Config {
        &self.config
    }

    pub fn store(&self) -> &VmStore {
        &self.store
    }

    pub fn list(&self) -> Result<Vec<VmConfig>> {
        self.store.list()
    }

    pub fn manager(&self, vm: VmConfig) -> Result<VmManager> {
        VmManager::new(self.config.clone(), vm)
    }

    pub fn manager_by_name(&self, name: &str) -> Result<VmManager> {
        self.manager(self.store.load(name)?)
    }

    /// Resolve a VM by its name, or a project by picker name or path.
    pub fn resolve(&self, selector: &str) -> Result<VmConfig> {
        if let Ok(vm) = self.store.load(selector) {
            return Ok(vm);
        }
        let registry = ProjectRegistry::load(&self.config.state_dir)?;
        if let Some(entry) = registry.get(selector) {
            return self.vm_for_entry(entry);
        }
        let direct = PathBuf::from(selector);
        let candidate = if direct.is_dir() {
            direct.canonicalize().unwrap_or(direct)
        } else {
            self.config.projects_root.join(selector)
        };
        if let Some(entry) = registry.find_by_path(&candidate) {
            return self.vm_for_entry(entry);
        }
        bail!(
            "no VM named '{selector}' and no project at {} or {}",
            PathBuf::from(selector).display(),
            self.config.projects_root.join(selector).display()
        )
    }

    fn vm_for_entry(&self, entry: &ProjectEntry) -> Result<VmConfig> {
        let Some(vm) = entry.vm.as_deref() else {
            bail!(
                "project '{}' is not assigned to a VM; run `hegn project assign {} --vm <name>`",
                entry.name,
                entry.name
            );
        };
        self.store
            .load(vm)
            .with_context(|| format!("project '{}' names unknown VM '{vm}'", entry.name))
    }

    /// Return the VM for a project, creating a solo VM named after the project
    /// when the project is unassigned.
    ///
    /// This is the transitional bridge for the current `create`/`import`/`open`
    /// flows. Phase 5/6 make the VM choice explicit.
    pub fn ensure_for_project(&self, project: &Path, harness: Option<Harness>) -> Result<VmConfig> {
        let project_path = project
            .canonicalize()
            .with_context(|| format!("project {} does not exist", project.display()))?;
        if !project_path.is_dir() {
            bail!("{} is not a directory", project_path.display());
        }
        let mut registry = ProjectRegistry::load(&self.config.state_dir)?;
        if let Some(entry) = registry.find_by_path(&project_path) {
            if entry.kind == ProjectKind::Worktree {
                bail!(
                    "project '{}' is a worktree and inherits its parent's VM; open the parent \
                     instead",
                    entry.name
                );
            }
            if let Some(vm) = entry.vm.clone() {
                return self.store.load(&vm);
            }
            let name = entry.name.clone();
            let vm = self.create_solo_vm(&name, harness)?;
            registry.assign(&name, &vm.name, false)?;
            return Ok(vm);
        }

        let name = self.unique_project_name(&registry, &project_path);
        registry.upsert(ProjectEntry {
            name: name.clone(),
            path: project_path,
            vm: None,
            read_only: false,
            kind: ProjectKind::External,
            parent: None,
            managed: false,
            hidden: false,
            created_at: Utc::now(),
        })?;
        let vm = self.create_solo_vm(&name, harness)?;
        registry.assign(&name, &vm.name, false)?;
        Ok(vm)
    }

    fn create_solo_vm(&self, project_name: &str, harness: Option<Harness>) -> Result<VmConfig> {
        let vm_name = self.unique_name(project_name)?;
        let mut vm = VmConfig::from_config(&self.config, &vm_name, harness);
        vm.primary = Some(project_name.to_string());
        self.store.save(&vm)?;
        Ok(vm)
    }

    fn unique_project_name(&self, registry: &ProjectRegistry, project: &Path) -> String {
        let raw = project
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .filter(|name| !name.trim().is_empty())
            .unwrap_or_else(|| "project".to_string());
        let base = match hegn_config::validate::validate_project_name(&raw) {
            Ok(name) => name.trim().to_string(),
            Err(_) => {
                let slug = crate::manager::slugify(&raw);
                if slug.is_empty() {
                    "project".into()
                } else {
                    slug
                }
            }
        };
        let mut candidate = base.clone();
        let mut suffix = 2;
        while registry
            .get(&candidate)
            .is_some_and(|entry| entry.path != project)
        {
            candidate = format!("{base}-{suffix}");
            suffix += 1;
        }
        candidate
    }

    /// Find a free VM name starting at `base`.
    pub fn unique_name(&self, base: &str) -> Result<String> {
        let base = hegn_session::logs::sanitize_segment(&crate::manager::slugify(base), 48);
        let mut candidate = base.clone();
        for suffix in 1..1000 {
            if !self.store.dir(&candidate)?.exists() {
                return Ok(candidate);
            }
            candidate = format!("{base}-{suffix}");
        }
        bail!("could not allocate a free VM name for '{base}'")
    }

    pub fn summaries(&self) -> Result<Vec<VmSummary>> {
        let registry = ProjectRegistry::load(&self.config.state_dir)?;
        let default_vm_bin = self.config.vm_binary();
        let summaries = self
            .store
            .list()?
            .into_iter()
            .map(|vm| self.summary_with(&registry, &default_vm_bin, vm))
            .collect();
        Ok(summaries)
    }

    pub fn summary(&self, vm: VmConfig) -> VmSummary {
        let default_vm_bin = self.config.vm_binary();
        match ProjectRegistry::load(&self.config.state_dir) {
            Ok(registry) => self.summary_with(&registry, &default_vm_bin, vm),
            Err(_) => self.summary_with_empty_registry(&default_vm_bin, vm),
        }
    }

    fn summary_with_empty_registry(&self, default_vm_bin: &Path, vm: VmConfig) -> VmSummary {
        self.summary_fields(&vm, default_vm_bin, None, None, 0, None)
    }

    fn summary_with(
        &self,
        registry: &ProjectRegistry,
        default_vm_bin: &Path,
        vm: VmConfig,
    ) -> VmSummary {
        let paths = super::manager::VmPaths::from_vm(&self.config, &vm);
        let session: Option<super::manager::SessionRecord> =
            hegn_shared::fs::read_to_string_bounded(&paths.session, 1024 * 1024)
                .ok()
                .and_then(|raw| serde_json::from_str(&raw).ok());
        let membership = super::manager::MembershipManifest::load(&paths.membership).ok();
        let (members, project) = if let Some(manifest) = &membership {
            let project = manifest
                .members
                .iter()
                .find(|member| member.name == manifest.primary)
                .or_else(|| manifest.members.first())
                .map(|member| member.path.clone())
                .unwrap_or_default();
            (manifest.members.len(), project)
        } else {
            let exported = registry.exported_members(&vm.name);
            let project = exported
                .iter()
                .find(|entry| vm.primary.as_deref() == Some(entry.name.as_str()))
                .or_else(|| exported.first())
                .map(|entry| entry.path.clone())
                .unwrap_or_default();
            (exported.len(), project)
        };
        self.summary_fields(&vm, default_vm_bin, session, Some(project), members, None)
    }

    fn summary_fields(
        &self,
        vm: &VmConfig,
        default_vm_bin: &Path,
        session: Option<super::manager::SessionRecord>,
        project: Option<PathBuf>,
        members: usize,
        _error: Option<String>,
    ) -> VmSummary {
        let vm_pid = session.as_ref().map(|session| session.vm_pid);
        let binary = session
            .as_ref()
            .and_then(|session| session.vm_binary.as_deref())
            .filter(|path| {
                path.is_absolute()
                    && path.file_name().and_then(|n| n.to_str()).is_some_and(|n| {
                        n == "cloud-hypervisor"
                            || n == hegn_config::CLOUD_HYPERVISOR_STATIC
                            || *path == default_vm_bin
                    })
            })
            .unwrap_or(default_vm_bin);
        let alive = vm_pid.is_some_and(|pid| process_matches(pid, binary));
        let suspended =
            !alive && super::manager::suspended::read_optional(&self.config, vm).is_some();
        let project = project.unwrap_or_default();
        VmSummary {
            name: vm.name.clone(),
            harness: vm.harness,
            shell: vm.shell,
            primary: vm.primary.clone(),
            members,
            project: project.clone(),
            workspace: project,
            state: if alive {
                "running"
            } else if suspended {
                "suspended"
            } else {
                "stopped"
            }
            .to_string(),
            vm_pid: vm_pid.filter(|_| alive),
            serial_log: session.and_then(|session| session.serial_log),
            config_path: self
                .store
                .config_path(&vm.name)
                .unwrap_or_else(|_| vm.dir(&self.config.vms_dir).join("vm.toml")),
            vcpus: vm.vcpus,
            memory_mib: vm.memory_mib,
            created_at: vm.created_at,
            error: _error,
        }
    }

    pub fn stop(&self, name: &str) -> Result<()> {
        self.manager_by_name(name)?.stop()
    }

    /// Delete a VM directory.
    ///
    /// Exported projects are unassigned first and never deleted. With
    /// `delete_files = true` the VM directory (including managed workspaces) is
    /// removed; otherwise it is renamed so the workspaces survive.
    pub fn delete(&self, name: &str, delete_files: bool) -> Result<DeleteOutcome> {
        // Validate the VM directory before touching any state. Cleanup that
        // can fail (shell-dotfile state and update backups) runs before the
        // project membership and network assignment are mutated, so a refused
        // cleanup leaves membership, network and the VM directory intact.
        let manager = self.manager_by_name(name)?;
        let dir = self.store.dir(name)?;
        if !dir.exists() {
            bail!("VM '{name}' does not exist");
        }
        if manager.is_running() {
            manager.stop_with_options(StopOptions { snapshot: false })?;
        }
        // Shell-dotfile state belongs to the old VM even when its directory is
        // kept for the workspaces, so always reset it before deleting or
        // renaming. A refused reset leaves the VM directory intact.
        hegn_agent::shell_dotfiles::reset_state(&self.config, manager.vm())
            .with_context(|| format!("failed to remove shell dotfile state of VM '{name}'"))?;
        // Backups belong to the old VM even when its directory is kept for the
        // workspaces, so always remove them before deleting or renaming.
        backup::remove_all(&self.config, manager.vm())
            .with_context(|| format!("failed to remove update backups of VM '{name}'"))?;
        let mut registry = ProjectRegistry::load(&self.config.state_dir)?;
        let members: Vec<String> = registry
            .entries()
            .iter()
            .filter(|entry| {
                entry.vm.as_deref() == Some(name) && entry.kind != ProjectKind::Worktree
            })
            .map(|entry| entry.name.clone())
            .collect();
        for member in members {
            registry.unassign(&member)?;
        }
        network::release(&self.config, name);
        if delete_files {
            fs::remove_dir_all(&dir)
                .with_context(|| format!("failed to delete {}", dir.display()))?;
            return Ok(DeleteOutcome {
                removed: true,
                kept_workspace: None,
            });
        }
        let kept = unique_kept_path(self.store.root(), name);
        fs::rename(&dir, &kept)
            .with_context(|| format!("failed to move {} to {}", dir.display(), kept.display()))?;
        let workspaces = kept.join("workspaces");
        Ok(DeleteOutcome {
            removed: true,
            kept_workspace: workspaces.is_dir().then_some(workspaces),
        })
    }
}

fn unique_kept_path(root: &Path, name: &str) -> PathBuf {
    let stamp = Utc::now().format("%Y%m%d-%H%M%S");
    let mut candidate = root.join(format!("{name}-files-{stamp}"));
    let mut counter = 1;
    while candidate.exists() {
        candidate = root.join(format!("{name}-files-{stamp}-{counter}"));
        counter += 1;
    }
    candidate
}

/// Whether two project paths refer to the same directory.
///
/// The TUI discovers projects as `<projects_root>/<name>` while the CLI
/// canonicalizes them, so a symlinked projects root would otherwise look like a
/// different project (and trigger a bogus "VM already running" error).
pub fn same_project(a: &Path, b: &Path) -> bool {
    if a == b {
        return true;
    }
    match (a.canonicalize(), b.canonicalize()) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    }
}

#[cfg(test)]
#[allow(clippy::field_reassign_with_default)]
mod tests {
    use super::*;
    use crate::manager::test_support::config_with_assets;

    fn project(dir: &Path, name: &str) -> PathBuf {
        let path = dir.join("projects").join(name);
        fs::create_dir_all(&path).unwrap();
        path
    }

    #[test]
    fn same_project_compares_canonical_paths() {
        let dir = tempfile::tempdir().unwrap();
        let real = dir.path().join("real");
        std::fs::create_dir_all(&real).unwrap();
        let link = dir.path().join("link");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        assert!(same_project(&real, &link));
        assert!(!same_project(&real, &dir.path().join("missing")));
    }

    #[test]
    fn ensure_for_project_creates_a_solo_vm_and_assigns_the_project() {
        let dir = tempfile::tempdir().unwrap();
        let config = config_with_assets(dir.path());
        let registry = VmRegistry::new(config.clone());
        let demo = project(dir.path(), "demo");

        let vm = registry.ensure_for_project(&demo, None).unwrap();
        assert_eq!(vm.name, "demo");
        assert_eq!(vm.primary.as_deref(), Some("demo"));
        assert!(config.vms_dir.join("demo/vm.toml").is_file());

        let projects = ProjectRegistry::load(&config.state_dir).unwrap();
        let entry = projects.get("demo").unwrap();
        assert_eq!(entry.vm.as_deref(), Some("demo"));

        // A second call reuses the assignment.
        assert_eq!(
            registry.ensure_for_project(&demo, None).unwrap().name,
            "demo"
        );
        assert_eq!(registry.resolve("demo").unwrap().name, "demo");
        assert_eq!(
            registry.resolve(demo.to_str().unwrap()).unwrap().name,
            "demo"
        );
    }

    #[test]
    fn ensure_for_project_registers_an_unassigned_registry_entry() {
        let dir = tempfile::tempdir().unwrap();
        let config = config_with_assets(dir.path());
        let registry = VmRegistry::new(config.clone());
        let demo = project(dir.path(), "demo");
        let mut projects = ProjectRegistry::load(&config.state_dir).unwrap();
        projects
            .upsert(ProjectEntry {
                name: "picker".into(),
                path: demo.canonicalize().unwrap(),
                vm: None,
                read_only: false,
                kind: ProjectKind::External,
                parent: None,
                managed: false,
                hidden: false,
                created_at: Utc::now(),
            })
            .unwrap();

        let vm = registry
            .ensure_for_project(&demo, Some(Harness::Codex))
            .unwrap();
        assert_eq!(vm.name, "picker");
        assert_eq!(vm.harness, Some(Harness::Codex));
        assert_eq!(
            ProjectRegistry::load(&config.state_dir)
                .unwrap()
                .get("picker")
                .unwrap()
                .vm
                .as_deref(),
            Some("picker")
        );
    }

    #[test]
    fn summaries_are_empty_when_no_vms_exist() {
        let dir = tempfile::tempdir().unwrap();
        let registry = VmRegistry::new(config_with_assets(dir.path()));
        assert!(!registry.config().vms_dir.exists());
        assert!(registry.list().unwrap().is_empty());
        assert!(registry.summaries().unwrap().is_empty());
    }

    #[test]
    fn resolve_names_both_lookup_locations_on_failure() {
        let dir = tempfile::tempdir().unwrap();
        let registry = VmRegistry::new(config_with_assets(dir.path()));
        let err = registry.resolve("missing").unwrap_err().to_string();
        assert!(err.contains("no VM named 'missing'"), "{err}");
        assert!(err.contains("projects"), "{err}");
    }

    #[test]
    fn ensure_for_project_requires_an_existing_directory() {
        let dir = tempfile::tempdir().unwrap();
        let registry = VmRegistry::new(config_with_assets(dir.path()));
        let missing = dir.path().join("missing-project");
        let err = registry
            .ensure_for_project(&missing, None)
            .unwrap_err()
            .to_string();
        assert!(err.contains("does not exist"), "{err}");
        assert!(registry.list().unwrap().is_empty());
    }

    #[test]
    fn summary_describes_the_primary_member_and_hides_a_recycled_pid() {
        use crate::manager::SessionRecord;

        let dir = tempfile::tempdir().unwrap();
        let config = config_with_assets(dir.path());
        let registry = VmRegistry::new(config.clone());
        let demo = project(dir.path(), "demo");
        let vm = registry.ensure_for_project(&demo, None).unwrap();
        let manager = registry.manager(vm.clone()).unwrap();
        let paths = manager.paths();
        paths.ensure().unwrap();
        let record = SessionRecord {
            project: demo.clone(),
            workspace: demo.clone(),
            vm: vm.name.clone(),
            harness: None,
            started_at: Utc::now(),
            vm_pid: std::process::id(),
            // The recorded binary is gone, so a recycled pid must not be
            // reported as a running VM.
            vm_binary: Some(dir.path().join("missing-cloud-hypervisor")),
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
        std::fs::write(&paths.session, serde_json::to_string(&record).unwrap()).unwrap();

        let summary = registry.summary(vm.clone());
        assert_eq!(summary.state, "stopped");
        assert_eq!(summary.vm_pid, None);
        assert_eq!(summary.name, "demo");
        assert_eq!(summary.primary.as_deref(), Some("demo"));
        assert_eq!(summary.members, 1);
        assert_eq!(summary.project, demo.canonicalize().unwrap());
        assert_eq!(summary.vcpus, vm.vcpus);
        assert_eq!(summary.harness, None);
        assert_eq!(summary.shell, vm.shell);
        let value = serde_json::to_value(&summary).unwrap();
        assert_eq!(value["harness"], "none");
        assert_eq!(value["shell"], vm.shell.slug());
        assert_eq!(summary.config_path, config.vms_dir.join("demo/vm.toml"));
    }

    #[test]
    fn delete_unassigns_projects_and_never_removes_them() {
        let dir = tempfile::tempdir().unwrap();
        let config = config_with_assets(dir.path());
        let registry = VmRegistry::new(config.clone());
        let demo = project(dir.path(), "demo");
        registry.ensure_for_project(&demo, None).unwrap();
        let outcome = registry.delete("demo", true).unwrap();
        assert!(outcome.removed);
        assert!(!config.vms_dir.join("demo").exists());
        assert!(demo.is_dir(), "the project directory must survive");
        assert!(
            ProjectRegistry::load(&config.state_dir)
                .unwrap()
                .get("demo")
                .unwrap()
                .vm
                .is_none()
        );
    }

    #[test]
    fn delete_with_files_removes_the_ssh_identity() {
        let dir = tempfile::tempdir().unwrap();
        let config = config_with_assets(dir.path());
        let registry = VmRegistry::new(config.clone());
        registry
            .ensure_for_project(&project(dir.path(), "demo"), None)
            .unwrap();
        let identity = SshIdentity::new(&config.vms_dir, "demo");
        std::fs::create_dir_all(identity.dir()).unwrap();
        std::fs::write(identity.key(), b"client-key").unwrap();
        std::fs::write(identity.known_hosts(), b"host-key").unwrap();

        registry.delete("demo", true).unwrap();

        assert!(!config.vms_dir.join("demo").exists());
        assert!(!identity.key().exists());
        assert!(!identity.known_hosts().exists());
    }

    #[test]
    fn delete_without_files_keeps_the_ssh_identity_in_the_renamed_directory() {
        let dir = tempfile::tempdir().unwrap();
        let config = config_with_assets(dir.path());
        let registry = VmRegistry::new(config.clone());
        registry
            .ensure_for_project(&project(dir.path(), "demo"), None)
            .unwrap();
        let identity = SshIdentity::new(&config.vms_dir, "demo");
        std::fs::create_dir_all(identity.dir()).unwrap();
        std::fs::write(identity.key(), b"client-key").unwrap();
        std::fs::write(identity.known_hosts(), b"host-key").unwrap();
        std::fs::create_dir_all(config.vms_dir.join("demo/workspaces")).unwrap();

        let outcome = registry.delete("demo", false).unwrap();

        assert!(!config.vms_dir.join("demo/ssh").exists());
        let kept = outcome
            .kept_workspace
            .expect("the kept directory holds the workspaces");
        let kept_dir = kept.parent().unwrap();
        assert!(kept_dir.join("ssh/id_ed25519").is_file());
        assert!(kept_dir.join("ssh/known_hosts").is_file());
    }

    #[test]
    fn unique_name_never_reuses_an_existing_vm() {
        let dir = tempfile::tempdir().unwrap();
        let config = config_with_assets(dir.path());
        let registry = VmRegistry::new(config.clone());
        registry
            .ensure_for_project(&project(dir.path(), "demo"), None)
            .unwrap();
        assert_eq!(registry.unique_name("demo").unwrap(), "demo-1");
    }

    #[test]
    fn remove_private_rootfs_only_deletes_the_per_vm_copy() {
        let dir = tempfile::tempdir().unwrap();
        let config = config_with_assets(dir.path());
        let store = VmStore::new(&config);
        let vm = VmConfig::from_config(&config, "demo", None);
        store.save(&vm).unwrap();
        let rootfs = vm.rootfs_path(&config);
        std::fs::create_dir_all(rootfs.parent().unwrap()).unwrap();
        std::fs::write(&rootfs, b"disk").unwrap();
        std::fs::write(config.vms_dir.join("demo/keep.txt"), b"keep").unwrap();

        let removed = remove_private_rootfs(&config, &vm).unwrap();
        assert_eq!(removed.as_deref(), Some(rootfs.as_path()));
        assert!(!rootfs.exists());
        assert!(config.vms_dir.join("demo/keep.txt").is_file());
        assert_eq!(remove_private_rootfs(&config, &vm).unwrap(), None);
    }

    #[test]
    fn remove_private_rootfs_resets_the_ssh_identity() {
        let dir = tempfile::tempdir().unwrap();
        let config = config_with_assets(dir.path());
        let store = VmStore::new(&config);
        let vm = VmConfig::from_config(&config, "demo", None);
        store.save(&vm).unwrap();
        let rootfs = vm.rootfs_path(&config);
        std::fs::create_dir_all(rootfs.parent().unwrap()).unwrap();
        std::fs::write(&rootfs, b"disk").unwrap();
        let identity = SshIdentity::new(&config.vms_dir, "demo");
        std::fs::create_dir_all(identity.dir()).unwrap();
        std::fs::write(identity.key(), b"client-key").unwrap();
        std::fs::write(identity.known_hosts(), b"stale-host-key").unwrap();

        let removed = remove_private_rootfs(&config, &vm).unwrap();

        assert_eq!(removed.as_deref(), Some(rootfs.as_path()));
        assert!(!rootfs.exists());
        assert!(!identity.dir().exists(), "rebuild resets the SSH identity");
        // A second rebuild has nothing left to delete and stays quiet.
        assert_eq!(remove_private_rootfs(&config, &vm).unwrap(), None);
    }

    #[test]
    fn remove_private_rootfs_resets_update_backups_state_and_provenance() {
        let dir = tempfile::tempdir().unwrap();
        let config = config_with_assets(dir.path());
        let store = VmStore::new(&config);
        let vm = VmConfig::from_config(&config, "demo", None);
        store.save(&vm).unwrap();
        let rootfs = vm.rootfs_path(&config);
        std::fs::create_dir_all(rootfs.parent().unwrap()).unwrap();
        std::fs::write(&rootfs, b"disk").unwrap();
        let backup_dir = backup::dir(&config, &vm);
        std::fs::create_dir_all(&backup_dir).unwrap();
        std::fs::write(
            backup_dir.join("rootfs-20250101T000000Z-aaaaaaaa.qcow2"),
            b"backup",
        )
        .unwrap();
        update_state::save(&config, &vm, &Default::default()).unwrap();
        hegn_images::provenance::write(&config, &vm).unwrap();
        assert!(update_state::path(&config, &vm).is_file());
        assert!(hegn_images::provenance::path(&config, &vm).is_file());

        let removed = remove_private_rootfs(&config, &vm).unwrap();

        assert_eq!(removed.as_deref(), Some(rootfs.as_path()));
        assert!(!rootfs.exists());
        assert!(!backup_dir.exists());
        assert!(!update_state::path(&config, &vm).exists());
        assert!(!hegn_images::provenance::path(&config, &vm).exists());
        assert_eq!(remove_private_rootfs(&config, &vm).unwrap(), None);
    }

    #[test]
    fn remove_private_rootfs_resets_shell_dotfile_state() {
        let dir = tempfile::tempdir().unwrap();
        let config = config_with_assets(dir.path());
        let store = VmStore::new(&config);
        let vm = VmConfig::from_config(&config, "demo", None);
        store.save(&vm).unwrap();
        let rootfs = vm.rootfs_path(&config);
        std::fs::create_dir_all(rootfs.parent().unwrap()).unwrap();
        std::fs::write(&rootfs, b"disk").unwrap();
        let state_path = hegn_agent::shell_dotfiles::state_path(&config, &vm);
        std::fs::write(&state_path, b"{}").unwrap();

        let removed = remove_private_rootfs(&config, &vm).unwrap();

        assert_eq!(removed.as_deref(), Some(rootfs.as_path()));
        assert!(!state_path.exists());
        assert_eq!(remove_private_rootfs(&config, &vm).unwrap(), None);

        // A rebuild with the rootfs already gone still resets the state before
        // returning early.
        std::fs::write(&state_path, b"{}").unwrap();
        assert_eq!(remove_private_rootfs(&config, &vm).unwrap(), None);
        assert!(!state_path.exists());
    }

    #[test]
    fn delete_resets_shell_dotfile_state_with_and_without_files() {
        for delete_files in [true, false] {
            let dir = tempfile::tempdir().unwrap();
            let config = config_with_assets(dir.path());
            let registry = VmRegistry::new(config.clone());
            let vm = registry
                .ensure_for_project(&project(dir.path(), "demo"), None)
                .unwrap();
            let state_path = hegn_agent::shell_dotfiles::state_path(&config, &vm);
            std::fs::write(&state_path, b"{}").unwrap();
            std::fs::create_dir_all(config.vms_dir.join("demo/workspaces")).unwrap();

            let outcome = registry.delete("demo", delete_files).unwrap();

            assert!(!state_path.exists(), "delete_files={delete_files}");
            if delete_files {
                assert!(!config.vms_dir.join("demo").exists());
            } else {
                let kept = outcome
                    .kept_workspace
                    .unwrap()
                    .parent()
                    .unwrap()
                    .to_path_buf();
                assert!(
                    !kept.join("shell-dotfiles.json").exists(),
                    "the kept directory must not contain shell-dotfiles.json (delete_files={delete_files})"
                );
            }
        }
    }

    #[test]
    fn delete_refuses_directory_at_shell_dotfile_state_without_mutating_membership() {
        let dir = tempfile::tempdir().unwrap();
        let config = config_with_assets(dir.path());
        let registry = VmRegistry::new(config.clone());
        let demo = project(dir.path(), "demo");
        let vm = registry.ensure_for_project(&demo, None).unwrap();
        let state_path = hegn_agent::shell_dotfiles::state_path(&config, &vm);
        std::fs::create_dir_all(&state_path).unwrap();

        let err = format!("{:#}", registry.delete("demo", true).unwrap_err());

        assert!(err.contains("refusing to delete"), "{err}");
        assert!(state_path.is_dir());
        assert!(config.vms_dir.join("demo").is_dir());
        assert!(demo.is_dir());
        assert_eq!(
            ProjectRegistry::load(&config.state_dir)
                .unwrap()
                .get("demo")
                .unwrap()
                .vm
                .as_deref(),
            Some("demo")
        );
    }

    #[test]
    fn remove_private_rootfs_refuses_shell_dotfile_state_directory_before_other_cleanup() {
        let dir = tempfile::tempdir().unwrap();
        let config = config_with_assets(dir.path());
        let store = VmStore::new(&config);
        let vm = VmConfig::from_config(&config, "demo", None);
        store.save(&vm).unwrap();
        let rootfs = vm.rootfs_path(&config);
        std::fs::create_dir_all(rootfs.parent().unwrap()).unwrap();
        std::fs::write(&rootfs, b"disk").unwrap();
        let backup_dir = backup::dir(&config, &vm);
        std::fs::create_dir_all(&backup_dir).unwrap();
        std::fs::write(
            backup_dir.join("rootfs-20250101T000000Z-aaaaaaaa.qcow2"),
            b"backup",
        )
        .unwrap();
        update_state::save(&config, &vm, &Default::default()).unwrap();
        hegn_images::provenance::write(&config, &vm).unwrap();
        let state_path = hegn_agent::shell_dotfiles::state_path(&config, &vm);
        std::fs::create_dir_all(&state_path).unwrap();

        let err = format!("{:#}", remove_private_rootfs(&config, &vm).unwrap_err());

        assert!(err.contains("refusing to delete"), "{err}");
        assert!(state_path.is_dir());
        assert!(rootfs.is_file());
        assert!(
            backup_dir
                .join("rootfs-20250101T000000Z-aaaaaaaa.qcow2")
                .is_file()
        );
        assert!(update_state::path(&config, &vm).is_file());
        assert!(hegn_images::provenance::path(&config, &vm).is_file());

        std::fs::remove_dir(&state_path).unwrap();
        let removed = remove_private_rootfs(&config, &vm).unwrap();
        assert_eq!(removed.as_deref(), Some(rootfs.as_path()));
        assert!(!state_path.exists());
        assert!(!rootfs.exists());
        assert!(!backup_dir.exists());
        assert!(!update_state::path(&config, &vm).exists());
        assert!(!hegn_images::provenance::path(&config, &vm).exists());
    }

    #[test]
    fn remove_private_rootfs_refuses_state_directories() {
        let dir = tempfile::tempdir().unwrap();
        let config = config_with_assets(dir.path());
        let store = VmStore::new(&config);
        let vm = VmConfig::from_config(&config, "demo", None);
        store.save(&vm).unwrap();
        let rootfs = vm.rootfs_path(&config);
        std::fs::create_dir_all(rootfs.parent().unwrap()).unwrap();
        std::fs::write(&rootfs, b"disk").unwrap();
        let state_dir = update_state::path(&config, &vm);
        std::fs::create_dir_all(&state_dir).unwrap();
        std::fs::write(state_dir.join("keep"), b"keep").unwrap();

        let err = remove_private_rootfs(&config, &vm).unwrap_err().to_string();

        assert!(err.contains("refusing to delete"), "{err}");
        assert!(state_dir.join("keep").is_file());
        assert!(rootfs.is_file());
    }

    #[test]
    fn delete_removes_update_backups_with_and_without_files() {
        for delete_files in [true, false] {
            let dir = tempfile::tempdir().unwrap();
            let config = config_with_assets(dir.path());
            let registry = VmRegistry::new(config.clone());
            let vm = registry
                .ensure_for_project(&project(dir.path(), "demo"), None)
                .unwrap();
            let backup_dir = backup::dir(&config, &vm);
            std::fs::create_dir_all(&backup_dir).unwrap();
            std::fs::write(
                backup_dir.join("rootfs-20250101T000000Z-aaaaaaaa.qcow2"),
                b"backup",
            )
            .unwrap();

            registry.delete("demo", delete_files).unwrap();

            assert!(
                !backup_dir.exists(),
                "backups must not survive VM deletion (delete_files={delete_files})"
            );
        }
    }

    #[test]
    fn summary_reports_a_suspended_vm_from_the_marker() {
        use crate::manager::{SuspendReason, SuspendedRecord, suspended};

        let dir = tempfile::tempdir().unwrap();
        let config = config_with_assets(dir.path());
        let registry = VmRegistry::new(config.clone());
        let demo = project(dir.path(), "demo");
        let vm = registry.ensure_for_project(&demo, None).unwrap();
        assert_eq!(registry.summary(vm.clone()).state, "stopped");

        suspended::write(
            &config,
            &vm,
            &SuspendedRecord {
                reason: SuspendReason::Idle,
                suspended_at: Utc::now(),
                snapshot: "suspended-20261204-120000".into(),
            },
        )
        .unwrap();

        assert_eq!(registry.summary(vm).state, "suspended");
    }

    #[test]
    fn remove_private_rootfs_refuses_explicit_symlinked_and_foreign_files() {
        let dir = tempfile::tempdir().unwrap();
        let config = config_with_assets(dir.path());
        let store = VmStore::new(&config);
        let mut vm = VmConfig::from_config(&config, "demo", None);
        vm.rootfs_image = Some(dir.path().join("shared.qcow2"));
        let err = remove_private_rootfs(&config, &vm).unwrap_err().to_string();
        assert!(err.contains("explicit rootfs_image"), "{err}");

        vm.rootfs_image = None;
        store.save(&vm).unwrap();
        let rootfs = vm.rootfs_path(&config);
        let target = dir.path().join("outside.img");
        std::fs::write(&target, b"keep").unwrap();
        std::os::unix::fs::symlink(&target, &rootfs).unwrap();
        let err = remove_private_rootfs(&config, &vm).unwrap_err().to_string();
        assert!(err.contains("symlinked rootfs"), "{err}");
        assert_eq!(std::fs::read(&target).unwrap(), b"keep");
    }
}
