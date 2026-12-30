//! `hegn project` handlers: create, import, inspect, assign, unassign, fork,
//! delete and restore projects. Control-plane membership always lives in the
//! private project registry; a VM is never deleted from here.

use std::io::{BufRead, IsTerminal, Write};
use std::path::Path;

use anyhow::{Context, Result, bail};
use serde::Serialize;

use hegn_config::vm::{VmConfig, VmStore};
use hegn_config::{Config, Harness};
use hegn_project as project;
use hegn_project::{
    ForkMode, ProjectEntry, ProjectKind, ProjectRegistry, RepoReport, WorkspaceService,
    assign_project, registered_entry, unassign_project,
};
use hegn_security::{Decision, SecurityEngine};
use hegn_vm::registry::VmRegistry;

use super::vm::{confirm, guest_path_for, prompt_yes, vm_for_entry};
use crate::args::{ForkModeArg, ProjectCommands};
use crate::output::should_prompt;
use hegn_project::resolve::{resolve_project, resolve_project_entry as resolve_picker_entry};

pub(crate) fn project_command(command: ProjectCommands, config: Config, json: bool) -> Result<i32> {
    match command {
        ProjectCommands::Create {
            name,
            template,
            vm,
            solo,
        } => {
            let harness = config.harness;
            let template = match template {
                Some(path) => {
                    if !path.is_file() {
                        bail!("template {} does not exist", path.display());
                    }
                    Some(path)
                }
                None => {
                    let path = config.templates_dir.join("AGENTS.md");
                    path.is_file().then_some(path)
                }
            };
            let path = project::create_project(
                &config.projects_root,
                &name,
                template.as_deref(),
                harness,
            )?;
            // Harness, packages and provisioning are VM settings now. Project
            // metadata stays presentation-only and is only written when the
            // user changes launch/integration/auto_start explicitly.
            let entry = register_project(&config, name.trim(), &path, None)?;
            let selected = select_vm_for_new_project(
                &config,
                &entry,
                harness,
                vm,
                solo,
                "hegn project create",
                json,
            )?;
            print_new_project(&config, &path, selected.as_ref(), json)?;
            Ok(0)
        }
        ProjectCommands::Import {
            path,
            name,
            vm,
            solo,
        } => {
            let link = hegn_project::import_project_for_config(&config, &path, name.as_deref())?;
            let target = link.canonicalize().with_context(|| {
                format!("failed to resolve imported project {}", link.display())
            })?;
            let info = project::Project::load(link.clone());
            let entry = register_project(&config, &info.name, &target, None)?;
            let selected = select_vm_for_new_project(
                &config,
                &entry,
                config.harness,
                vm,
                solo,
                "hegn project import",
                json,
            )?;
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&serde_json::json!({
                        "name": info.name,
                        "path": link,
                        "target": target,
                        "git": info.git,
                        "vm": selected.as_ref().map(|vm| vm.name.clone()),
                    }))?
                );
            } else {
                println!("Imported {}", info.name);
                println!("  link   {}", link.display());
                println!("  target {}", target.display());
                println!("  git    {}", info.git.badge());
                if let Some(vm) = &selected {
                    println!("  vm     {}", vm.name);
                } else {
                    println!("Next: hegn project assign {} --vm <name>", info.name);
                }
            }
            Ok(0)
        }
        ProjectCommands::Clone {
            url,
            name,
            vm,
            solo,
            strict,
            yes,
        } => clone_project_command(&config, &url, name.as_deref(), vm, solo, strict, yes, json),
        ProjectCommands::Info { project } => {
            let (entry, path) = match registered_entry(&config, &project)? {
                Some(entry) => {
                    let path = entry.path.clone();
                    (Some(entry), path)
                }
                None => (None, resolve_project(&config, &project)?),
            };
            let info = project::Project::load(path.clone());
            let (kind, vm_name, read_only, managed, parent, guest_path, harness, packages) =
                match &entry {
                    Some(entry) => {
                        let vm = match entry.vm.as_deref() {
                            Some(_) => Some(vm_for_entry(&config, entry)?),
                            None => None,
                        };
                        let guest = vm
                            .as_ref()
                            .and_then(|vm| guest_path_for(&config, vm, &entry.name).ok());
                        (
                            entry.kind,
                            entry.vm.clone(),
                            entry.read_only,
                            entry.managed,
                            entry.parent.clone(),
                            guest,
                            vm.as_ref().map_or(config.harness, |vm| vm.harness),
                            vm.map(|vm| vm.extra_packages).unwrap_or_default(),
                        )
                    }
                    None => (
                        ProjectKind::External,
                        None,
                        false,
                        false,
                        None,
                        None,
                        config.harness,
                        Vec::new(),
                    ),
                };
            if json {
                #[derive(Serialize)]
                struct Info<'a> {
                    name: &'a str,
                    path: &'a Path,
                    git: &'a project::GitSummary,
                    #[serde(serialize_with = "hegn_config::harness_serde::serialize")]
                    harness: Option<Harness>,
                    packages: &'a [String],
                    kind: ProjectKind,
                    vm: Option<String>,
                    read_only: bool,
                    managed: bool,
                    #[serde(skip_serializing_if = "Option::is_none")]
                    guest_path: Option<String>,
                    #[serde(skip_serializing_if = "Option::is_none")]
                    parent: Option<String>,
                }
                println!(
                    "{}",
                    serde_json::to_string_pretty(&Info {
                        name: &info.name,
                        path: &info.path,
                        git: &info.git,
                        harness,
                        packages: &packages,
                        kind,
                        vm: vm_name,
                        read_only,
                        managed,
                        guest_path,
                        parent,
                    })?
                );
            } else {
                println!("{}", info.name);
                println!("  path     {}", info.path.display());
                println!("  git      {}", info.git.badge());
                if let Some(err) = &info.git.error {
                    println!("  git note {err}");
                }
                println!(
                    "  harness  {}",
                    harness.map(Harness::label).unwrap_or("none")
                );
                if !packages.is_empty() {
                    println!("  packages {}", packages.join(", "));
                }
                println!("  kind     {}", kind_label(kind));
                println!(
                    "  vm       {}",
                    vm_name.as_deref().unwrap_or("- (unassigned)")
                );
                if read_only {
                    println!("  mode     read-only");
                }
                if managed {
                    println!("  managed  yes");
                }
                if let Some(parent) = &parent {
                    println!("  parent   {parent}");
                }
                if let Some(guest) = &guest_path {
                    println!("  guest    {guest}");
                }
            }
            Ok(0)
        }
        ProjectCommands::Assign {
            project,
            vm,
            read_only,
        } => {
            let (entry, vm) = assign_project(&config, &project, &vm, read_only)?;
            let guest = guest_path_for(&config, &vm, &entry.name).ok();
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&serde_json::json!({
                        "project": entry.name,
                        "vm": vm.name,
                        "read_only": entry.read_only,
                        "primary": vm.primary,
                        "guest_path": guest,
                    }))?
                );
            } else {
                println!(
                    "Assigned '{}' to VM '{}' ({}).",
                    entry.name,
                    vm.name,
                    if entry.read_only {
                        "read-only"
                    } else {
                        "read-write"
                    }
                );
                if let Some(guest) = guest {
                    println!("  guest {guest}");
                }
                if vm.primary.as_deref() == Some(entry.name.as_str()) {
                    println!("  primary yes");
                }
            }
            Ok(0)
        }
        ProjectCommands::Unassign { project } => {
            let outcome = unassign_project(&config, &project)?;
            match outcome {
                Some(outcome) => {
                    if json {
                        println!(
                            "{}",
                            serde_json::to_string_pretty(&serde_json::json!({
                                "project": outcome.project,
                                "vm": outcome.vm,
                                "previous_primary": outcome.previous_primary,
                                "primary": outcome.primary,
                            }))?
                        );
                    } else {
                        println!("Unassigned '{}' from VM '{}'.", outcome.project, outcome.vm);
                        if outcome.was_primary {
                            let running = VmRegistry::new(config.clone())
                                .manager_by_name(&outcome.vm)
                                .map(|manager| manager.is_running())
                                .unwrap_or(false);
                            match &outcome.primary {
                                Some(next) if running => println!(
                                    "  warning: '{}' was primary; run `hegn vm apply {}` so \
                                     the primary member moves to '{}'",
                                    outcome.project, outcome.vm, next
                                ),
                                Some(next) => println!(
                                    "  warning: '{}' was primary; the primary member becomes \
                                     '{}' on the next start",
                                    outcome.project, next
                                ),
                                None => println!(
                                    "  warning: VM '{}' now has no primary project",
                                    outcome.vm
                                ),
                            }
                        }
                    }
                }
                None => {
                    if json {
                        println!("{}", serde_json::json!({"project": project, "vm": null}));
                    } else {
                        println!("Project '{project}' is already unassigned.");
                    }
                }
            }
            Ok(0)
        }
        ProjectCommands::Fork {
            parent,
            name,
            mode,
            target,
        } => {
            let mut registry = ProjectRegistry::load(&config.state_dir)?;
            let parent_entry = registered_entry(&config, &parent)?
                .with_context(|| format!("project '{parent}' is not registered"))?;
            let mode = match mode {
                ForkModeArg::Clone => ForkMode::Clone,
                ForkModeArg::Worktree => ForkMode::Worktree,
            };
            if mode == ForkMode::Clone && target.is_some() {
                bail!(
                    "a clone always lives at <vms_dir>/<vm>/workspaces/<name>; pass --target only \
                     with --mode worktree"
                );
            }
            let name = match name {
                Some(name) => name,
                None => default_fork_name(&registry, &parent_entry.name, mode)?,
            };
            if registry.get(&name).is_some() {
                bail!("a project named '{name}' already exists in the registry");
            }
            let store = VmStore::new(&config);
            let service = WorkspaceService::new(&config, &store);
            let entry = service.fork(
                &mut registry,
                &parent_entry.name,
                &name,
                mode,
                target.as_deref(),
            )?;
            if let Err(err) = registry.validate(&config, &store) {
                let _ = match entry.kind {
                    ProjectKind::Clone => service.remove_clone(&mut registry, &entry.name),
                    ProjectKind::Worktree => service.remove_worktree(&mut registry, &entry.name),
                    ProjectKind::External => Ok(entry.path.clone()),
                };
                return Err(err);
            }
            let vm = entry.vm.as_deref().and_then(|name| store.load(name).ok());
            let guest = vm
                .as_ref()
                .and_then(|vm| guest_path_for(&config, vm, &entry.name).ok());
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&serde_json::json!({
                        "project": entry,
                        "kind": entry.kind,
                        "path": entry.path,
                        "vm": entry.vm,
                        "guest_path": guest,
                    }))?
                );
            } else {
                println!(
                    "Forked '{}' into '{}' ({}).",
                    parent_entry.name,
                    entry.name,
                    kind_label(entry.kind)
                );
                println!("  path  {}", entry.path.display());
                if let Some(vm) = &entry.vm {
                    println!("  vm    {vm}");
                }
                if let Some(guest) = guest {
                    println!("  guest {guest}");
                }
            }
            Ok(0)
        }
        ProjectCommands::Delete {
            project: selector,
            delete_files,
            keep_files,
            yes,
        } => delete_project_command(&config, &selector, delete_files, keep_files, yes, json),
        ProjectCommands::Checkpoint { project, label } => {
            let path = match registered_entry(&config, &project)? {
                Some(entry) => entry.path.clone(),
                None => resolve_project(&config, &project)?,
            };
            let branch = project::create_checkpoint(&path, &label)?;
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&serde_json::json!({
                        "project": path,
                        "checkpoint": branch,
                    }))?
                );
            } else {
                println!("Created checkpoint {branch} in {}", path.display());
            }
            Ok(0)
        }
        ProjectCommands::Restore { project: selector } => {
            let entry = resolve_picker_entry(&config, &selector)?;
            let mut store =
                hegn_project::state::StateStore::load(config.state_dir.join("state.json"));
            store.set_project_hidden(&entry, false)?;
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&serde_json::json!({
                        "project": entry,
                        "hidden": false,
                    }))?
                );
            } else {
                println!("Restored {} to the picker", entry.display());
            }
            Ok(0)
        }
    }
}

