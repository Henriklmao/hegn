//! Completion candidates for the hidden `hegn __complete <kind>` command.
//!
//! The generated bash, zsh and fish scripts call this command at completion
//! time instead of embedding stale project, VM, snapshot or profile lists.
//! Every source is best-effort: a missing or unreadable directory simply
//! yields no candidates, because a shell completion must never fail loudly.

use std::collections::BTreeSet;
use std::fs;
use std::path::Path;

use anyhow::Result;

use hegn_agent::profile::ProfileStore;
use hegn_config::vm::VmStore;
use hegn_config::{Config, Harness};
use hegn_project::ProjectRegistry;
use hegn_session::snapshot::SnapshotStore;

use super::args::CompletionValueKind;

/// Print one candidate per line for the generated shell scripts.
pub fn print_values(kind: CompletionValueKind, config: &Config) -> Result<i32> {
    use std::io::Write;

    let stdout = std::io::stdout();
    let mut out = stdout.lock();
    for value in collect_values(kind, config) {
        match writeln!(out, "{value}") {
            Ok(()) => {}
            // A shell that cancels completion closes the pipe; that is not an
            // error worth surfacing (the scripts redirect stderr anyway).
            Err(err) if err.kind() == std::io::ErrorKind::BrokenPipe => break,
            Err(err) => return Err(err.into()),
        }
    }
    Ok(0)
}

/// Collect, sort and deduplicate candidates for one kind.
pub fn collect_values(kind: CompletionValueKind, config: &Config) -> Vec<String> {
    let mut values = match kind {
        CompletionValueKind::Projects => project_names(config),
        CompletionValueKind::Vms => vm_names(config),
        CompletionValueKind::Snapshots => snapshot_names(config),
        CompletionValueKind::Harnesses => harness_names(config),
        CompletionValueKind::Profiles => profile_names(config),
        CompletionValueKind::Selectors => selector_names(config),
    };
    values.retain(|value| !value.is_empty() && !value.chars().any(char::is_control));
    values.sort_unstable();
    values.dedup();
    values
}

fn project_names(config: &Config) -> Vec<String> {
    const SKIP_DIRS: &[&str] = &["target", "node_modules", ".git", ".cache", "venv", ".venv"];
    let mut names = BTreeSet::new();
    if let Ok(registry) = ProjectRegistry::load(&config.state_dir) {
        for entry in registry.entries() {
            if !entry.hidden {
                names.insert(entry.name.clone());
            }
        }
    }
    // The registry only knows imported and managed projects. Plain
    // directories under projects_root are discovered by the CLI/TUI too, so
    // list their names without running the expensive git discovery scan.
    if let Ok(entries) = fs::read_dir(&config.projects_root) {
        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_dir() {
                continue;
            }
            if let Some(name) = path.file_name().and_then(|name| name.to_str())
                && !name.starts_with('.')
                && !SKIP_DIRS.contains(&name)
            {
                names.insert(name.to_string());
            }
        }
    }
    names.into_iter().collect()
}

fn vm_names(config: &Config) -> Vec<String> {
    VmStore::new(config)
        .list()
        .unwrap_or_default()
        .into_iter()
        .map(|vm| vm.name)
        .collect()
}

fn snapshot_names(config: &Config) -> Vec<String> {
    SnapshotStore::new(&config.snapshots_dir)
        .list()
        .unwrap_or_default()
        .into_iter()
        .map(|snapshot| snapshot.name)
        .collect()
}

/// `none`, the seven built-in harnesses, plus any valid per-harness profile
/// file the user added. The legacy `shell` alias is not advertised.
fn harness_names(config: &Config) -> Vec<String> {
    let mut names: BTreeSet<String> = std::iter::once("none".to_string())
        .chain(
            Harness::ALL
                .iter()
                .map(|harness| harness.slug().to_string()),
        )
        .collect();
    if let Ok(entries) = fs::read_dir(&config.profiles_dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().is_none_or(|ext| ext != "toml") {
                continue;
            }
            if let Some(stem) = profile_stem(&path)
                && Harness::ALL.iter().any(|harness| harness.slug() == stem)
            {
                names.insert(stem.to_string());
            }
        }
    }
    names.into_iter().collect()
}

