//! Shell completion support shared by the CLI and the TUI.
//!
//! This crate owns shell detection, installation paths, installed-status
//! checks and the safe file installation primitives. The actual completion
//! script is generated from the clap command tree in `hegn-cli` and passed in
//! by the caller, so `hegn-tui` never has to depend on the CLI.

use std::collections::BTreeSet;
use std::fs::{self, OpenOptions};
use std::io::Write as _;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::Serialize;

/// Supported shells for CLI completions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub enum CompletionShell {
    Bash,
    Zsh,
    Fish,
}

impl CompletionShell {
    pub const ALL: [Self; 3] = [Self::Bash, Self::Zsh, Self::Fish];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Bash => "bash",
            Self::Zsh => "zsh",
            Self::Fish => "fish",
        }
    }
}

/// Result of installing a completion script for a shell.
#[derive(Debug, Clone, Serialize)]
pub struct InstallReport {
    pub shell: &'static str,
    pub path: PathBuf,
    pub note: Option<String>,
}

/// Installation status for one supported shell.
#[derive(Debug, Clone, Serialize)]
pub struct ShellStatus {
    pub shell: &'static str,
    pub detected: bool,
    pub installed: bool,
    pub existing_path: Option<PathBuf>,
    /// The existing candidate is a symlink (for example a dotfiles-managed
    /// file). It counts as installed, but [`install_to`] refuses to replace it.
    pub existing_symlink: bool,
    pub install_path: Option<PathBuf>,
}

/// Detect a supported shell from `$SHELL`.
pub fn detect_shell() -> Option<CompletionShell> {
    let raw = std::env::var("SHELL").ok()?;
    detect_shell_from(&raw)
}

/// Parse a shell executable path or name into a supported [`CompletionShell`].
pub fn detect_shell_from(raw: &str) -> Option<CompletionShell> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let name = Path::new(trimmed)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or(trimmed);
    match name {
        "bash" => Some(CompletionShell::Bash),
        "zsh" => Some(CompletionShell::Zsh),
        "fish" => Some(CompletionShell::Fish),
        _ => None,
    }
}

/// User-writable installation path for `shell`.
pub fn user_install_path(shell: CompletionShell) -> Result<PathBuf> {
    let home = dirs::home_dir().context("could not determine home directory")?;
    let data_dir = dirs::data_dir().unwrap_or_else(|| home.join(".local/share"));
    let config_dir = dirs::config_dir().unwrap_or_else(|| home.join(".config"));
    Ok(user_install_path_with(
        shell,
        std::env::var_os("BASH_COMPLETION_USER_DIR").as_deref(),
        &data_dir,
        &config_dir,
    ))
}

fn user_install_path_with(
    shell: CompletionShell,
    bash_user_dir: Option<&std::ffi::OsStr>,
    data_dir: &Path,
    config_dir: &Path,
) -> PathBuf {
    match shell {
        CompletionShell::Bash => {
            if let Some(dir) = bash_user_dir.filter(|dir| !dir.is_empty()) {
                PathBuf::from(dir).join("completions/hegn")
            } else {
                data_dir.join("bash-completion/completions/hegn")
            }
        }
        CompletionShell::Zsh => data_dir.join("zsh/site-functions/_hegn"),
        CompletionShell::Fish => config_dir.join("fish/completions/hegn.fish"),
    }
}

fn data_search_dirs_from(raw: Option<&std::ffi::OsStr>) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Some(raw) = raw {
        for dir in std::env::split_paths(raw) {
            if !dir.as_os_str().is_empty() {
                dirs.push(dir);
            }
        }
    }
    if dirs.is_empty() {
        dirs.push(PathBuf::from("/usr/local/share"));
        dirs.push(PathBuf::from("/usr/share"));
    }
    dirs
}

fn data_search_dirs() -> Vec<PathBuf> {
    data_search_dirs_from(std::env::var_os("XDG_DATA_DIRS").as_deref())
}