fn print_new_project(
    config: &Config,
    path: &Path,
    vm: Option<&VmConfig>,
    json: bool,
) -> Result<()> {
    let guest = vm.and_then(|vm| {
        let name = path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        guest_path_for(config, vm, &name).ok()
    });
    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "path": path,
                "vm": vm.map(|vm| vm.name.clone()),
                "guest_path": guest,
            }))?
        );
    } else {
        println!("Created {}", path.display());
        match vm {
            Some(vm) => {
                println!("VM: {}", vm.name);
                if let Some(guest) = guest {
                    println!("Guest path: {guest}");
                }
            }
            None => println!("Next: hegn project assign {} --vm <name>", path.display()),
        }
    }
    Ok(())
}

/// Insert a freshly created or imported project into the private registry.
fn register_project(
    config: &Config,
    name: &str,
    path: &Path,
    parent: Option<&str>,
) -> Result<ProjectEntry> {
    let canonical = path
        .canonicalize()
        .with_context(|| format!("failed to resolve {}", path.display()))?;
    let mut registry = ProjectRegistry::load(&config.state_dir)?;
    if let Some(existing) = registry.get(name)
        && existing.path != canonical
    {
        bail!(
            "a different project named '{}' is already registered at {}",
            name,
            existing.path.display()
        );
    }
    // Re-importing an existing registration must not silently drop its VM
    // membership or read-only mode.
    let entry = registry.get(name).cloned().unwrap_or_else(|| ProjectEntry {
        name: name.to_string(),
        path: canonical,
        vm: None,
        read_only: false,
        kind: ProjectKind::External,
        parent: parent.map(str::to_string),
        managed: false,
        hidden: false,
        created_at: chrono::Utc::now(),
    });
    registry.upsert(entry.clone())?;
    Ok(entry)
}

