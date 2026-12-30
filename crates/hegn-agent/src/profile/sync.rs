//! Materialize the profile bundle for a VM and sync skills in both
//! directions.
//!
//! Skills are always copied: the guest target links to the per-VM copy,
//! never to the host directory. Symlinks and special files are skipped in both
//! directions so a poisoned guest cannot redirect host writes.

use std::ffi::OsStr;
use std::fs;
use std::io::{Read, Seek};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::Path;

use anyhow::{Context, Result, bail};

use hegn_config::vm::VmConfig;
use hegn_config::{Config, Harness};

use super::PROFILE_VERSION;
use super::fs::{
    DirFd, EntryKind, copy_file_private, copy_open_source_to_file, ensure_real_dir, remove_path,
    repaired_warning, temporary_name,
};
use super::model::{ProfilePlan, ProfileShare, SyncBackReport, SyncReport};
use super::store::{ProfileLayout, ProfileState, ProfileStore, StoredFile, StoredSkill};
use super::validate::expand_home;

/// What `prepare` should do with existing per-VM skill copies.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Refresh {
    /// Re-copy configuration files, keep existing skill copies.
    Start,
    /// Merge host changes into the existing skill copies.
    Skills,
}

/// Build the profile payload for a VM start.
pub fn prepare_for_start(config: &Config, vm: &VmConfig) -> Result<ProfilePlan> {
    materialize(config, vm, Refresh::Start)
}

/// Copy host skill changes into an existing per-VM bundle.
///
/// Host files win for files they contain; guest-only files are preserved. The
/// guest target is a link to this bundle, so a running VM sees the new files
/// immediately.
pub fn sync_skills(config: &Config, vm: &VmConfig) -> Result<SyncReport> {
    let store = ProfileStore::new(config);
    let resolved = store.resolve(vm)?;
    let configs = resolved.configs();
    let profile = resolved.profile;
    let mut report = SyncReport {
        vm: vm.name.clone(),
        harness: vm.harness,
        sources: 0,
        copied_files: 0,
        warnings: resolved.warnings,
    };
    let layout = ProfileLayout::new(config, vm)?;
    let mut state = layout
        .load_state()
        .filter(|state| state.harness == vm.harness)
        .unwrap_or_else(|| ProfileState {
            version: PROFILE_VERSION,
            harness: vm.harness,
            profiles: configs.clone(),
            files: Vec::new(),
            skills: Vec::new(),
        });
    state.profiles = configs;
    let previous_skills = state.skills.clone();
    state.skills.clear();
    // Open the guest-writable bundle root and descend component-by-component
    // via DirFd (`O_NOFOLLOW`) so a guest-planted `bundle/skills` symlink or
    // live TOCTOU race can never redirect host writes outside the VM bundle.
    if super::fs::ensure_usable_dir(&layout.bundle_dir)? {
        report
            .warnings
            .push(super::fs::repaired_warning(&layout.bundle_dir));
    }
    let bundle_fd = DirFd::open_source_root(&layout.bundle_dir)?;
    bundle_fd.ensure_real_dir_at(OsStr::new(super::CONTROL_DIR))?;
    let skills_fd = bundle_fd.ensure_real_dir_at(OsStr::new("skills"))?;
    for skill in profile.skills.iter() {
        let source = expand_home(&skill.source);
        if !source.is_dir() {
            report
                .warnings
                .push(format!("skill source {} is missing", source.display()));
            let bundle = skill_bundle_id(&source, &skill.target);
            if matches!(
                skills_fd.kind_at(OsStr::new(&bundle))?,
                Some(EntryKind::Dir)
            ) && let Some(previous) = previous_skills.iter().find(|s| s.bundle == bundle)
            {
                state.skills.push(previous.clone());
            }
            continue;
        }
        report.sources += 1;
        let bundle = skill_bundle_id(&source, &skill.target);
        let dest_fd = skills_fd.ensure_real_dir_at(OsStr::new(&bundle))?;
        let (copied, mut warnings) = merge_tree_fd(&source, &dest_fd)?;
        report.copied_files += copied;
        report.warnings.append(&mut warnings);
        upsert_skill(&mut state, &source, &skill.target, &bundle, skill.sync_back);
    }
    report.warnings.append(&mut layout.save(&state, &profile)?);
    Ok(report)
}

/// Copy changed and new skill files from the VM bundle back to the host.
///
/// Only regular files are copied. Symlinks and special files are skipped, so a
/// poisoned guest cannot redirect a host write outside the configured skill
/// directory.
pub fn sync_skills_back(config: &Config, vm: &VmConfig, dry_run: bool) -> Result<SyncBackReport> {
    let layout = ProfileLayout::new(config, vm)?;
    let state = layout.load_state().with_context(|| {
        format!(
            "VM '{}' has no profile copy yet; start it once or run `hegn skills sync {}`",
            vm.name, vm.name
        )
    })?;
    if state.harness != vm.harness {
        bail!(
            "VM '{}' has a profile copy for harness '{}' but is configured for '{}'; \
             start it once to rebuild the profile",
            vm.name,
            state.harness.map(Harness::label).unwrap_or("none"),
            vm.harness.map(Harness::label).unwrap_or("none")
        );
    }
    let mut report = SyncBackReport {
        vm: vm.name.clone(),
        harness: state.harness,
        copied_files: 0,
        skipped_files: 0,
        dry_run,
        warnings: Vec::new(),
    };
    let bundle_fd = DirFd::open_source_root(&layout.bundle_dir)?;
    let skills_fd = match bundle_fd.kind_at(OsStr::new("skills"))? {
        Some(EntryKind::Dir) => Some(bundle_fd.open_dir_at(OsStr::new("skills"))?),
        _ => None,
    };
    for skill in &state.skills {
        if !skill.sync_back {
            continue;
        }
        let bundle_path = layout.skills_dir().join(&skill.bundle);
        let Some(skills_fd) = &skills_fd else {
            report.warnings.push(format!(
                "refusing skill copy {} (not a real directory)",
                bundle_path.display()
            ));
            continue;
        };
        let source_fd = match skills_fd.kind_at(OsStr::new(&skill.bundle))? {
            Some(EntryKind::Dir) => skills_fd.open_dir_at(OsStr::new(&skill.bundle))?,
            _ => {
                report.warnings.push(format!(
                    "refusing skill copy {} (not a real directory)",
                    bundle_path.display()
                ));
                continue;
            }
        };
        let destination = expand_home(&skill.source);
        if dry_run {
            let dest_fd = DirFd::open_root(&destination).ok();
            copy_back_entries_dry(&source_fd, dest_fd.as_ref(), &destination, &mut report)?;
        } else {
            ensure_backup_root(&destination)?;
            let root = DirFd::open_root(&destination)?;
            copy_back_entries(&source_fd, &root, &mut report)?;
        }
    }
    Ok(report)
}