/// Candidate locations checked when detecting whether completions already exist.
fn candidate_install_paths(shell: CompletionShell) -> Vec<PathBuf> {
    let mut paths = Vec::new();
    let mut seen = BTreeSet::new();
    let mut push = |path: PathBuf| {
        if seen.insert(path.clone()) {
            paths.push(path);
        }
    };

    if let Ok(path) = user_install_path(shell) {
        push(path);
    }
    match shell {
        CompletionShell::Bash => {
            for dir in data_search_dirs() {
                push(dir.join("bash-completion/completions/hegn"));
            }
        }
        CompletionShell::Zsh => {
            if let Some(zdotdir) = std::env::var_os("ZDOTDIR").filter(|dir| !dir.is_empty()) {
                let zdotdir = PathBuf::from(zdotdir);
                push(zdotdir.join(".zsh/completions/_hegn"));
                push(zdotdir.join(".zfunc/_hegn"));
            }
            if let Some(home) = dirs::home_dir() {
                push(home.join(".zsh/completions/_hegn"));
                push(home.join(".zfunc/_hegn"));
            }
            for dir in data_search_dirs() {
                push(dir.join("zsh/site-functions/_hegn"));
                push(dir.join("zsh/vendor-completions/_hegn"));
            }
        }
        CompletionShell::Fish => {
            for dir in data_search_dirs() {
                push(dir.join("fish/vendor_completions.d/hegn.fish"));
            }
        }
    }
    paths
}

/// First existing candidate as `(path, is_symlink)`.
pub fn existing_install(shell: CompletionShell) -> Option<(PathBuf, bool)> {
    existing_install_at(candidate_install_paths(shell))
}

fn existing_install_at(paths: impl IntoIterator<Item = PathBuf>) -> Option<(PathBuf, bool)> {
    paths
        .into_iter()
        .find_map(|path| match fs::symlink_metadata(&path) {
            Ok(meta) if meta.file_type().is_symlink() => Some((path, true)),
            Ok(meta) if meta.is_file() => Some((path, false)),
            _ => None,
        })
}

/// Return the first existing completion file path for `shell`, if any.
pub fn existing_install_path(shell: CompletionShell) -> Option<PathBuf> {
    existing_install(shell).map(|(path, _)| path)
}

/// Whether completions for `shell` are already installed on the host.
pub fn is_installed(shell: CompletionShell) -> bool {
    existing_install(shell).is_some()
}

/// Collect installation status for all supported shells.
pub fn status_all() -> Vec<ShellStatus> {
    let detected = detect_shell();
    CompletionShell::ALL
        .into_iter()
        .map(|shell| {
            let existing = existing_install(shell);
            let (existing_path, existing_symlink) = match existing {
                Some((path, symlink)) => (Some(path), symlink),
                None => (None, false),
            };
            ShellStatus {
                shell: shell.as_str(),
                detected: detected == Some(shell),
                installed: existing_path.is_some(),
                existing_path,
                existing_symlink,
                install_path: user_install_path(shell).ok(),
            }
        })
        .collect()
}

/// Install the completion script for `shell` into the user completion path.
///
/// The script is supplied by the CLI crate because it is generated from the
/// clap command tree.
pub fn install(shell: CompletionShell, script: &str) -> Result<InstallReport> {
    let path = user_install_path(shell)?;
    install_to(&path, script)?;
    let note = match shell {
        CompletionShell::Bash => None,
        CompletionShell::Zsh => zsh_fpath_hint(&path),
        CompletionShell::Fish => Some("Fish loads completions automatically in new shells.".into()),
    };
    Ok(InstallReport {
        shell: shell.as_str(),
        path,
        note,
    })
}

/// Write the generated completion script to `path` without following a
/// planted symlink at `path`.
pub fn install_to(path: &Path, script: &str) -> Result<()> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        if let Ok(meta) = fs::symlink_metadata(parent)
            && meta.file_type().is_symlink()
        {
            anyhow::bail!(
                "refusing symlinked completion directory {}",
                parent.display()
            );
        }
        fs::create_dir_all(parent)
            .with_context(|| format!("failed to create {}", parent.display()))?;
    }
    let mut file = OpenOptions::new()
        .create(true)
        .truncate(true)
        .write(true)
        .mode(0o644)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(path)
        .with_context(|| {
            format!(
                "failed to open {} for writing (a symlinked completion target must be replaced manually)",
                path.display()
            )
        })?;
    file.write_all(script.as_bytes())
        .with_context(|| format!("failed to write {}", path.display()))?;
    file.sync_all()
        .with_context(|| format!("failed to sync {}", path.display()))?;
    Ok(())
}