/// Ask how a newly created/imported project joins a VM.
fn select_vm_for_new_project(
    config: &Config,
    entry: &ProjectEntry,
    harness: Option<Harness>,
    vm: Option<String>,
    solo: bool,
    command: &str,
    json: bool,
) -> Result<Option<VmConfig>> {
    if let Some(vm_name) = vm {
        let (assigned, vm) = assign_project(config, &entry.name, &vm_name, false)?;
        debug_assert_eq!(assigned.name, entry.name);
        return Ok(Some(vm));
    }
    if solo {
        return Ok(Some(
            VmRegistry::new(config.clone()).ensure_for_project(&entry.path, harness)?,
        ));
    }
    if should_prompt(json) {
        if prompt_yes(
            json,
            &format!(
                "Create a one-member VM named '{}' for this project?",
                entry.name
            ),
        )? {
            return Ok(Some(
                VmRegistry::new(config.clone()).ensure_for_project(&entry.path, harness)?,
            ));
        }
        println!(
            "Project left unassigned. Next: hegn project assign {} --vm <name>",
            entry.name
        );
        return Ok(None);
    }
    bail!(
        "{command} needs a VM: pass --vm <name>, or --solo to create a one-member VM named \
         '{}'",
        entry.name
    )
}

fn default_fork_name(registry: &ProjectRegistry, parent: &str, mode: ForkMode) -> Result<String> {
    let suffix = match mode {
        ForkMode::Clone => "clone",
        ForkMode::Worktree => "worktree",
    };
    let base = format!("{parent}-{suffix}");
    if hegn_config::validate::validate_project_name(&base).is_err() {
        bail!("cannot derive a project name from '{base}'; pass --name <name>");
    }
    if registry.get(&base).is_none() {
        return Ok(base);
    }
    for index in 2..1000 {
        let candidate = format!("{base}-{index}");
        if registry.get(&candidate).is_none() {
            return Ok(candidate);
        }
    }
    bail!("could not allocate a free fork name for '{base}'")
}

fn delete_project_command(
    config: &Config,
    selector: &str,
    delete_files: bool,
    keep_files: bool,
    yes: bool,
    json: bool,
) -> Result<i32> {
    let Some(entry) = registered_entry(config, selector)? else {
        return delete_external_picker_project(
            config,
            selector,
            delete_files,
            keep_files,
            yes,
            json,
        );
    };

    match entry.kind {
        ProjectKind::Clone => {
            if keep_files {
                bail!(
                    "clone '{}' is a hegn-managed workspace; omit --keep-files to remove it",
                    entry.name
                );
            }
            let info = project::Project::load(entry.path.clone());
            print_project_git(&entry.path, &info, json);
            if !yes
                && !confirm(
                    json,
                    &format!(
                        "Delete managed clone '{}' at {}?",
                        entry.name,
                        entry.path.display()
                    ),
                    "--yes",
                )?
            {
                println!("Cancelled.");
                return Ok(0);
            }
            let mut registry = ProjectRegistry::load(&config.state_dir)?;
            let store = VmStore::new(config);
            let service = WorkspaceService::new(config, &store);
            let removed = service.remove_clone(&mut registry, &entry.name)?;
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&serde_json::json!({
                        "project": entry.name,
                        "kind": "clone",
                        "removed": removed,
                    }))?
                );
            } else {
                println!("Removed clone '{}' at {}.", entry.name, removed.display());
            }
            Ok(0)
        }
        ProjectKind::Worktree => {
            if keep_files {
                bail!(
                    "worktree '{}' is removed with `git worktree remove`; omit --keep-files",
                    entry.name
                );
            }
            let info = project::Project::load(entry.path.clone());
            print_project_git(&entry.path, &info, json);
            if !yes
                && !confirm(
                    json,
                    &format!(
                        "Remove git worktree '{}' at {}? The parent project stays.",
                        entry.name,
                        entry.path.display()
                    ),
                    "--yes",
                )?
            {
                println!("Cancelled.");
                return Ok(0);
            }
            let mut registry = ProjectRegistry::load(&config.state_dir)?;
            let store = VmStore::new(config);
            let service = WorkspaceService::new(config, &store);
            let removed = service.remove_worktree(&mut registry, &entry.name)?;
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&serde_json::json!({
                        "project": entry.name,
                        "kind": "worktree",
                        "removed": removed,
                        "parent": entry.parent,
                    }))?
                );
            } else {
                println!(
                    "Removed worktree '{}' at {}; the parent project is untouched.",
                    entry.name,
                    removed.display()
                );
            }
            Ok(0)
        }
        ProjectKind::External => {
            delete_registered_external(config, &entry, delete_files, keep_files, yes, json)
        }
    }
}

fn delete_registered_external(
    config: &Config,
    entry: &ProjectEntry,
    delete_files: bool,
    keep_files: bool,
    yes: bool,
    json: bool,
) -> Result<i32> {
    let info = project::Project::load(entry.path.clone());
    print_project_git(&entry.path, &info, json);
    let registry = ProjectRegistry::load(&config.state_dir)?;
    let clones: Vec<&str> = registry
        .entries()
        .iter()
        .filter(|candidate| {
            candidate.kind == ProjectKind::Clone
                && candidate.parent.as_deref() == Some(entry.name.as_str())
        })
        .map(|candidate| candidate.name.as_str())
        .collect();
    if !clones.is_empty() && !json {
        eprintln!(
            "note: clone(s) {} keep their parent name as display-only lineage; they are not \
             deleted",
            clones.join(", ")
        );
    }
    let is_import_link = registered_import_link(config, entry);
    let is_direct_child = registered_direct_child(config, entry);
    if !yes
        && !prompt_yes(
            json,
            &format!(
                "Remove project '{}' from hegn? Its VM is never deleted.",
                entry.name
            ),
        )?
    {
        println!("Cancelled.");
        return Ok(0);
    }
    let delete_files = if delete_files {
        true
    } else if keep_files {
        false
    } else if should_prompt(json) {
        prompt_yes(
            json,
            &format!("Also delete the project files at {}?", entry.path.display()),
        )?
    } else {
        bail!("choose --delete-files or --keep-files in non-interactive mode");
    };
    let outcome = project::delete_registered_project(config, entry, delete_files)?;
    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "project": entry.path,
                "name": entry.name,
                "kind": "external",
                "files_deleted": outcome.files_deleted,
                "vms": outcome.vms,
            }))?
        );
    } else if outcome.files_deleted {
        println!(
            "Removed '{}' and deleted files at {}.",
            entry.name,
            entry.path.display()
        );
    } else if is_import_link {
        println!(
            "Removed import link for '{}'; target {} kept.",
            entry.name,
            entry.path.display()
        );
    } else if is_direct_child {
        println!(
            "Removed '{}' from the picker; project files kept.",
            entry.name
        );
    } else {
        println!(
            "Removed registry entry '{}'; files kept at {}.",
            entry.name,
            entry.path.display()
        );
    }
    Ok(0)
}