/// The source root may be a symlink; only descendants are no-follow.
fn ensure_backup_root(destination: &Path) -> Result<()> {
    if destination.exists() {
        return Ok(());
    }
    fs::create_dir_all(destination)
        .with_context(|| format!("failed to create {}", destination.display()))?;
    fs::set_permissions(destination, fs::Permissions::from_mode(0o700))
        .with_context(|| format!("failed to secure {}", destination.display()))?;
    Ok(())
}

fn copy_back_entries(
    source: &DirFd,
    destination: &DirFd,
    report: &mut SyncBackReport,
) -> Result<()> {
    let mut wrote_any = false;
    for name in source.entries()? {
        let from = source.path().join(&name);
        match source.kind_at(&name)? {
            Some(EntryKind::Symlink) => {
                report.warnings.push(format!(
                    "skipped symlink {} (only regular files are synced back)",
                    from.display()
                ));
                report.skipped_files += 1;
            }
            Some(EntryKind::Dir) => {
                if matches!(destination.kind_at(&name)?, Some(EntryKind::Symlink)) {
                    bail!(
                        "refusing symlinked profile directory {}",
                        destination.path().join(&name).display()
                    );
                }
                let child_source = source.open_dir_at(&name)?;
                let child_destination = destination
                    .create_dir_at(&name)
                    .with_context(|| format!("failed to secure destination {name:?}"))?;
                copy_back_entries(&child_source, &child_destination, report)?;
            }
            Some(EntryKind::File) => {
                match destination.kind_at(&name)? {
                    Some(EntryKind::Symlink) => {
                        report.warnings.push(format!(
                            "refusing to replace host symlink {}",
                            destination.path().join(&name).display()
                        ));
                        report.skipped_files += 1;
                        continue;
                    }
                    Some(EntryKind::Dir) => {
                        report.warnings.push(format!(
                            "destination {} is a directory; skipping file",
                            destination.path().join(&name).display()
                        ));
                        report.skipped_files += 1;
                        continue;
                    }
                    _ => {}
                }
                let mut input = source.open_file_read_at(&name)?;
                if same_contents_at(destination, &name, &mut input)? {
                    report.skipped_files += 1;
                    continue;
                }
                input.seek(std::io::SeekFrom::Start(0))?;
                report.copied_files += 1;
                let tmp_name = temporary_name();
                let mut output = destination.create_file_at(OsStr::new(&tmp_name))?;
                let result = (|| -> Result<()> {
                    let metadata = copy_open_source_to_file(&mut input, &mut output)?;
                    output.sync_all()?;
                    // Never propagate guest-controlled group/other mode bits (0o055).
                    let mode = (metadata.permissions().mode() & 0o700) | 0o600;
                    output.set_permissions(fs::Permissions::from_mode(mode))?;
                    destination.rename_at(OsStr::new(&tmp_name), &name)?;
                    Ok(())
                })();
                drop(output);
                if result.is_err() {
                    let _ = destination.unlink_at(OsStr::new(&tmp_name));
                }
                result?;
                wrote_any = true;
            }
            None => {
                report
                    .warnings
                    .push(format!("skipped vanished entry {}", from.display()));
                report.skipped_files += 1;
            }
            Some(EntryKind::Other) => {
                report.warnings.push(format!(
                    "skipped special file {} (only regular files are synced back)",
                    from.display()
                ));
                report.skipped_files += 1;
            }
        }
    }
    if wrote_any {
        destination.sync()?;
    }
    Ok(())
}