/// Named toolchain profiles: built-in presets plus user overrides.
fn profile_names(config: &Config) -> Vec<String> {
    ProfileStore::new(config)
        .list_configs()
        .unwrap_or_default()
        .into_iter()
        .map(|entry| entry.slug)
        .collect()
}

/// Values accepted by selectors that take a VM name, project name or path.
fn selector_names(config: &Config) -> Vec<String> {
    let mut names = project_names(config);
    names.extend(vm_names(config));
    names
}

fn profile_stem(path: &Path) -> Option<&str> {
    path.file_stem().and_then(|stem| stem.to_str())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_config(dir: &Path) -> Config {
        Config {
            projects_root: dir.join("projects"),
            state_dir: dir.join("state"),
            snapshots_dir: dir.join("snapshots"),
            vms_dir: dir.join("vms"),
            profiles_dir: dir.join("profiles"),
            ..Config::default()
        }
    }

    #[test]
    fn projects_include_registry_entries_and_plain_directories() {
        let dir = tempfile::tempdir().unwrap();
        let config = test_config(dir.path());
        fs::create_dir_all(config.projects_root.join("plain")).unwrap();
        fs::create_dir_all(config.projects_root.join("with space")).unwrap();
        fs::create_dir_all(config.projects_root.join("esc\u{1b}name")).unwrap();
        fs::create_dir_all(config.projects_root.join(".hidden")).unwrap();
        fs::create_dir_all(dir.path().join("elsewhere")).unwrap();
        fs::create_dir_all(&config.state_dir).unwrap();

        let mut registry = ProjectRegistry::load(&config.state_dir).unwrap();
        registry
            .upsert(hegn_project::ProjectEntry {
                name: "imported".into(),
                path: dir.path().join("elsewhere"),
                vm: None,
                read_only: false,
                kind: hegn_project::ProjectKind::External,
                parent: None,
                managed: false,
                hidden: false,
                created_at: chrono::Utc::now(),
            })
            .unwrap();

        let values = collect_values(CompletionValueKind::Projects, &config);
        assert!(values.contains(&"plain".to_string()), "{values:?}");
        assert!(values.contains(&"with space".to_string()), "{values:?}");
        assert!(!values.contains(&"esc\u{1b}name".to_string()), "{values:?}");
        assert!(values.contains(&"imported".to_string()), "{values:?}");
        assert!(!values.contains(&".hidden".to_string()), "{values:?}");
    }

    #[test]
    fn harnesses_and_profiles_cover_built_ins() {
        let dir = tempfile::tempdir().unwrap();
        let config = test_config(dir.path());

        let harnesses = collect_values(CompletionValueKind::Harnesses, &config);
        assert!(harnesses.contains(&"opencode".to_string()), "{harnesses:?}");
        assert!(
            harnesses.contains(&"claude-code".to_string()),
            "{harnesses:?}"
        );
        assert!(harnesses.contains(&"none".to_string()), "{harnesses:?}");
        assert!(
            !harnesses.contains(&"shell".to_string()),
            "the legacy shell alias must not be advertised: {harnesses:?}"
        );

        let profiles = collect_values(CompletionValueKind::Profiles, &config);
        assert!(profiles.contains(&"rust".to_string()), "{profiles:?}");
    }

    #[test]
    fn missing_directories_yield_empty_lists() {
        let dir = tempfile::tempdir().unwrap();
        let config = test_config(dir.path());
        assert!(collect_values(CompletionValueKind::Vms, &config).is_empty());
        assert!(collect_values(CompletionValueKind::Snapshots, &config).is_empty());
    }
}