fn registered_import_link(config: &Config, entry: &ProjectEntry) -> bool {
    let picker = config.projects_root.join(&entry.name);
    if !std::fs::symlink_metadata(&picker)
        .map(|metadata| metadata.file_type().is_symlink())
        .unwrap_or(false)
    {
        return false;
    }
    picker
        .canonicalize()
        .ok()
        .is_some_and(|target| target == entry.path)
}

fn registered_direct_child(config: &Config, entry: &ProjectEntry) -> bool {
    config
        .projects_root
        .canonicalize()
        .ok()
        .is_some_and(|root| entry.path.parent() == Some(root.as_path()))
}

fn delete_external_picker_project(
    config: &Config,
    selector: &str,
    delete_files: bool,
    keep_files: bool,
    yes: bool,
    json: bool,
) -> Result<i32> {
    let picker = resolve_picker_entry(config, selector)?;
    let info = project::Project::load(picker.clone());
    print_project_git(&picker, &info, json);
    let entry = ProjectEntry {
        name: info.name.clone(),
        path: picker.canonicalize().unwrap_or_else(|_| picker.clone()),
        vm: None,
        read_only: false,
        kind: ProjectKind::External,
        parent: None,
        managed: false,
        hidden: false,
        created_at: chrono::Utc::now(),
    };
    delete_external_picker_entry(
        config,
        &entry,
        &picker,
        &info,
        delete_files,
        keep_files,
        yes,
        json,
    )
}

#[allow(clippy::too_many_arguments)]
fn delete_external_picker_entry(
    config: &Config,
    entry: &ProjectEntry,
    picker: &Path,
    info: &project::Project,
    delete_files: bool,
    keep_files: bool,
    yes: bool,
    json: bool,
) -> Result<i32> {
    if !yes
        && !prompt_yes(
            json,
            &format!(
                "Remove project '{}' from the picker? Its VM is never deleted.",
                info.name
            ),
        )?
    {
        return Ok(0);
    }
    let delete_files = if delete_files {
        true
    } else if keep_files {
        false
    } else if should_prompt(json) {
        prompt_yes(
            json,
            &format!("Also delete the project files at {}?", picker.display()),
        )?
    } else {
        bail!("choose --delete-files or --keep-files in non-interactive mode");
    };
    let outcome = project::delete_project(config, picker, delete_files)?;
    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "project": picker,
                "kind": entry.kind,
                "files_deleted": outcome.files_deleted,
                "vms": outcome.vms,
            }))?
        );
    } else {
        println!(
            "Removed {}; {}",
            entry.name,
            if outcome.files_deleted {
                "project files deleted"
            } else {
                "project files kept"
            }
        );
    }
    Ok(0)
}

fn kind_label(kind: ProjectKind) -> &'static str {
    match kind {
        ProjectKind::External => "external",
        ProjectKind::Clone => "clone",
        ProjectKind::Worktree => "worktree",
    }
}

fn print_project_git(path: &Path, info: &project::Project, json: bool) {
    if json {
        return;
    }
    println!("{}", info.name);
    println!("  path     {}", path.display());
    println!("  git      {}", info.git.badge());
    if let Some(error) = &info.git.error {
        println!("  git note {error}");
    }
    if info.git.is_dirty() {
        println!(
            "  changes  {} staged, {} modified, {} untracked",
            info.git.staged, info.git.modified, info.git.untracked
        );
        println!("  warning  uncommitted changes are lost if the files are deleted");
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CloneChoice {
    Keep,
    Delete,
    Report,
}

fn parse_clone_choice(input: &str) -> Option<CloneChoice> {
    match input.trim().to_ascii_lowercase().as_str() {
        "" | "k" | "keep" | "y" | "yes" => Some(CloneChoice::Keep),
        "d" | "delete" | "remove" => Some(CloneChoice::Delete),
        "r" | "report" | "show" => Some(CloneChoice::Report),
        _ => None,
    }
}

fn prompt_clone_choice() -> Result<CloneChoice> {
    if !std::io::stdin().is_terminal() {
        return Ok(CloneChoice::Keep);
    }
    loop {
        eprint!("Keep the clone? [K]eep / [d]elete / [r]eport: ");
        std::io::stderr().flush()?;
        let mut line = String::new();
        if std::io::stdin().lock().read_line(&mut line)? == 0 {
            return Ok(CloneChoice::Keep);
        }
        if let Some(choice) = parse_clone_choice(&line) {
            return Ok(choice);
        }
        eprintln!("please answer k, d or r");
    }
}

#[derive(Debug, Serialize)]
struct CloneFindingJson<'a> {
    severity: &'static str,
    rule: &'a str,
    title: &'a str,
    detail: &'a str,
}

/// One stable payload for every `hegn project clone` outcome.
///
/// Scripts get the same keys whether the clone was kept, dropped or failed:
/// `findings` and `large_files` are empty arrays and `vm`/`path`/`name`/`error`
/// are `null` when the information does not exist. Paths inside `large_files`
/// (and any path quoted by a finding's `detail`) are repository-relative, so
/// the payload never discloses a host path such as `/home/<user>/…`.
#[derive(Debug, Serialize)]
struct CloneJson<'a> {
    ok: bool,
    error: Option<String>,
    name: Option<&'a str>,
    path: Option<&'a Path>,
    vm: Option<String>,
    kept: bool,
    findings: Vec<CloneFindingJson<'a>>,
    large_files: Vec<(String, u64)>,
    truncated: bool,
    entries_scanned: usize,
}

impl<'a> CloneJson<'a> {
    fn new(
        name: Option<&'a str>,
        path: Option<&'a Path>,
        vm: Option<String>,
        kept: bool,
        report: Option<&'a RepoReport>,
        error: Option<String>,
    ) -> Self {
        Self {
            ok: error.is_none(),
            error,
            name,
            path,
            vm,
            kept,
            findings: report
                .map(|report| {
                    report
                        .findings
                        .iter()
                        .map(|finding| CloneFindingJson {
                            severity: finding.severity.label(),
                            rule: finding.rule,
                            title: &finding.title,
                            detail: &finding.detail,
                        })
                        .collect()
                })
                .unwrap_or_default(),
            large_files: report
                .map(|report| {
                    report
                        .large_files
                        .iter()
                        .map(|(file, size)| (relative_json_path(file, path), *size))
                        .collect()
                })
                .unwrap_or_default(),
            truncated: report.is_some_and(|report| report.truncated),
            entries_scanned: report.map_or(0, |report| report.entries_scanned),
        }
    }
}