/// Read-only descriptor-relative walk used by `--dry-run`; it never creates or
/// replaces anything and never follows guest symlinks or reads full files into RAM.
fn copy_back_entries_dry(
    source: &DirFd,
    destination: Option<&DirFd>,
    dest_path: &Path,
    report: &mut SyncBackReport,
) -> Result<()> {
    for name in source.entries()? {
        let from = source.path().join(&name);
        let to = dest_path.join(&name);
        match source.kind_at(&name)? {
            Some(EntryKind::Symlink) => {
                report.warnings.push(format!(
                    "skipped symlink {} (only regular files are synced back)",
                    from.display()
                ));
                report.skipped_files += 1;
            }
            Some(EntryKind::Dir) => {
                let child_dest = if let Some(dest) = destination {
                    match dest.kind_at(&name)? {
                        Some(EntryKind::Symlink) => {
                            bail!("refusing symlinked profile directory {}", to.display());
                        }
                        Some(EntryKind::Dir) => Some(dest.open_dir_at(&name)?),
                        _ => None,
                    }
                } else {
                    None
                };
                let child_source = source.open_dir_at(&name)?;
                copy_back_entries_dry(&child_source, child_dest.as_ref(), &to, report)?;
            }
            Some(EntryKind::File) => {
                if let Some(dest) = destination {
                    match dest.kind_at(&name)? {
                        Some(EntryKind::Symlink) => {
                            report
                                .warnings
                                .push(format!("refusing to replace host symlink {}", to.display()));
                            report.skipped_files += 1;
                            continue;
                        }
                        Some(EntryKind::Dir) => {
                            report.warnings.push(format!(
                                "destination {} is a directory; skipping file",
                                to.display()
                            ));
                            report.skipped_files += 1;
                            continue;
                        }
                        Some(EntryKind::File) => {
                            let mut input = source.open_file_read_at(&name)?;
                            if same_contents_at(dest, &name, &mut input)? {
                                report.skipped_files += 1;
                                continue;
                            }
                        }
                        _ => {}
                    }
                }
                report.copied_files += 1;
            }
            None => {
                report
                    .warnings
                    .push(format!("skipped vanished entry {}", from.display()));
                report.skipped_files += 1;
            }
            Some(EntryKind::Other) => {
                report.warnings.push(format!(
                    "skipped special file {} (only regular files are synced back)",
                    from.display()
                ));
                report.skipped_files += 1;
            }
        }
    }
    Ok(())
}

fn same_contents_at(destination: &DirFd, name: &OsStr, source: &mut fs::File) -> Result<bool> {
    let Ok(mut existing) = destination.open_file_read_at(name) else {
        return Ok(false);
    };
    let existing_meta = existing.metadata()?;
    let source_meta = source.metadata()?;
    if !existing_meta.is_file()
        || !source_meta.is_file()
        || existing_meta.len() != source_meta.len()
    {
        return Ok(false);
    }
    let mut left = [0u8; 64 * 1024];
    let mut right = [0u8; 64 * 1024];
    loop {
        let left_read = existing.read(&mut left)?;
        let right_read = source.read(&mut right)?;
        if left_read != right_read || left[..left_read] != right[..right_read] {
            return Ok(false);
        }
        if left_read == 0 {
            return Ok(true);
        }
    }
}

fn materialize(config: &Config, vm: &VmConfig, refresh: Refresh) -> Result<ProfilePlan> {
    let store = ProfileStore::new(config);
    let resolved = store.resolve(vm)?;
    let configs = resolved.configs();
    let profile = resolved.profile;
    let layout = ProfileLayout::new(config, vm)?;
    let previous = layout
        .load_state()
        .filter(|state| state.harness == vm.harness);
    let mut state = if refresh == Refresh::Skills {
        previous.clone()
    } else {
        None
    }
    .unwrap_or_else(|| ProfileState {
        version: PROFILE_VERSION,
        harness: vm.harness,
        profiles: configs.clone(),
        files: Vec::new(),
        skills: Vec::new(),
    });
    state.profiles = configs.clone();
    let mut plan = ProfilePlan {
        packages: profile.packages.clone(),
        share: None,
        warnings: resolved.warnings,
    };

    if refresh == Refresh::Start {
        // Configuration files are refreshed from the host on every start. The
        // previous bundle is discarded so deleted files disappear from the
        // guest copy as well.
        if layout.reset_files()? {
            plan.warnings.push(repaired_warning(&layout.files_dir()));
        }
        state.files.clear();
        for (index, file) in profile.files.iter().enumerate() {
            let source = expand_home(&file.source);
            let metadata = match fs::metadata(&source) {
                Ok(metadata) => metadata,
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                    plan.warnings
                        .push(format!("file source {} is missing", source.display()));
                    continue;
                }
                Err(err) => {
                    return Err(err)
                        .with_context(|| format!("failed to inspect {}", source.display()));
                }
            };
            let bundle = index.to_string();
            let dest = layout.files_dir().join(&bundle);
            let (kind, mode) = if metadata.is_dir() {
                ("d", file.mode.clone().unwrap_or_else(|| "0700".into()))
            } else if metadata.is_file() {
                ("f", file.mode.clone().unwrap_or_else(|| "0600".into()))
            } else {
                plan.warnings.push(format!(
                    "skipped {} (only regular files and directories are copied)",
                    source.display()
                ));
                continue;
            };
            let (copied, mut warnings) = if kind == "d" {
                copy_tree(&source, &dest, false)?
            } else {
                copy_file_private(&source, &dest, true)?;
                (1, Vec::new())
            };
            plan.warnings.append(&mut warnings);
            if copied == 0 && kind == "d" {
                plan.warnings.push(format!(
                    "directory {} contains no regular files, skipped",
                    source.display()
                ));
                let _ = fs::remove_dir_all(&dest);
                continue;
            }
            state.files.push(StoredFile {
                source,
                target: file.target.clone(),
                mode,
                bundle,
                kind: kind.to_string(),
            });
        }
    }

    // Skills are seeded once. On later starts the per-VM copy is kept so
    // guest-created skills survive a reboot and can be synced back. All
    // destination operations stay descriptor-relative below `bundle_dir`.
    let bundle_fd = DirFd::open_source_root(&layout.bundle_dir)?;
    bundle_fd.ensure_real_dir_at(OsStr::new(super::CONTROL_DIR))?;
    let skills_fd = bundle_fd.ensure_real_dir_at(OsStr::new("skills"))?;
    for skill in profile.skills.iter() {
        let source = expand_home(&skill.source);
        let bundle = skill_bundle_id(&source, &skill.target);
        let bundle_name = OsStr::new(&bundle);
        if !source.is_dir() {
            if refresh == Refresh::Skills {
                plan.warnings
                    .push(format!("skill source {} is missing", source.display()));
            }
            // Keep a previous mapping when only the host source disappeared
            // temporarily; the per-VM copy may still hold guest edits.
            if matches!(skills_fd.kind_at(bundle_name)?, Some(EntryKind::Dir))
                && let Some(previous) = previous
                    .as_ref()
                    .and_then(|state| state.skills.iter().find(|s| s.bundle == bundle))
            {
                state.skills.push(previous.clone());
            }
            continue;
        }
        if refresh == Refresh::Skills {
            let dest_fd = skills_fd.ensure_real_dir_at(bundle_name)?;
            let (copied, mut warnings) = merge_tree_fd(&source, &dest_fd)?;
            if copied > 0 {
                plan.warnings.push(format!(
                    "copied {copied} file(s) from {} into the VM skill copy",
                    source.display()
                ));
            }
            plan.warnings.append(&mut warnings);
        } else if !matches!(skills_fd.kind_at(bundle_name)?, Some(EntryKind::Dir)) {
            skills_fd.remove_entry_at(bundle_name)?;
            let dest_fd = skills_fd.ensure_real_dir_at(bundle_name)?;
            let (_, mut warnings) = copy_tree_fd(&source, &dest_fd)?;
            plan.warnings.append(&mut warnings);
        }
        upsert_skill(&mut state, &source, &skill.target, &bundle, skill.sync_back);
    }

    plan.warnings.append(&mut layout.save(&state, &profile)?);
    let env = layout.env_contents(&profile);
    let env_fish = layout.env_fish_contents(&profile);
    let manifest = layout.manifest_contents(&state)?;
    // The profile share is always attached so the guest update helper can
    // expose its control channel even for an otherwise empty profile.
    plan.share = Some(ProfileShare {
        bundle_dir: layout.bundle_dir.clone(),
        manifest_id: profile.manifest_id(&configs, &manifest, &format!("{env}\0{env_fish}")),
    });
    Ok(plan)
}