fn zsh_fpath_hint(install_path: &Path) -> Option<String> {
    let dir = install_path.parent()?;
    let zshrc = std::env::var_os("ZDOTDIR")
        .filter(|d| !d.is_empty())
        .map(PathBuf::from)
        .or_else(dirs::home_dir)
        .map(|base| base.join(".zshrc"));
    if let Some(zshrc) = zshrc
        && let Ok(raw) = fs::read_to_string(&zshrc)
    {
        let dir_str = dir.to_string_lossy();
        if raw.contains(dir_str.as_ref()) || raw.contains("zsh/site-functions") {
            return None;
        }
    }
    Some(format!(
        "If zsh does not pick it up automatically, add `fpath=({} $fpath)` before `compinit` in ~/.zshrc.",
        contract_home(dir)
    ))
}

fn contract_home(path: &Path) -> String {
    if let Some(home) = dirs::home_dir()
        && let Ok(rest) = path.strip_prefix(&home)
    {
        if rest.as_os_str().is_empty() {
            return "~".to_string();
        }
        return format!("~/{}", rest.display());
    }
    path.display().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detect_shell_from_parses_supported_and_unsupported_shells() {
        assert_eq!(detect_shell_from("/bin/bash"), Some(CompletionShell::Bash));
        assert_eq!(
            detect_shell_from("/usr/bin/zsh"),
            Some(CompletionShell::Zsh)
        );
        assert_eq!(
            detect_shell_from("/usr/local/bin/fish"),
            Some(CompletionShell::Fish)
        );
        assert_eq!(detect_shell_from("zsh"), Some(CompletionShell::Zsh));
        assert_eq!(detect_shell_from("/bin/sh"), None);
        assert_eq!(detect_shell_from("/usr/bin/nushell"), None);
        assert_eq!(detect_shell_from(""), None);
        assert_eq!(detect_shell_from("   "), None);
    }

    #[test]
    fn user_install_paths_follow_xdg_and_bash_user_dir() {
        let data = Path::new("/home/alice/.local/share");
        let config = Path::new("/home/alice/.config");

        assert_eq!(
            user_install_path_with(CompletionShell::Bash, None, data, config),
            PathBuf::from("/home/alice/.local/share/bash-completion/completions/hegn")
        );
        assert_eq!(
            user_install_path_with(
                CompletionShell::Bash,
                Some(std::ffi::OsStr::new("/tmp/bash-comp")),
                data,
                config,
            ),
            PathBuf::from("/tmp/bash-comp/completions/hegn")
        );
        assert_eq!(
            user_install_path_with(CompletionShell::Zsh, None, data, config),
            PathBuf::from("/home/alice/.local/share/zsh/site-functions/_hegn")
        );
        assert_eq!(
            user_install_path_with(CompletionShell::Fish, None, data, config),
            PathBuf::from("/home/alice/.config/fish/completions/hegn.fish")
        );
    }

    #[test]
    fn data_search_dirs_use_xdg_and_fall_back_to_fhs_defaults() {
        assert_eq!(
            data_search_dirs_from(Some(std::ffi::OsStr::new("/opt/share:/usr/share"))),
            vec![PathBuf::from("/opt/share"), PathBuf::from("/usr/share")]
        );
        assert_eq!(
            data_search_dirs_from(None),
            vec![
                PathBuf::from("/usr/local/share"),
                PathBuf::from("/usr/share")
            ]
        );
    }

    #[test]
    fn symlinked_install_targets_are_detected_but_not_followed() {
        let dir = tempfile::tempdir().unwrap();
        let real = dir.path().join("real");
        fs::write(&real, "keep").unwrap();
        let link = dir.path().join("link");
        std::os::unix::fs::symlink(&real, &link).unwrap();

        assert_eq!(
            existing_install_at([link.clone()]),
            Some((link.clone(), true))
        );
        assert!(install_to(&link, "script").is_err());
        assert_eq!(fs::read_to_string(&real).unwrap(), "keep");
    }
}