/// Render a scanned path relative to the repository root for the JSON payload.
///
/// The payload is machine-readable and must not disclose host paths such as
/// `/home/<user>/…`; without a usable root the bare file name is enough.
fn relative_json_path(file: &Path, root: Option<&Path>) -> String {
    if let Some(root) = root
        && let Ok(relative) = file.strip_prefix(root)
    {
        return relative.display().to_string();
    }
    file.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| file.display().to_string())
}

fn print_clone_json(payload: &CloneJson<'_>) -> Result<()> {
    println!("{}", serde_json::to_string_pretty(payload)?);
    Ok(())
}

/// Print a clone failure as JSON and return a non-zero exit code.
///
/// The process still fails, but stdout stays a single machine-readable object
/// instead of a bare error line.
fn clone_failure_json(
    name: Option<&str>,
    message: String,
    report: Option<&RepoReport>,
) -> Result<i32> {
    print_clone_json(&CloneJson::new(
        name,
        None,
        None,
        false,
        report,
        Some(message),
    ))?;
    Ok(1)
}

/// Turn a clone result into a process result.
///
/// In JSON mode every failure becomes one JSON object on stdout plus exit code
/// 1; in text mode the original error is returned unchanged.
fn clone_command_result(result: Result<i32>, name: Option<&str>, json: bool) -> Result<i32> {
    match result {
        Ok(code) => Ok(code),
        Err(err) if json => clone_failure_json(name, format!("{err:#}"), None),
        Err(err) => Err(err),
    }
}

/// Remove a clone tree only after proving it is a real directory directly below
/// `root`.
///
/// `remove_dir_all` itself follows nothing, but a symlinked or displaced clone
/// path must never be deleted, so the parent and the entry metadata are checked
/// first (the same guard the TUI applies in `tui::app::add_project`).
fn remove_clone_dir(path: &Path, root: &Path) -> Result<()> {
    if path.parent() != Some(root) {
        bail!(
            "refusing to delete {}: it is not a direct child of {}",
            path.display(),
            root.display()
        );
    }
    match std::fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_symlink() => {
            bail!("refusing to delete symlinked clone path {}", path.display());
        }
        Ok(metadata) if !metadata.is_dir() => {
            bail!("clone path {} is not a directory", path.display());
        }
        Ok(_) => {}
        Err(err) => {
            return Err(err).with_context(|| format!("failed to inspect {}", path.display()));
        }
    }
    std::fs::remove_dir_all(path)
        .with_context(|| format!("failed to delete clone {}", path.display()))
}

/// Why strict mode must reject a clone after the scan, if it must.
///
/// High findings are dangerous, and a truncated scan cannot prove the
/// repository is safe, so both fail closed.
fn strict_rejection(report: &RepoReport) -> Option<String> {
    if report.truncated {
        return Some(format!(
            "clone deleted: strict mode aborts because the scan stopped after {} entries; \
             cannot prove the repository is safe",
            report.entries_scanned
        ));
    }
    report.has_high_findings().then(|| {
        "clone deleted: strict mode aborts on high repository findings (see the report with a \
         non-strict run)"
            .to_string()
    })
}

#[allow(clippy::too_many_arguments)]
fn clone_project_command(
    config: &Config,
    url: &str,
    name: Option<&str>,
    vm: Option<String>,
    solo: bool,
    strict: bool,
    yes: bool,
    json: bool,
) -> Result<i32> {
    // Best-effort label for failures that happen before a name is validated.
    let name_hint = name
        .map(str::to_string)
        .or_else(|| project::derive_name(url));
    clone_command_result(
        run_clone_command(config, url, name, vm, solo, strict, yes, json),
        name_hint.as_deref(),
        json,
    )
}

#[allow(clippy::too_many_arguments)]
fn run_clone_command(
    config: &Config,
    url: &str,
    name: Option<&str>,
    vm: Option<String>,
    solo: bool,
    strict: bool,
    yes: bool,
    json: bool,
) -> Result<i32> {
    let name = match name {
        Some(name) => name.to_string(),
        None => project::derive_name(url).with_context(|| {
            format!(
                "cannot derive a project name from '{}'; pass --name <NAME>",
                project::redact_clone_url(url)
            )
        })?,
    };
    let engine = SecurityEngine::new(config.security);
    let plan = project::plan_clone(&config.projects_root, url, &name, &engine)?;
    let warned = plan.inspection.decision == Decision::Warn;
    if warned && !json {
        eprintln!("Security review before cloning:");
        for finding in &plan.inspection.findings {
            eprintln!(
                "  [{}] {}: {}",
                finding.severity.label(),
                finding.rule,
                finding.title
            );
            if !finding.description.is_empty() {
                eprintln!("        {}", finding.description);
            }
        }
    }
    if strict && warned {
        bail!("clone refused: strict mode aborts on a security warning (nothing was cloned)");
    }

    let outcome = project::execute_clone(&plan)?;
    let report = &outcome.report;
    if strict && let Some(message) = strict_rejection(report) {
        remove_clone_dir(&outcome.path, &config.projects_root)?;
        if json {
            return clone_failure_json(Some(&name), message, Some(report));
        }
        bail!("{message}");
    }
    if !json && (!report.findings.is_empty() || report.truncated) {
        print_clone_report(report);
    }

    let mut keep = true;
    if !json
        && !yes
        && should_prompt(json)
        && (warned || report.truncated || !report.findings.is_empty())
    {
        loop {
            match prompt_clone_choice()? {
                CloneChoice::Keep => break,
                CloneChoice::Delete => {
                    keep = false;
                    break;
                }
                CloneChoice::Report => {
                    print_clone_report(report);
                }
            }
        }
    }
    if !keep {
        remove_clone_dir(&outcome.path, &config.projects_root)?;
        if json {
            print_clone_json(&CloneJson::new(
                Some(&name),
                Some(&outcome.path),
                None,
                false,
                Some(report),
                None,
            ))?;
        } else {
            println!("Deleted clone {}.", outcome.path.display());
        }
        return Ok(0);
    }

    let entry = register_project(config, &name, &outcome.path, None)?;
    let selected = select_vm_for_new_project(
        config,
        &entry,
        config.harness,
        vm,
        solo,
        "hegn project clone",
        json,
    )?;
    if json {
        print_clone_json(&CloneJson::new(
            Some(&entry.name),
            Some(&outcome.path),
            selected.as_ref().map(|vm| vm.name.clone()),
            true,
            Some(report),
            None,
        ))?;
    } else {
        println!("Cloned {} into {}", name, outcome.path.display());
        if let Some(vm) = &selected {
            println!("  vm   {}", vm.name);
        } else {
            println!("Next: hegn project assign {} --vm <name>", entry.name);
        }
    }
    Ok(0)
}