/// Stable bundle directory name for a skill source. Reordering entries in the
/// profile must not make a previous skill copy look like the new source.
fn skill_bundle_id(source: &Path, target: &str) -> String {
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    hasher.update(source.as_os_str().as_encoded_bytes());
    hasher.update(b"\0");
    hasher.update(target.as_bytes());
    hex::encode(&hasher.finalize()[..8])
}

fn upsert_skill(
    state: &mut ProfileState,
    source: &Path,
    target: &str,
    bundle: &str,
    sync_back: bool,
) {
    if let Some(existing) = state.skills.iter_mut().find(|s| s.bundle == bundle) {
        existing.source = source.to_path_buf();
        existing.target = target.to_string();
        existing.sync_back = sync_back;
        return;
    }
    state.skills.push(StoredSkill {
        source: source.to_path_buf(),
        target: target.to_string(),
        bundle: bundle.to_string(),
        sync_back,
    });
}

fn copy_tree_fd(source: &Path, dest: &DirFd) -> Result<(usize, Vec<String>)> {
    let mut copied = 0;
    let mut warnings = Vec::new();
    for entry in
        fs::read_dir(source).with_context(|| format!("failed to read {}", source.display()))?
    {
        let entry = entry?;
        let from = entry.path();
        let name = entry.file_name();
        let metadata = fs::symlink_metadata(&from)?;
        if metadata.file_type().is_symlink() {
            warnings.push(format!(
                "skipped symlink {} (profiles copy files, they never link them)",
                from.display()
            ));
        } else if metadata.is_dir() {
            let child_dest = dest.ensure_real_dir_at(&name)?;
            let (child_copied, mut child_warnings) = copy_tree_fd(&from, &child_dest)?;
            copied += child_copied;
            warnings.append(&mut child_warnings);
        } else if metadata.is_file() {
            dest.copy_file_at(&from, &name, true)?;
            copied += 1;
        } else {
            warnings.push(format!(
                "skipped special file {} (only regular files are copied)",
                from.display()
            ));
        }
    }
    Ok((copied, warnings))
}

/// Copy host files into an existing bundle directory descriptor without
/// deleting guest-only files or following guest-planted symlinks.
fn merge_tree_fd(source: &Path, dest: &DirFd) -> Result<(usize, Vec<String>)> {
    let mut copied = 0;
    let mut warnings = Vec::new();
    for entry in
        fs::read_dir(source).with_context(|| format!("failed to read {}", source.display()))?
    {
        let entry = entry?;
        let from = entry.path();
        let name = entry.file_name();
        let metadata = fs::symlink_metadata(&from)?;
        if metadata.file_type().is_symlink() {
            warnings.push(format!(
                "skipped symlink {} (skills are copied, never linked)",
                from.display()
            ));
        } else if metadata.is_dir() {
            let child_dest = dest.ensure_real_dir_at(&name)?;
            let (child_copied, mut child_warnings) = merge_tree_fd(&from, &child_dest)?;
            copied += child_copied;
            warnings.append(&mut child_warnings);
        } else if metadata.is_file() {
            let mut src_file = fs::OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
                .open(&from)
                .with_context(|| format!("failed to open {}", from.display()))?;
            if same_contents_at(dest, &name, &mut src_file)? {
                continue;
            }
            drop(src_file);
            dest.copy_file_at(&from, &name, false)?;
            copied += 1;
        } else {
            warnings.push(format!(
                "skipped special file {} (only regular files are copied)",
                from.display()
            ));
        }
    }
    Ok((copied, warnings))
}

fn copy_tree(source: &Path, dest: &Path, merge: bool) -> Result<(usize, Vec<String>)> {
    if !merge {
        remove_path(dest)?;
    }
    ensure_real_dir(dest)?;
    let dest_fd = DirFd::open_source_root(dest)?;
    copy_tree_fd(source, &dest_fd)
}

#[cfg(test)]
#[allow(clippy::field_reassign_with_default)]
mod tests {
    use std::path::PathBuf;

    use super::*;
    use crate::profile::model::ProfileShare;
    use crate::profile::store::ProfileStore;
    use hegn_config::Harness;

    fn config(dir: &Path) -> Config {
        let mut config = Config::default();
        config.profiles_dir = dir.join("profiles");
        config.vms_dir = dir.join("vms");
        config.projects_root = dir.join("projects");
        fs::create_dir_all(&config.profiles_dir).unwrap();
        config
    }

    fn vm(_config: &Config, harness: Option<Harness>) -> VmConfig {
        let vm = VmConfig {
            name: "demo".into(),
            harness,
            ..VmConfig::default()
        };
        vm.validate().unwrap();
        vm
    }

    fn first_skill_dir(share: &ProfileShare) -> PathBuf {
        let mut entries: Vec<_> = fs::read_dir(share.bundle_dir.join("skills"))
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .collect();
        assert_eq!(entries.len(), 1, "{entries:?}");
        entries.remove(0)
    }

    #[test]
    fn prepare_copies_files_skills_and_environment() {
        let dir = tempfile::tempdir().unwrap();
        let config = config(dir.path());
        let vm = vm(&config, Some(Harness::Opencode));
        let store = ProfileStore::new(&config);
        store.write_templates().unwrap();
        let profile = format!(
            r#"version = 1
packages = ["jq"]
[[files]]
source = {file:?}
target = "/root/.config/opencode/opencode.json"
mode = "0600"
[[skills]]
source = {skills:?}
target = "/root/.config/opencode/skills"
sync_back = true
[environment]
OPENAI_API_KEY = "sk-test"
"#,
            file = dir.path().join("opencode.json").to_string_lossy(),
            skills = dir.path().join("host-skills").to_string_lossy(),
        );
        fs::write(store.path(Harness::Opencode), profile).unwrap();
        fs::write(dir.path().join("opencode.json"), b"{}").unwrap();
        fs::create_dir_all(dir.path().join("host-skills/demo")).unwrap();
        fs::write(dir.path().join("host-skills/demo/SKILL.md"), b"# demo").unwrap();

        let plan = prepare_for_start(&config, &vm).unwrap();
        assert_eq!(plan.packages, vec!["jq"]);
        let share = plan.share.expect("profile share");
        assert!(share.bundle_dir.join("manifest").is_file());
        let manifest = fs::read_to_string(share.bundle_dir.join("manifest")).unwrap();
        assert!(manifest.contains("/root/.config/opencode/opencode.json"));
        assert!(manifest.contains("/root/.config/opencode/skills"));
        let env = fs::read_to_string(share.bundle_dir.join("env.sh")).unwrap();
        assert!(env.contains("OPENAI_API_KEY='sk-test'"));
        let env_fish = fs::read_to_string(share.bundle_dir.join("env.fish")).unwrap();
        assert!(
            env_fish.contains("set -gx OPENAI_API_KEY 'sk-test'"),
            "{env_fish}"
        );
        let skills = first_skill_dir(&share);
        assert!(skills.join("demo/SKILL.md").is_file());

        // A new guest skill survives a normal restart.
        let guest_skill = skills.join("guest/SKILL.md");
        fs::create_dir_all(guest_skill.parent().unwrap()).unwrap();
        fs::write(&guest_skill, b"# guest").unwrap();
        prepare_for_start(&config, &vm).unwrap();
        assert!(guest_skill.is_file());
    }

    #[test]
    fn skill_sync_and_sync_back_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let config = config(dir.path());
        let vm = vm(&config, Some(Harness::Opencode));
        let store = ProfileStore::new(&config);
        store.write_templates().unwrap();
        let host_skills = dir.path().join("host-skills");
        fs::create_dir_all(host_skills.join("demo")).unwrap();
        fs::write(host_skills.join("demo/SKILL.md"), b"# host").unwrap();
        let profile = format!(
            "version = 1\n[[skills]]\nsource = {source:?}\ntarget = \"/root/.config/opencode/skills\"\nsync_back = true\n",
            source = host_skills.to_string_lossy(),
        );
        fs::write(store.path(Harness::Opencode), profile).unwrap();
        let plan = prepare_for_start(&config, &vm).unwrap();
        let share = plan.share.unwrap();
        let skills = first_skill_dir(&share);

        // Guest creates a new skill in the copied tree.
        let guest = skills.join("guest/SKILL.md");
        fs::create_dir_all(guest.parent().unwrap()).unwrap();
        fs::write(&guest, b"# guest").unwrap();

        let report = sync_skills_back(&config, &vm, false).unwrap();
        assert_eq!(report.copied_files, 1);
        assert_eq!(
            fs::read(host_skills.join("guest/SKILL.md")).unwrap(),
            b"# guest"
        );