fn print_clone_report(report: &RepoReport) {
    if report.findings.is_empty() {
        println!("Repository scan: no findings.");
    } else {
        println!("Repository scan:");
        for finding in &report.findings {
            println!(
                "  {:<8} {:<22} {}",
                finding.severity.label(),
                finding.rule,
                finding.title
            );
            if !finding.detail.is_empty() {
                println!("           {}", finding.detail);
            }
        }
        if !report.large_files.is_empty() {
            println!("  largest files:");
            for (path, size) in &report.large_files {
                println!(
                    "    {} ({})",
                    path.display(),
                    hegn_shared::text::human_bytes(*size)
                );
            }
        }
    }
    if let Some(warning) = report.truncation_warning() {
        println!("warning: {warning}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::config;
    use crate::{Cli, Commands};
    use chrono::Utc;
    use clap::Parser;
    use hegn_security::Severity;
    use std::path::PathBuf;
    use std::process::Command;

    fn entry(name: &str, path: &Path) -> ProjectEntry {
        ProjectEntry {
            name: name.into(),
            path: path.canonicalize().unwrap(),
            vm: None,
            read_only: false,
            kind: ProjectKind::External,
            parent: None,
            managed: false,
            hidden: false,
            created_at: Utc::now(),
        }
    }

    fn git_ok(dir: &Path, args: &[&str]) -> String {
        let output = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).trim().to_string()
    }

    fn repo(config: &Config, name: &str) -> PathBuf {
        let path = config.projects_root.join(name);
        std::fs::create_dir_all(&path).unwrap();
        git_ok(&path, &["init", "--quiet"]);
        git_ok(&path, &["config", "user.email", "test@example.com"]);
        git_ok(&path, &["config", "user.name", "Test"]);
        std::fs::write(path.join("README.md"), format!("# {name}\n")).unwrap();
        git_ok(&path, &["add", "."]);
        git_ok(&path, &["commit", "--quiet", "-m", "initial"]);
        path
    }

    #[test]
    fn project_checkpoint_creates_a_branch_with_the_label() {
        let (_dir, config) = config();
        let path = repo(&config, "demo");
        let code = project_command(
            ProjectCommands::Checkpoint {
                project: path.display().to_string(),
                label: "manual".into(),
            },
            config,
            true,
        )
        .unwrap();
        assert_eq!(code, 0);
        let branches = git_ok(&path, &["branch", "--list", "hegn/checkpoint-*"]);
        assert!(
            branches.contains("hegn/checkpoint-") && branches.contains("manual"),
            "{branches}"
        );
    }

    #[test]
    fn project_create_can_create_a_solo_vm_without_writing_profile_metadata() {
        let (_dir, config) = config();
        let code = project_command(
            ProjectCommands::Create {
                name: "demo".into(),
                template: None,
                vm: None,
                solo: true,
            },
            config.clone(),
            true,
        )
        .unwrap();
        assert_eq!(code, 0);
        let project = config.projects_root.join("demo");
        assert!(!project.join(project::PROJECT_META_FILE).exists());
        let meta = project::read_meta(&project);
        assert!(meta.harness.is_none());
        assert!(meta.packages.is_empty());
        assert!(meta.template.is_none());
        let registry = ProjectRegistry::load(&config.state_dir).unwrap();
        assert_eq!(registry.get("demo").unwrap().vm.as_deref(), Some("demo"));
        assert_eq!(
            VmStore::new(&config).load("demo").unwrap().harness,
            config.harness
        );
    }

    #[test]
    fn project_create_without_a_vm_fails_closed_when_non_interactive() {
        let (_dir, config) = config();
        let err = project_command(
            ProjectCommands::Create {
                name: "demo".into(),
                template: None,
                vm: None,
                solo: false,
            },
            config,
            true,
        )
        .unwrap_err()
        .to_string();
        assert!(err.contains("--solo"), "{err}");
    }

    #[test]
    fn project_delete_without_a_file_policy_fails_closed_in_json_mode() {
        // `--json` behaves exactly like a non-TTY stdin, so the second gate
        // bails before prompting no matter which terminal runs the tests.
        let (_dir, config) = config();
        let project = config.projects_root.join("demo");
        std::fs::create_dir_all(&project).unwrap();
        std::fs::write(project.join("README.md"), b"demo").unwrap();
        let err = project_command(
            ProjectCommands::Delete {
                project: "demo".into(),
                delete_files: false,
                keep_files: false,
                yes: true,
            },
            config,
            true,
        )
        .unwrap_err()
        .to_string();
        assert!(err.contains("--delete-files"), "{err}");
        assert!(err.contains("--keep-files"), "{err}");
    }

    #[test]
    fn project_delete_without_yes_fails_closed_in_json_mode() {
        // This is the gate that used to prompt on a TTY even with `--json`.
        let (_dir, config) = config();
        let project = config.projects_root.join("demo");
        std::fs::create_dir_all(&project).unwrap();
        let err = project_command(
            ProjectCommands::Delete {
                project: "demo".into(),
                delete_files: false,
                keep_files: false,
                yes: false,
            },
            config,
            true,
        )
        .unwrap_err()
        .to_string();
        assert!(err.contains("--yes"), "{err}");
    }

    #[test]
    fn project_import_creates_a_picker_symlink_and_assigns_to_a_vm() {
        let (dir, config) = config();
        VmStore::new(&config)
            .save(&VmConfig::from_config(&config, "rust", None))
            .unwrap();
        let source = dir.path().join("outside/demo");
        std::fs::create_dir_all(&source).unwrap();
        let code = project_command(
            ProjectCommands::Import {
                path: source.clone(),
                name: None,
                vm: Some("rust".into()),
                solo: false,
            },
            config.clone(),
            true,
        )
        .unwrap();
        assert_eq!(code, 0);
        let link = config.projects_root.join("demo");
        assert!(
            std::fs::symlink_metadata(&link)
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert_eq!(link.canonicalize().unwrap(), source.canonicalize().unwrap());
        let registry = ProjectRegistry::load(&config.state_dir).unwrap();
        let entry = registry.get("demo").unwrap();
        assert_eq!(entry.vm.as_deref(), Some("rust"));
    }

    #[test]
    fn project_clone_parses_flags_and_rejects_conflicting_modes() {
        let cli = Cli::try_parse_from([
            "hegn",
            "project",
            "clone",
            "https://example.com/demo.git",
            "--name",
            "demo",
            "--vm",
            "rust",
        ])
        .unwrap();
        match cli.command {
            Some(Commands::Project {
                command:
                    ProjectCommands::Clone {
                        url,
                        name,
                        vm,
                        solo,
                        strict,
                        yes,
                    },
            }) => {
                assert_eq!(url, "https://example.com/demo.git");
                assert_eq!(name.as_deref(), Some("demo"));
                assert_eq!(vm.as_deref(), Some("rust"));
                assert!(!solo && !strict && !yes);
            }
            other => panic!("unexpected {other:?}"),
        }

        assert!(
            Cli::try_parse_from([
                "hegn",
                "project",
                "clone",
                "https://example.com/demo.git",
                "--strict",
                "--yes"
            ])
            .is_err(),
            "--strict and --yes must conflict"
        );
        assert!(
            Cli::try_parse_from([
                "hegn",
                "project",
                "clone",
                "https://example.com/demo.git",
                "--vm",
                "rust",
                "--solo"
            ])
            .is_err(),
            "--vm and --solo must conflict"
        );
    }

    #[test]
    fn clone_choices_parse_keep_delete_and_report() {
        for input in ["", "k", "KEEP", " y "] {
            assert_eq!(parse_clone_choice(input), Some(CloneChoice::Keep));
        }
        for input in ["d", "DELETE", "remove"] {
            assert_eq!(parse_clone_choice(input), Some(CloneChoice::Delete));
        }
        for input in ["r", "Report", "show"] {
            assert_eq!(parse_clone_choice(input), Some(CloneChoice::Report));
        }
        assert_eq!(parse_clone_choice("maybe"), None);
    }

    fn clone_report() -> RepoReport {
        RepoReport {
            findings: vec![hegn_project::ScanFinding {
                severity: Severity::High,
                rule: "git_hook",
                title: ".git/hooks/post-checkout".into(),
                detail: "runs on every git command".into(),
            }],
            large_files: vec![(PathBuf::from("/home/user/projects/demo/big.bin"), 1 << 30)],
            entries_scanned: 42,
            truncated: true,
        }
    }

    #[test]
    fn clone_json_payloads_share_one_schema_for_every_outcome() {
        let report = clone_report();
        let kept = CloneJson::new(
            Some("demo"),
            Some(Path::new("/home/user/projects/demo")),
            Some("rust".into()),
            true,
            Some(&report),
            None,
        );
        let dropped = CloneJson::new(
            Some("demo"),
            Some(Path::new("/home/user/projects/demo")),
            None,
            false,
            Some(&report),
            None,
        );
        let failed = CloneJson::new(
            Some("demo"),
            None,
            None,
            false,
            None,
            Some("git clone failed: nope".into()),
        );

        let expected = [
            "entries_scanned",
            "error",
            "findings",
            "kept",
            "large_files",
            "name",
            "ok",
            "path",
            "truncated",
            "vm",
        ];
        for payload in [&kept, &dropped, &failed] {
            let value = serde_json::to_value(payload).unwrap();
            let object = value.as_object().expect("a JSON object");
            let mut keys: Vec<&str> = object.keys().map(String::as_str).collect();
            keys.sort_unstable();
            assert_eq!(keys, expected, "{value}");
        }

        let dropped = serde_json::to_value(&dropped).unwrap();
        assert_eq!(dropped["ok"], true);
        assert_eq!(dropped["kept"], false);
        assert_eq!(dropped["vm"], serde_json::Value::Null);
        assert_eq!(dropped["findings"].as_array().unwrap().len(), 1);
        assert_eq!(dropped["large_files"].as_array().unwrap().len(), 1);
        assert_eq!(dropped["truncated"], true);
        assert_eq!(dropped["entries_scanned"], 42);
        assert_eq!(dropped["large_files"][0][0], "big.bin");
        assert_eq!(dropped["large_files"][0][1], 1 << 30);
        assert!(
            !dropped["large_files"].to_string().contains("/home/"),
            "large_files must stay repository-relative: {}",
            dropped["large_files"]
        );

        // A payload without a repository root still never quotes a host path.
        let without_root = CloneJson::new(
            Some("demo"),
            None,
            None,
            false,
            Some(&report),
            Some("clone deleted".into()),
        );
        assert_eq!(
            serde_json::to_value(&without_root).unwrap()["large_files"][0][0],
            "big.bin"
        );

        let failed = serde_json::to_value(&failed).unwrap();
        assert_eq!(failed["ok"], false);
        assert_eq!(failed["kept"], false);
        assert_eq!(failed["path"], serde_json::Value::Null);
        assert!(failed["findings"].as_array().unwrap().is_empty());
        assert!(failed["large_files"].as_array().unwrap().is_empty());
        assert_eq!(failed["error"], "git clone failed: nope");
    }

    #[test]
    fn strict_mode_fails_closed_on_a_truncated_scan() {
        let truncated = RepoReport {
            truncated: true,
            entries_scanned: 100_000,
            ..RepoReport::default()
        };
        let message = strict_rejection(&truncated).expect("a truncated scan must reject");
        assert!(
            message.contains("scan stopped after 100000 entries"),
            "{message}"
        );
        assert!(
            message.contains("cannot prove the repository is safe"),
            "{message}"
        );

        assert!(strict_rejection(&clone_report()).is_some());
        assert_eq!(strict_rejection(&RepoReport::default()), None);
    }

    #[test]
    fn clone_deletion_refuses_symlinks_and_paths_outside_the_root() {
        let (dir, config) = config();
        let outside = dir.path().join("outside");
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(outside.join("keep-me"), b"keep").unwrap();
        let link = config.projects_root.join("linked");
        std::os::unix::fs::symlink(&outside, &link).unwrap();

        let err = remove_clone_dir(&link, &config.projects_root)
            .unwrap_err()
            .to_string();
        assert!(err.contains("symlink"), "{err}");
        assert!(
            outside.join("keep-me").is_file(),
            "a symlinked clone must never be followed"
        );

        let nested = config.projects_root.join("nested/demo");
        std::fs::create_dir_all(&nested).unwrap();
        let err = remove_clone_dir(&nested, &config.projects_root)
            .unwrap_err()
            .to_string();
        assert!(err.contains("direct child"), "{err}");

        let real = config.projects_root.join("real");
        std::fs::create_dir_all(&real).unwrap();
        std::fs::write(real.join("file"), b"x").unwrap();
        remove_clone_dir(&real, &config.projects_root).unwrap();
        assert!(!real.exists());
    }

    #[test]
    fn clone_failures_are_json_and_non_zero_in_json_mode_but_plain_text_otherwise() {
        let failure = || -> Result<i32> { Err(anyhow::anyhow!("clone refused: strict mode")) };

        let code = clone_command_result(failure(), Some("demo"), true).unwrap();
        assert_eq!(code, 1, "json mode must still exit non-zero");
        let payload = CloneJson::new(
            Some("demo"),
            None,
            None,
            false,
            None,
            Some(format!("{:#}", failure().unwrap_err())),
        );
        assert!(!payload.ok);
        assert!(serde_json::to_value(&payload).unwrap().is_object());

        let err = clone_command_result(failure(), Some("demo"), false).unwrap_err();
        assert_eq!(
            format!("{err:#}"),
            "clone refused: strict mode",
            "text mode keeps the original wording"
        );
    }

    #[test]
    fn project_clone_reports_plan_failures_per_mode() {
        let (_dir, config) = config();
        // A pre-existing target makes `plan_clone` fail before any network use.
        std::fs::create_dir_all(config.projects_root.join("demo")).unwrap();
        let command = || ProjectCommands::Clone {
            url: "https://example.com/demo.git".into(),
            name: Some("demo".into()),
            vm: None,
            solo: false,
            strict: false,
            yes: true,
        };

        let code = project_command(command(), config.clone(), true).unwrap();
        assert_eq!(code, 1, "json mode returns a failure exit code");

        let err = project_command(command(), config, false).unwrap_err();
        assert!(err.to_string().contains("already exists"), "{err}");
    }

    #[test]
    fn project_import_parses_and_rejects_unsafe_sources() {
        let (_dir, config) = config();
        let cli = Cli::try_parse_from([
            "hegn",
            "project",
            "import",
            "/tmp/example",
            "--name",
            "x",
            "--solo",
        ])
        .unwrap();
        match cli.command {
            Some(Commands::Project {
                command:
                    ProjectCommands::Import {
                        path,
                        name,
                        vm,
                        solo,
                    },
            }) => {
                assert_eq!(path, PathBuf::from("/tmp/example"));
                assert_eq!(name.as_deref(), Some("x"));
                assert!(vm.is_none());
                assert!(solo);
            }
            other => panic!("unexpected {other:?}"),
        }
        assert!(hegn_project::import_project_for_config(&config, Path::new("/"), None).is_err());
    }

    #[test]
    fn project_delete_keeps_or_removes_files_and_can_be_restored() {
        let (_dir, config) = config();
        let project = config.projects_root.join("demo");
        std::fs::create_dir_all(&project).unwrap();
        std::fs::write(project.join("README.md"), b"demo").unwrap();

        let code = project_command(
            ProjectCommands::Delete {
                project: "demo".into(),
                delete_files: false,
                keep_files: true,
                yes: true,
            },
            config.clone(),
            true,
        )
        .unwrap();
        assert_eq!(code, 0);
        assert!(project.join("README.md").is_file(), "files must be kept");
        let store = hegn_project::state::StateStore::load(config.state_dir.join("state.json"));
        assert!(store.is_hidden(&project));

        let code = project_command(
            ProjectCommands::Restore {
                project: "demo".into(),
            },
            config.clone(),
            true,
        )
        .unwrap();
        assert_eq!(code, 0);
        let store = hegn_project::state::StateStore::load(config.state_dir.join("state.json"));
        assert!(!store.is_hidden(&project));

        let code = project_command(
            ProjectCommands::Delete {
                project: "demo".into(),
                delete_files: true,
                keep_files: false,
                yes: true,
            },
            config,
            true,
        )
        .unwrap();
        assert_eq!(code, 0);
        assert!(!project.exists());
    }

    #[test]
    fn project_delete_never_follows_an_import_link() {
        let (dir, config) = config();
        let source = dir.path().join("outside/demo");
        std::fs::create_dir_all(&source).unwrap();
        std::fs::write(source.join("README.md"), b"demo").unwrap();
        project_command(
            ProjectCommands::Import {
                path: source.clone(),
                name: None,
                vm: None,
                solo: true,
            },
            config.clone(),
            true,
        )
        .unwrap();
        let link = config.projects_root.join("demo");

        assert!(
            resolve_picker_entry(&config, &source.display().to_string()).is_err(),
            "deletion must only target picker entries"
        );
        project_command(
            ProjectCommands::Delete {
                project: "demo".into(),
                delete_files: true,
                keep_files: false,
                yes: true,
            },
            config,
            true,
        )
        .unwrap();
        assert!(!link.exists());
        assert!(source.join("README.md").is_file());
    }

    #[test]
    fn project_create_rejects_a_missing_template() {
        let (_dir, config) = config();
        let err = project_command(
            ProjectCommands::Create {
                name: "demo".into(),
                template: Some(PathBuf::from("/definitely/missing/AGENTS.md")),
                vm: None,
                solo: true,
            },
            config,
            false,
        )
        .unwrap_err();
        assert!(err.to_string().contains("does not exist"), "{err}");
    }

    #[test]
    fn project_fork_dispatches_a_clone_in_a_real_repository() {
        let (_dir, config) = config();
        VmStore::new(&config)
            .save(&VmConfig::from_config(&config, "rust", None))
            .unwrap();
        let parent = repo(&config, "parser");
        ProjectRegistry::load(&config.state_dir)
            .unwrap()
            .upsert(entry("parser", &parent))
            .unwrap();
        assign_project(&config, "parser", "rust", false).unwrap();

        let code = project_command(
            ProjectCommands::Fork {
                parent: "parser".into(),
                name: Some("parser-fix".into()),
                mode: ForkModeArg::Clone,
                target: None,
            },
            config.clone(),
            true,
        )
        .unwrap();
        assert_eq!(code, 0);
        let registry = ProjectRegistry::load(&config.state_dir).unwrap();
        let clone = registry.get("parser-fix").unwrap();
        assert_eq!(clone.kind, ProjectKind::Clone);
        assert!(clone.managed);
        assert_eq!(clone.vm.as_deref(), Some("rust"));
        assert_eq!(clone.parent.as_deref(), Some("parser"));
        assert!(clone.path.join(".git").is_dir());
        assert!(parent.join("README.md").is_file());
    }

    #[test]
    fn project_delete_removes_a_managed_clone_without_touching_the_parent() {
        let (_dir, config) = config();
        VmStore::new(&config)
            .save(&VmConfig::from_config(&config, "rust", None))
            .unwrap();
        let parent = repo(&config, "parser");
        ProjectRegistry::load(&config.state_dir)
            .unwrap()
            .upsert(entry("parser", &parent))
            .unwrap();
        assign_project(&config, "parser", "rust", false).unwrap();
        project_command(
            ProjectCommands::Fork {
                parent: "parser".into(),
                name: Some("parser-fix".into()),
                mode: ForkModeArg::Clone,
                target: None,
            },
            config.clone(),
            true,
        )
        .unwrap();

        let code = project_command(
            ProjectCommands::Delete {
                project: "parser-fix".into(),
                delete_files: true,
                keep_files: false,
                yes: true,
            },
            config.clone(),
            true,
        )
        .unwrap();
        assert_eq!(code, 0);
        assert!(parent.join("README.md").is_file());
        assert!(config.vms_dir.join("rust").is_dir(), "the VM must survive");
        assert!(
            ProjectRegistry::load(&config.state_dir)
                .unwrap()
                .get("parser-fix")
                .is_none()
        );
    }
}