        // Host change is merged into the VM copy without deleting the
        // guest-created skill.
        fs::write(host_skills.join("demo/SKILL.md"), b"# host-v2").unwrap();
        let report = sync_skills(&config, &vm).unwrap();
        assert!(report.copied_files >= 1);
        assert_eq!(
            fs::read(skills.join("demo/SKILL.md")).unwrap(),
            b"# host-v2"
        );
        assert!(skills.join("guest/SKILL.md").is_file());
    }

    #[test]
    fn symlinks_are_never_copied_into_the_guest() {
        let dir = tempfile::tempdir().unwrap();
        let config = config(dir.path());
        let vm = vm(&config, Some(Harness::Opencode));
        let store = ProfileStore::new(&config);
        let host_skills = dir.path().join("host-skills");
        fs::create_dir_all(&host_skills).unwrap();
        fs::write(dir.path().join("secret"), b"host").unwrap();
        std::os::unix::fs::symlink(dir.path().join("secret"), host_skills.join("link")).unwrap();
        let profile = format!(
            "version = 1\n[[skills]]\nsource = {source:?}\ntarget = \"/root/.config/opencode/skills\"\n",
            source = host_skills.to_string_lossy(),
        );
        fs::write(store.path(Harness::Opencode), profile).unwrap();
        let plan = prepare_for_start(&config, &vm).unwrap();
        assert!(plan.warnings.iter().any(|w| w.contains("symlink")));
    }

    #[test]
    fn sync_back_skips_symlinks() {
        let dir = tempfile::tempdir().unwrap();
        let config = config(dir.path());
        let vm = vm(&config, Some(Harness::Opencode));
        let store = ProfileStore::new(&config);
        let host_skills = dir.path().join("host-skills");
        fs::create_dir_all(&host_skills).unwrap();
        let profile = format!(
            "version = 1\n[[skills]]\nsource = {source:?}\ntarget = \"/root/.config/opencode/skills\"\n",
            source = host_skills.to_string_lossy(),
        );
        fs::write(store.path(Harness::Opencode), profile).unwrap();
        let plan = prepare_for_start(&config, &vm).unwrap();
        let share = plan.share.unwrap();
        let skills = first_skill_dir(&share);
        std::os::unix::fs::symlink("/etc/passwd", skills.join("evil")).unwrap();
        let report = sync_skills_back(&config, &vm, false).unwrap();
        assert_eq!(report.copied_files, 0);
        assert!(report.warnings.iter().any(|w| w.contains("symlink")));
        assert!(!host_skills.join("evil").exists());
    }

    #[test]
    fn planted_bundle_symlinks_cannot_redirect_host_writes() {
        let dir = tempfile::tempdir().unwrap();
        let config = config(dir.path());
        let vm = vm(&config, Some(Harness::Opencode));
        let store = ProfileStore::new(&config);
        let host_skills = dir.path().join("host-skills");
        fs::create_dir_all(host_skills.join("demo")).unwrap();
        fs::write(host_skills.join("demo/SKILL.md"), b"# host").unwrap();
        let profile = format!(
            "version = 1\n[[skills]]\nsource = {source:?}\ntarget = \"/root/.config/opencode/skills\"\n",
            source = host_skills.to_string_lossy(),
        );
        fs::write(store.path(Harness::Opencode), profile).unwrap();
        let plan = prepare_for_start(&config, &vm).unwrap();
        let share = plan.share.unwrap();

        // A compromised guest replaces its skill copy with a symlink to a
        // host directory outside the VM.
        let trap = dir.path().join("trap");
        fs::create_dir_all(&trap).unwrap();
        fs::write(trap.join("do-not-touch"), b"host").unwrap();
        let skill_copy = first_skill_dir(&share);
        fs::remove_dir_all(&skill_copy).unwrap();
        std::os::unix::fs::symlink(&trap, &skill_copy).unwrap();

        sync_skills(&config, &vm).unwrap();
        let metadata = fs::symlink_metadata(&skill_copy).unwrap();
        assert!(metadata.is_dir() && !metadata.file_type().is_symlink());
        assert_eq!(fs::read(trap.join("do-not-touch")).unwrap(), b"host");

        // The sync-back path also refuses the planted link.
        fs::remove_dir_all(&skill_copy).unwrap();
        std::os::unix::fs::symlink(&trap, &skill_copy).unwrap();
        let report = sync_skills_back(&config, &vm, false).unwrap();
        assert_eq!(report.copied_files, 0);
        assert!(report.warnings.iter().any(|w| w.contains("real directory")));
        assert_eq!(fs::read(trap.join("do-not-touch")).unwrap(), b"host");
    }

    #[test]
    fn missing_sources_are_warnings_not_errors() {
        let dir = tempfile::tempdir().unwrap();
        let config = config(dir.path());
        let vm = vm(&config, Some(Harness::Opencode));
        let store = ProfileStore::new(&config);
        let profile = "version = 1\n[[files]]\nsource = \"/definitely/missing\"\ntarget = \"/root/.config/opencode/x\"\n";
        fs::write(store.path(Harness::Opencode), profile).unwrap();
        let plan = prepare_for_start(&config, &vm).unwrap();
        assert!(plan.warnings.iter().any(|w| w.contains("missing")));
        let share = plan.share.expect("the profile share is always attached");
        assert!(
            fs::symlink_metadata(share.bundle_dir.join("control"))
                .unwrap()
                .is_dir()
        );
    }

    #[test]
    fn empty_profiles_still_attach_a_share_with_a_real_control_dir() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let config = config(dir.path());
        let mut vm = vm(&config, None);
        let plan = prepare_for_start(&config, &vm).unwrap();
        let share = plan.share.expect("empty profiles still get a share");
        let control = share.bundle_dir.join("control");
        let metadata = fs::symlink_metadata(&control).unwrap();
        assert!(metadata.is_dir() && !metadata.file_type().is_symlink());
        assert_eq!(metadata.permissions().mode() & 0o777, 0o700);
        assert!(share.bundle_dir.join("manifest").is_file());

        // Starting again with files keeps the control directory intact.
        let source = dir.path().join("opencode.json");
        fs::write(&source, b"{}").unwrap();
        let store = ProfileStore::new(&config);
        fs::create_dir_all(store.configs_dir()).unwrap();
        fs::write(
            store.config_path("custom"),
            format!(
                "version = 1\n[[files]]\nsource = {source:?}\ntarget = \"/root/.config/x\"\n",
                source = source.to_string_lossy()
            ),
        )
        .unwrap();
        vm.profiles = vec!["custom".into()];
        let plan = prepare_for_start(&config, &vm).unwrap();
        let share = plan.share.expect("share after files");
        assert!(
            fs::symlink_metadata(share.bundle_dir.join("control"))
                .unwrap()
                .is_dir()
        );
        assert!(share.bundle_dir.join("files").is_dir());
    }

    #[test]
    fn a_guest_planted_control_symlink_is_replaced_by_a_real_directory() {
        let dir = tempfile::tempdir().unwrap();
        let config = config(dir.path());
        let vm = vm(&config, None);
        let plan = prepare_for_start(&config, &vm).unwrap();
        let share = plan.share.unwrap();
        let control = share.bundle_dir.join("control");
        let trap = dir.path().join("trap");
        fs::create_dir(&trap).unwrap();
        fs::write(trap.join("victim"), b"host").unwrap();
        fs::remove_dir_all(&control).unwrap();
        std::os::unix::fs::symlink(&trap, &control).unwrap();

        prepare_for_start(&config, &vm).unwrap();
        let metadata = fs::symlink_metadata(&control).unwrap();
        assert!(metadata.is_dir() && !metadata.file_type().is_symlink());
        assert_eq!(fs::read(trap.join("victim")).unwrap(), b"host");
        assert!(!trap.join("request.json").exists());
    }

    fn make_fifo(path: &Path) {
        use std::ffi::CString;
        use std::os::unix::ffi::OsStrExt;
        use std::os::unix::fs::FileTypeExt;
        let raw = CString::new(path.as_os_str().as_bytes()).unwrap();
        let result = unsafe { libc::mkfifo(raw.as_ptr(), 0o600) };
        assert_eq!(result, 0, "failed to create fifo at {}", path.display());
        assert!(fs::symlink_metadata(path).unwrap().file_type().is_fifo());
    }

    fn skill_profile(host_skills: &Path) -> String {
        format!(
            "version = 1\n[[skills]]\nsource = {source:?}\ntarget = \"/root/.config/opencode/skills\"\nsync_back = true\n",
            source = host_skills.to_string_lossy(),
        )
    }

    #[test]
    fn copying_skips_symlinks_and_special_files() {
        let dir = tempfile::tempdir().unwrap();
        let config = config(dir.path());
        let vm = vm(&config, Some(Harness::Opencode));
        let store = ProfileStore::new(&config);
        let host_skills = dir.path().join("host-skills");
        fs::create_dir_all(host_skills.join("demo")).unwrap();
        fs::write(host_skills.join("demo/SKILL.md"), b"# demo").unwrap();
        fs::write(dir.path().join("secret"), b"host").unwrap();
        std::os::unix::fs::symlink(dir.path().join("secret"), host_skills.join("link")).unwrap();
        make_fifo(&host_skills.join("pipe"));
        fs::write(store.path(Harness::Opencode), skill_profile(&host_skills)).unwrap();

        let plan = prepare_for_start(&config, &vm).unwrap();
        let share = plan.share.expect("profile share");
        let skills = first_skill_dir(&share);
        assert!(skills.join("demo/SKILL.md").is_file());
        assert!(!skills.join("link").exists());
        assert!(!skills.join("pipe").exists());
        assert!(
            plan.warnings.iter().any(|w| w.contains("symlink")),
            "{:?}",
            plan.warnings
        );
        assert!(
            plan.warnings.iter().any(|w| w.contains("special file")),
            "{:?}",
            plan.warnings
        );
    }

    #[test]
    fn sync_back_skips_special_files() {
        let dir = tempfile::tempdir().unwrap();
        let config = config(dir.path());
        let vm = vm(&config, Some(Harness::Opencode));
        let store = ProfileStore::new(&config);
        let host_skills = dir.path().join("host-skills");
        fs::create_dir_all(host_skills.join("demo")).unwrap();
        fs::write(host_skills.join("demo/SKILL.md"), b"# host").unwrap();
        fs::write(store.path(Harness::Opencode), skill_profile(&host_skills)).unwrap();
        let plan = prepare_for_start(&config, &vm).unwrap();
        let skills = first_skill_dir(&plan.share.unwrap());
        make_fifo(&skills.join("pipe"));

        let report = sync_skills_back(&config, &vm, false).unwrap();
        assert_eq!(report.copied_files, 0);
        assert!(report.skipped_files >= 1);
        assert!(
            report.warnings.iter().any(|w| w.contains("special file")),
            "{:?}",
            report.warnings
        );
        assert!(!host_skills.join("pipe").exists());
    }

    #[test]
    fn sync_back_dry_run_reports_changes_without_writing() {
        let dir = tempfile::tempdir().unwrap();
        let config = config(dir.path());
        let vm = vm(&config, Some(Harness::Opencode));
        let store = ProfileStore::new(&config);
        let host_skills = dir.path().join("host-skills");
        fs::create_dir_all(host_skills.join("demo")).unwrap();
        fs::write(host_skills.join("demo/SKILL.md"), b"# host").unwrap();
        fs::write(store.path(Harness::Opencode), skill_profile(&host_skills)).unwrap();
        let plan = prepare_for_start(&config, &vm).unwrap();
        let skills = first_skill_dir(&plan.share.unwrap());
        fs::write(skills.join("demo/SKILL.md"), b"# guest").unwrap();

        let dry = sync_skills_back(&config, &vm, true).unwrap();
        assert!(dry.dry_run);
        assert_eq!(dry.copied_files, 1);
        assert_eq!(
            fs::read(host_skills.join("demo/SKILL.md")).unwrap(),
            b"# host"
        );

        let real = sync_skills_back(&config, &vm, false).unwrap();
        assert!(!real.dry_run);
        assert_eq!(
            fs::read(host_skills.join("demo/SKILL.md")).unwrap(),
            b"# guest"
        );
    }

    #[test]
    fn sync_back_refuses_symlinked_destination_directories() {
        let dir = tempfile::tempdir().unwrap();
        let config = config(dir.path());
        let vm = vm(&config, Some(Harness::Opencode));
        let store = ProfileStore::new(&config);
        let host_skills = dir.path().join("host-skills");
        fs::create_dir_all(host_skills.join("seed")).unwrap();
        fs::write(host_skills.join("seed/SKILL.md"), b"# host").unwrap();
        fs::write(store.path(Harness::Opencode), skill_profile(&host_skills)).unwrap();
        let plan = prepare_for_start(&config, &vm).unwrap();
        let skills = first_skill_dir(&plan.share.unwrap());
        fs::create_dir_all(skills.join("sub")).unwrap();
        fs::write(skills.join("sub/SKILL.md"), b"# guest").unwrap();

        let trap = dir.path().join("trap");
        fs::create_dir_all(&trap).unwrap();
        fs::write(trap.join("do-not-touch"), b"host").unwrap();
        std::os::unix::fs::symlink(&trap, host_skills.join("sub")).unwrap();

        let err = sync_skills_back(&config, &vm, false).unwrap_err();
        assert!(
            format!("{err:#}").contains("refusing symlinked profile directory"),
            "{err:#}"
        );
        assert_eq!(fs::read(trap.join("do-not-touch")).unwrap(), b"host");
        assert!(!trap.join("SKILL.md").exists());
    }

    #[test]
    fn the_profile_bundle_and_state_are_private() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let config = config(dir.path());
        let vm = vm(&config, Some(Harness::Opencode));
        let store = ProfileStore::new(&config);
        let source = dir.path().join("opencode.json");
        fs::write(&source, b"{}").unwrap();
        let profile = format!(
            "version = 1\n[[files]]\nsource = {source:?}\ntarget = \"/root/.config/opencode/opencode.json\"\n[environment]\nTOKEN = \"secret\"\n",
            source = source.to_string_lossy(),
        );
        fs::write(store.path(Harness::Opencode), profile).unwrap();

        let plan = prepare_for_start(&config, &vm).unwrap();
        let share = plan.share.expect("profile share");
        let root = share.bundle_dir.parent().unwrap();
        for path in [
            share.bundle_dir.clone(),
            share.bundle_dir.join("files"),
            share.bundle_dir.join("skills"),
            share.bundle_dir.join("control"),
        ] {
            let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o700, "{} must be private", path.display());
        }
        for path in [
            root.join("local.json"),
            share.bundle_dir.join("manifest"),
            share.bundle_dir.join("env.sh"),
            share.bundle_dir.join("env.fish"),
        ] {
            let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600, "{} must be private", path.display());
        }
    }

    #[test]
    fn guest_planted_bundle_skills_symlink_cannot_escape_to_host() {
        let dir = tempfile::tempdir().unwrap();
        let config = config(dir.path());
        let vm = vm(&config, Some(Harness::Opencode));
        let store = ProfileStore::new(&config);
        let skills_src = dir.path().join("host-skills");
        fs::create_dir_all(&skills_src).unwrap();
        fs::write(skills_src.join("tool.md"), b"skill").unwrap();
        let victim = dir.path().join("victim");
        fs::create_dir_all(&victim).unwrap();

        let profile = format!(
            "version = 1\n[[skills]]\nsource = {src:?}\ntarget = \"/root/.agents/skills\"\nsync_back = true\n",
            src = skills_src.to_string_lossy(),
        );
        fs::write(store.path(Harness::Opencode), profile).unwrap();

        let plan = prepare_for_start(&config, &vm).unwrap();
        let share = plan.share.expect("profile share");
        let skills_link = share.bundle_dir.join("skills");
        // Simulate a compromised guest replacing /run/hegn/profile/skills with
        // a symlink pointing to an arbitrary host directory.
        fs::remove_dir_all(&skills_link).unwrap();
        std::os::unix::fs::symlink(&victim, &skills_link).unwrap();

        // Syncing skills into the VM must unlink the guest symlink and never
        // write into `victim`.
        sync_skills(&config, &vm).unwrap();
        assert!(
            fs::read_dir(&victim).unwrap().next().is_none(),
            "host victim directory must stay completely untouched"
        );
        assert!(
            !fs::symlink_metadata(&skills_link)
                .unwrap()
                .file_type()
                .is_symlink(),
            "bundle/skills symlink must be replaced with a real directory"
        );

        // Now plant the symlink again and verify sync_skills_back refuses it.
        fs::remove_dir_all(&skills_link).unwrap();
        std::os::unix::fs::symlink(&victim, &skills_link).unwrap();
        let back = sync_skills_back(&config, &vm, false).unwrap();
        assert_eq!(back.copied_files, 0);
        assert!(
            back.warnings
                .iter()
                .any(|w| w.contains("not a real directory")),
            "{:?}",
            back.warnings
        );
    }
}
