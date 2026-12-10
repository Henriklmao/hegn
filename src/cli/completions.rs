//! Shell completion script generation, `$SHELL` detection, and user-local
//! installation for `bash`, `zsh`, and `fish`.
//!
//! Completion scripts are generated directly from [`Cli::command`] so every
//! subcommand, visible alias, flag, option, and `ValueEnum` stays in sync with
//! the clap AST while hidden legacy commands and flags stay excluded.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::fs::{self, OpenOptions};
use std::io::Write as _;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use clap::{Arg, Command, CommandFactory, ValueHint};
use serde::Serialize;

use super::args::{Cli, CompletionShell};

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

/// Generate the completion script for `shell` from the `hegn` CLI definition.
pub fn generate(shell: CompletionShell) -> String {
    let mut cmd = Cli::command();
    generate_for_command(&mut cmd, shell)
}

/// Generate the completion script for an arbitrary clap [`Command`].
pub fn generate_for_command(cmd: &mut Command, shell: CompletionShell) -> String {
    cmd.build();
    match shell {
        CompletionShell::Bash => generate_bash(cmd),
        CompletionShell::Zsh => generate_zsh(cmd),
        CompletionShell::Fish => generate_fish(cmd),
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

/// Candidate locations checked when detecting whether completions already exist.
fn candidate_install_paths(shell: CompletionShell) -> Vec<PathBuf> {
    let mut paths = Vec::new();
    if let Ok(path) = user_install_path(shell) {
        paths.push(path);
    }
    match shell {
        CompletionShell::Bash => {
            paths.push(PathBuf::from("/usr/share/bash-completion/completions/hegn"));
            paths.push(PathBuf::from(
                "/usr/local/share/bash-completion/completions/hegn",
            ));
        }
        CompletionShell::Zsh => {
            if let Some(zdotdir) = std::env::var_os("ZDOTDIR").filter(|dir| !dir.is_empty()) {
                let zdotdir = PathBuf::from(zdotdir);
                paths.push(zdotdir.join(".zsh/completions/_hegn"));
                paths.push(zdotdir.join(".zfunc/_hegn"));
            }
            if let Some(home) = dirs::home_dir() {
                paths.push(home.join(".zsh/completions/_hegn"));
                paths.push(home.join(".zfunc/_hegn"));
            }
            paths.push(PathBuf::from("/usr/share/zsh/site-functions/_hegn"));
            paths.push(PathBuf::from("/usr/local/share/zsh/site-functions/_hegn"));
            paths.push(PathBuf::from("/usr/share/zsh/vendor-completions/_hegn"));
        }
        CompletionShell::Fish => {
            paths.push(PathBuf::from(
                "/usr/share/fish/vendor_completions.d/hegn.fish",
            ));
            paths.push(PathBuf::from(
                "/usr/local/share/fish/vendor_completions.d/hegn.fish",
            ));
        }
    }
    paths
}

/// Return the first existing completion file path for `shell`, if any.
pub fn existing_install_path(shell: CompletionShell) -> Option<PathBuf> {
    candidate_install_paths(shell)
        .into_iter()
        .find(|path| path.is_file())
}

/// Whether completions for `shell` are already installed on the host.
pub fn is_installed(shell: CompletionShell) -> bool {
    existing_install_path(shell).is_some()
}

/// Collect installation status for all supported shells.
pub fn status_all() -> Vec<ShellStatus> {
    let detected = detect_shell();
    CompletionShell::ALL
        .into_iter()
        .map(|shell| {
            let existing = existing_install_path(shell);
            ShellStatus {
                shell: shell.as_str(),
                detected: detected == Some(shell),
                installed: existing.is_some(),
                existing_path: existing,
                install_path: user_install_path(shell).ok(),
            }
        })
        .collect()
}

/// Install the completion script for `shell` into the user completion path.
pub fn install(shell: CompletionShell) -> Result<InstallReport> {
    let path = user_install_path(shell)?;
    install_to(shell, &path)?;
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

/// Write the generated completion script for `shell` to `path` without
/// following a planted symlink at `path`.
pub fn install_to(shell: CompletionShell, path: &Path) -> Result<()> {
    let script = generate(shell);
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
        .with_context(|| format!("failed to open {} for writing", path.display()))?;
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
        crate::shared::paths::contract_home(dir)
    ))
}

// ---------------------------------------------------------------------------
// Shared clap introspection helpers
// ---------------------------------------------------------------------------

fn visible_subcommands(cmd: &Command) -> Vec<&Command> {
    cmd.get_subcommands()
        .filter(|sub| !sub.is_hide_set())
        .collect()
}

fn visible_options(cmd: &Command) -> Vec<&Arg> {
    cmd.get_arguments()
        .filter(|arg| !arg.is_positional() && !arg.is_hide_set())
        .collect()
}

fn visible_positionals(cmd: &Command) -> Vec<&Arg> {
    cmd.get_arguments()
        .filter(|arg| arg.is_positional() && !arg.is_hide_set())
        .collect()
}

fn arg_takes_value(arg: &Arg) -> bool {
    arg.get_action().takes_values()
}

fn arg_is_repeatable(arg: &Arg) -> bool {
    matches!(arg.get_action(), clap::ArgAction::Append)
}

fn arg_is_path(arg: &Arg) -> bool {
    if matches!(
        arg.get_value_hint(),
        ValueHint::AnyPath | ValueHint::FilePath | ValueHint::DirPath | ValueHint::ExecutablePath
    ) {
        return true;
    }
    if arg.get_value_parser().type_id() == clap::value_parser!(PathBuf).type_id() {
        return true;
    }
    arg.get_value_names()
        .is_some_and(|names| names.iter().any(|name| name == "PATH"))
}

fn arg_possible_values(arg: &Arg) -> Vec<(String, String)> {
    arg.get_possible_values()
        .into_iter()
        .filter(|pv| !pv.is_hide_set())
        .map(|pv| {
            (
                pv.get_name().to_string(),
                clean_description(pv.get_help().map(|s| s.to_string())),
            )
        })
        .collect()
}

fn clean_description(raw: Option<String>) -> String {
    let Some(raw) = raw else {
        return String::new();
    };
    let line = raw
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or("");
    line.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn cmd_description(cmd: &Command) -> String {
    clean_description(cmd.get_about().map(|s| s.to_string()))
}

fn arg_description(arg: &Arg) -> String {
    clean_description(
        arg.get_help()
            .or_else(|| arg.get_long_help())
            .map(|s| s.to_string()),
    )
}

fn opt_flags(arg: &Arg) -> Vec<String> {
    let mut flags = Vec::new();
    if let Some(short) = arg.get_short() {
        flags.push(format!("-{short}"));
    }
    for short in arg.get_visible_short_aliases().into_iter().flatten() {
        flags.push(format!("-{short}"));
    }
    if let Some(long) = arg.get_long() {
        flags.push(format!("--{long}"));
    }
    for long in arg.get_visible_aliases().into_iter().flatten() {
        flags.push(format!("--{long}"));
    }
    flags
}

fn value_name(arg: &Arg) -> String {
    arg.get_value_names()
        .and_then(|names| names.first())
        .map(|name| name.to_string())
        .unwrap_or_else(|| arg.get_id().to_string().to_uppercase())
}

fn sanitize_ident(parts: &[String]) -> String {
    parts
        .iter()
        .map(|part| part.replace('-', "_"))
        .collect::<Vec<_>>()
        .join("__")
}

// ---------------------------------------------------------------------------
// Bash generator
// ---------------------------------------------------------------------------

struct BashCmdInfo {
    id: String,
    flags: Vec<String>,
    subcommands: Vec<(String, String)>, // (token_name_or_alias, target_id)
    value_opts: Vec<(String, Vec<String>, bool)>, // (flag, possible_values, is_path)
    positional_values: Vec<String>,
    positional_is_path: bool,
}

fn collect_bash_cmds(cmd: &Command, path: &[String], out: &mut Vec<BashCmdInfo>) {
    let id = sanitize_ident(path);
    let mut flags = Vec::new();
    let mut value_opts = Vec::new();

    for arg in visible_options(cmd) {
        let arg_flags = opt_flags(arg);
        flags.extend(arg_flags.iter().cloned());
        if arg_takes_value(arg) {
            let pvs: Vec<String> = arg_possible_values(arg)
                .into_iter()
                .map(|(name, _)| name)
                .collect();
            let is_path = arg_is_path(arg);
            for flag in arg_flags {
                value_opts.push((flag, pvs.clone(), is_path));
            }
        }
    }

    let mut subcommands = Vec::new();
    for sub in visible_subcommands(cmd) {
        let mut child_path = path.to_vec();
        child_path.push(sub.get_name().to_string());
        let child_id = sanitize_ident(&child_path);
        subcommands.push((sub.get_name().to_string(), child_id.clone()));
        for alias in sub.get_visible_aliases() {
            subcommands.push((alias.to_string(), child_id.clone()));
        }
        collect_bash_cmds(sub, &child_path, out);
    }

    let mut positional_values = Vec::new();
    let mut positional_is_path = false;
    for pos in visible_positionals(cmd) {
        if positional_values.is_empty() {
            positional_values = arg_possible_values(pos)
                .into_iter()
                .map(|(name, _)| name)
                .collect();
        }
        if arg_is_path(pos) {
            positional_is_path = true;
        }
    }

    out.push(BashCmdInfo {
        id,
        flags,
        subcommands,
        value_opts,
        positional_values,
        positional_is_path,
    });
}

fn generate_bash(cmd: &Command) -> String {
    let bin = cmd.get_name().to_string();
    let root_path = vec![bin.clone()];
    let mut cmds = Vec::new();
    collect_bash_cmds(cmd, &root_path, &mut cmds);

    let mut out = String::new();
    let _ = writeln!(out, "# Generated by `{bin} completions bash`.");
    let _ = writeln!(out, "_{bin}_opt_takes_value() {{");
    let _ = writeln!(out, "    case \"$1:$2\" in");
    let mut value_pairs = BTreeSet::new();
    for info in &cmds {
        for (flag, _, _) in &info.value_opts {
            value_pairs.insert(format!("{}:{flag}", info.id));
        }
    }
    if value_pairs.is_empty() {
        let _ = writeln!(out, "        *) return 1 ;;");
    } else {
        for pair in &value_pairs {
            let _ = writeln!(out, "        \"{pair}\") return 0 ;;");
        }
        let _ = writeln!(out, "        *) return 1 ;;");
    }
    let _ = writeln!(out, "    esac");
    let _ = writeln!(out, "}}");
    let _ = writeln!(out);

    let _ = writeln!(out, "_{bin}_resolve_subcmd() {{");
    let _ = writeln!(out, "    case \"$1:$2\" in");
    for info in &cmds {
        for (token, target_id) in &info.subcommands {
            let _ = writeln!(
                out,
                "        \"{}:{token}\") printf '%s' \"{target_id}\" ;;",
                info.id
            );
        }
    }
    let _ = writeln!(out, "    esac");
    let _ = writeln!(out, "}}");
    let _ = writeln!(out);

    let _ = writeln!(out, "_{bin}_complete_opt_value() {{");
    let _ = writeln!(
        out,
        "    local cmd=\"$1\" opt=\"$2\" cur=\"$3\" prefix=\"$4\""
    );
    let _ = writeln!(out, "    local words=\"\" is_path=0");
    let _ = writeln!(out, "    case \"$cmd:$opt\" in");
    for info in &cmds {
        for (flag, pvs, is_path) in &info.value_opts {
            if !pvs.is_empty() {
                let joined = pvs.join(" ");
                let _ = writeln!(out, "        \"{}:{flag}\") words=\"{joined}\" ;;", info.id);
            } else if *is_path {
                let _ = writeln!(out, "        \"{}:{flag}\") is_path=1 ;;", info.id);
            }
        }
    }
    let _ = writeln!(out, "    esac");
    let _ = writeln!(out, "    if [[ -n \"$words\" ]]; then");
    let _ = writeln!(out, "        local item");
    let _ = writeln!(out, "        while IFS= read -r item; do");
    let _ = writeln!(out, "            COMPREPLY+=(\"${{prefix}}${{item}}\")");
    let _ = writeln!(out, "        done < <(compgen -W \"$words\" -- \"$cur\")");
    let _ = writeln!(out, "    elif [[ $is_path -eq 1 ]]; then");
    let _ = writeln!(out, "        local item");
    let _ = writeln!(out, "        while IFS= read -r item; do");
    let _ = writeln!(out, "            COMPREPLY+=(\"${{prefix}}${{item}}\")");
    let _ = writeln!(out, "        done < <(compgen -f -- \"$cur\")");
    let _ = writeln!(out, "    fi");
    let _ = writeln!(out, "}}");
    let _ = writeln!(out);

    let _ = writeln!(out, "_{bin}() {{");
    let _ = writeln!(out, "    local i cur prev");
    let _ = writeln!(out, "    COMPREPLY=()");
    let _ = writeln!(out, "    cur=\"${{COMP_WORDS[COMP_CWORD]}}\"");
    let _ = writeln!(out, "    prev=\"\"");
    let _ = writeln!(out, "    if [[ $COMP_CWORD -gt 0 ]]; then");
    let _ = writeln!(out, "        prev=\"${{COMP_WORDS[COMP_CWORD-1]}}\"");
    let _ = writeln!(out, "    fi");
    let _ = writeln!(out);
    let _ = writeln!(out, "    local cmd=\"{bin}\"");
    let _ = writeln!(out, "    local skip_next=0");
    let _ = writeln!(out, "    for ((i = 1; i < COMP_CWORD; i++)); do");
    let _ = writeln!(out, "        local word=\"${{COMP_WORDS[i]}}\"");
    let _ = writeln!(out, "        if [[ $skip_next -eq 1 ]]; then");
    let _ = writeln!(out, "            skip_next=0");
    let _ = writeln!(out, "            continue");
    let _ = writeln!(out, "        fi");
    let _ = writeln!(out, "        case \"$word\" in");
    let _ = writeln!(out, "            --*=*) continue ;;");
    let _ = writeln!(out, "            -*)");
    let _ = writeln!(
        out,
        "                if _{bin}_opt_takes_value \"$cmd\" \"$word\"; then"
    );
    let _ = writeln!(out, "                    skip_next=1");
    let _ = writeln!(out, "                fi");
    let _ = writeln!(out, "                continue");
    let _ = writeln!(out, "                ;;");
    let _ = writeln!(out, "        esac");
    let _ = writeln!(out, "        local next_cmd");
    let _ = writeln!(
        out,
        "        next_cmd=$(_{bin}_resolve_subcmd \"$cmd\" \"$word\")"
    );
    let _ = writeln!(out, "        if [[ -n \"$next_cmd\" ]]; then");
    let _ = writeln!(out, "            cmd=\"$next_cmd\"");
    let _ = writeln!(out, "        fi");
    let _ = writeln!(out, "    done");
    let _ = writeln!(out);
    let _ = writeln!(out, "    if [[ $skip_next -eq 1 ]]; then");
    let _ = writeln!(
        out,
        "        _{bin}_complete_opt_value \"$cmd\" \"$prev\" \"$cur\" \"\""
    );
    let _ = writeln!(out, "        return 0");
    let _ = writeln!(out, "    fi");
    let _ = writeln!(out);
    let _ = writeln!(out, "    if [[ \"$cur\" == --*=* ]]; then");
    let _ = writeln!(out, "        local opt=\"${{cur%%=*}}\"");
    let _ = writeln!(out, "        local val=\"${{cur#*=}}\"");
    let _ = writeln!(
        out,
        "        _{bin}_complete_opt_value \"$cmd\" \"$opt\" \"$val\" \"${{opt}}=\""
    );
    let _ = writeln!(out, "        return 0");
    let _ = writeln!(out, "    fi");
    let _ = writeln!(out);
    let _ = writeln!(out, "    if [[ \"$cur\" == -* ]]; then");
    let _ = writeln!(out, "        local flags=\"\"");
    let _ = writeln!(out, "        case \"$cmd\" in");
    for info in &cmds {
        let joined = info.flags.join(" ");
        let _ = writeln!(out, "            \"{}\") flags=\"{joined}\" ;;", info.id);
    }
    let _ = writeln!(out, "        esac");
    let _ = writeln!(
        out,
        "        COMPREPLY=($(compgen -W \"$flags\" -- \"$cur\"))"
    );
    let _ = writeln!(out, "        return 0");
    let _ = writeln!(out, "    fi");
    let _ = writeln!(out);
    let _ = writeln!(out, "    local words=\"\" is_path=0");
    let _ = writeln!(out, "    case \"$cmd\" in");
    for info in &cmds {
        if !info.subcommands.is_empty() {
            let mut seen = BTreeSet::new();
            let sub_names: Vec<&str> = info
                .subcommands
                .iter()
                .filter(|(name, _)| seen.insert(name.as_str()))
                .map(|(name, _)| name.as_str())
                .collect();
            let joined = sub_names.join(" ");
            let _ = writeln!(out, "        \"{}\") words=\"{joined}\" ;;", info.id);
        } else if !info.positional_values.is_empty() {
            let joined = info.positional_values.join(" ");
            let _ = writeln!(out, "        \"{}\") words=\"{joined}\" ;;", info.id);
        } else if info.positional_is_path {
            let _ = writeln!(out, "        \"{}\") is_path=1 ;;", info.id);
        }
    }
    let _ = writeln!(out, "    esac");
    let _ = writeln!(out, "    if [[ -n \"$words\" ]]; then");
    let _ = writeln!(
        out,
        "        COMPREPLY=($(compgen -W \"$words\" -- \"$cur\"))"
    );
    let _ = writeln!(out, "    elif [[ $is_path -eq 1 ]]; then");
    let _ = writeln!(out, "        COMPREPLY=($(compgen -f -- \"$cur\"))");
    let _ = writeln!(out, "    fi");
    let _ = writeln!(out, "}}");
    let _ = writeln!(out);
    let _ = writeln!(out, "complete -F _{bin} -o bashdefault -o default {bin}");
    out
}

// ---------------------------------------------------------------------------
// Zsh generator
// ---------------------------------------------------------------------------

fn escape_zsh_sq(s: &str) -> String {
    s.replace('\'', "'\\''")
}

fn escape_zsh_arg_desc(s: &str) -> String {
    let escaped = s
        .replace('\\', "\\\\")
        .replace('[', "\\[")
        .replace(']', "\\]")
        .replace(':', "\\:");
    escape_zsh_sq(&escaped)
}

fn zsh_opt_spec(arg: &Arg) -> Vec<String> {
    let desc = escape_zsh_arg_desc(&arg_description(arg));
    let repeatable = if arg_is_repeatable(arg) { "*" } else { "" };
    let val_spec = if arg_takes_value(arg) {
        let vname = escape_zsh_arg_desc(&value_name(arg));
        let pvs = arg_possible_values(arg);
        if !pvs.is_empty() {
            let choices = pvs
                .into_iter()
                .map(|(name, _)| escape_zsh_sq(&name))
                .collect::<Vec<_>>()
                .join(" ");
            format!(":{vname}:({choices})")
        } else if arg_is_path(arg) {
            format!(":{vname}:_files")
        } else {
            format!(":{vname}: ")
        }
    } else {
        String::new()
    };

    let short = arg.get_short();
    let long = arg.get_long();
    let mut specs = Vec::new();
    match (short, long) {
        (Some(s), Some(l)) => {
            if repeatable.is_empty() {
                specs.push(format!("'(-{s} --{l})'{{-{s},--{l}}}'[{desc}]{val_spec}'"));
            } else {
                specs.push(format!("'{repeatable}--{l}[{desc}]{val_spec}'"));
                specs.push(format!("'{repeatable}-{s}[{desc}]{val_spec}'"));
            }
        }
        (Some(s), None) => {
            specs.push(format!("'{repeatable}-{s}[{desc}]{val_spec}'"));
        }
        (None, Some(l)) => {
            specs.push(format!("'{repeatable}--{l}[{desc}]{val_spec}'"));
        }
        (None, None) => {}
    }
    specs
}

fn write_zsh_fn(cmd: &Command, path: &[String], out: &mut String) {
    let fn_name = format!("_{}", sanitize_ident(path));
    let subs = visible_subcommands(cmd);
    let opts = visible_options(cmd);
    let positionals = visible_positionals(cmd);

    let _ = writeln!(out, "{fn_name}() {{");
    let _ = writeln!(out, "    local context state state_descr line");
    let _ = writeln!(out, "    typeset -A opt_args");
    let _ = writeln!(out);

    if !subs.is_empty() {
        let _ = writeln!(out, "    local -a commands");
        let _ = writeln!(out, "    commands=(");
        for sub in &subs {
            let desc = escape_zsh_sq(&cmd_description(sub));
            let _ = writeln!(out, "        '{}:{}'", sub.get_name(), desc);
            for alias in sub.get_visible_aliases() {
                let _ = writeln!(out, "        '{}:{}'", alias, desc);
            }
        }
        let _ = writeln!(out, "    )");
        let _ = writeln!(out);
    }

    let mut arg_lines = Vec::new();
    for arg in opts {
        arg_lines.extend(zsh_opt_spec(arg));
    }
    if !subs.is_empty() {
        arg_lines.push("'1: :->cmds'".to_string());
        arg_lines.push("'*::arg:->args'".to_string());
    } else {
        for (idx, pos) in positionals.iter().enumerate() {
            let vname = escape_zsh_arg_desc(&value_name(pos));
            let pvs = arg_possible_values(pos);
            let prefix = if pos.get_num_args().is_some_and(|r| r.max_values() > 1) {
                "*".to_string()
            } else {
                (idx + 1).to_string()
            };
            if !pvs.is_empty() {
                let choices = pvs
                    .into_iter()
                    .map(|(name, _)| escape_zsh_sq(&name))
                    .collect::<Vec<_>>()
                    .join(" ");
                arg_lines.push(format!("'{prefix}:{vname}:({choices})'"));
            } else if arg_is_path(pos) {
                arg_lines.push(format!("'{prefix}:{vname}:_files'"));
            } else {
                arg_lines.push(format!("'{prefix}:{vname}: '"));
            }
        }
    }

    if arg_lines.is_empty() {
        let _ = writeln!(out, "    _arguments -C && return 0");
    } else {
        let _ = writeln!(out, "    _arguments -C \\");
        for (idx, line) in arg_lines.iter().enumerate() {
            let suffix = if idx + 1 == arg_lines.len() {
                " && return 0"
            } else {
                " \\"
            };
            let _ = writeln!(out, "        {line}{suffix}");
        }
    }

    if !subs.is_empty() {
        let prompt = path.join(" ");
        let _ = writeln!(out);
        let _ = writeln!(out, "    case \"$state\" in");
        let _ = writeln!(out, "        cmds)");
        let _ = writeln!(
            out,
            "            _describe -t commands '{prompt} command' commands"
        );
        let _ = writeln!(out, "            ;;");
        let _ = writeln!(out, "        args)");
        let _ = writeln!(out, "            case \"$line[1]\" in");
        for sub in &subs {
            let mut child_path = path.to_vec();
            child_path.push(sub.get_name().to_string());
            let child_fn = format!("_{}", sanitize_ident(&child_path));
            let mut patterns = vec![sub.get_name().to_string()];
            for alias in sub.get_visible_aliases() {
                patterns.push(alias.to_string());
            }
            let _ = writeln!(out, "                {}) {child_fn} ;;", patterns.join("|"));
        }
        let _ = writeln!(out, "            esac");
        let _ = writeln!(out, "            ;;");
        let _ = writeln!(out, "    esac");
    }
    let _ = writeln!(out, "}}");
    let _ = writeln!(out);

    for sub in subs {
        let mut child_path = path.to_vec();
        child_path.push(sub.get_name().to_string());
        write_zsh_fn(sub, &child_path, out);
    }
}

fn generate_zsh(cmd: &Command) -> String {
    let bin = cmd.get_name().to_string();
    let mut out = String::new();
    let _ = writeln!(out, "#compdef {bin}");
    let _ = writeln!(out, "# Generated by `{bin} completions zsh`.");
    let _ = writeln!(out);
    let _ = writeln!(out, "autoload -Uz is-at-least");
    let _ = writeln!(out);
    write_zsh_fn(cmd, std::slice::from_ref(&bin), &mut out);
    let _ = writeln!(out, "if [ \"$funcstack[1]\" = \"_{bin}\" ]; then");
    let _ = writeln!(out, "    _{bin} \"$@\"");
    let _ = writeln!(out, "else");
    let _ = writeln!(out, "    compdef _{bin} {bin}");
    let _ = writeln!(out, "fi");
    out
}

// ---------------------------------------------------------------------------
// Fish generator
// ---------------------------------------------------------------------------

fn escape_fish_sq(s: &str) -> String {
    s.replace('\\', "\\\\").replace('\'', "\\'")
}

struct FishTraversal {
    value_flags: BTreeMap<String, BTreeSet<String>>,
    subcmd_transitions: BTreeMap<(String, String), String>,
    rules: Vec<String>,
}

fn collect_fish(cmd: &Command, bin: &str, path: &[String], state: &mut FishTraversal) {
    let path_str = path.join(" ");
    let cond = format!("__hegn_cmd_is '{}'", escape_fish_sq(&path_str));
    let subs = visible_subcommands(cmd);

    let mut path_value_flags = BTreeSet::new();
    for arg in visible_options(cmd) {
        let takes_val = arg_takes_value(arg);
        if takes_val {
            for flag in opt_flags(arg) {
                path_value_flags.insert(flag);
            }
        }

        // Global flags like --config, --json, -h/--help are duplicated on
        // every subcommand after `cmd.build()`, so emit them for this path
        // specifically to avoid duplicate Fish completions.
        let mut rule = format!("complete -c {bin} -n \"{cond}\"");
        if let Some(short) = arg.get_short() {
            let _ = write!(rule, " -s {short}");
        }
        if let Some(long) = arg.get_long() {
            let _ = write!(rule, " -l {long}");
        }
        let desc = escape_fish_sq(&arg_description(arg));
        if !desc.is_empty() {
            let _ = write!(rule, " -d '{desc}'");
        }
        if takes_val {
            let pvs = arg_possible_values(arg);
            if !pvs.is_empty() {
                let choices = pvs
                    .into_iter()
                    .map(|(name, _)| escape_fish_sq(&name))
                    .collect::<Vec<_>>()
                    .join(" ");
                let _ = write!(rule, " -x -a '{choices}'");
            } else if arg_is_path(arg) {
                let _ = write!(rule, " -r -F");
            } else {
                let _ = write!(rule, " -x");
            }
        }
        state.rules.push(rule);
    }
    if !path_value_flags.is_empty() {
        state.value_flags.insert(path_str.clone(), path_value_flags);
    }

    for sub in &subs {
        let mut next_path = path.to_vec();
        next_path.push(sub.get_name().to_string());
        let next_str = next_path.join(" ");
        let desc = escape_fish_sq(&cmd_description(sub));

        state.subcmd_transitions.insert(
            (path_str.clone(), sub.get_name().to_string()),
            next_str.clone(),
        );
        let mut rule = format!(
            "complete -c {bin} -n \"{cond}\" -f -a '{}'",
            escape_fish_sq(sub.get_name())
        );
        if !desc.is_empty() {
            let _ = write!(rule, " -d '{desc}'");
        }
        state.rules.push(rule);

        for alias in sub.get_visible_aliases() {
            state
                .subcmd_transitions
                .insert((path_str.clone(), alias.to_string()), next_str.clone());
            let mut alias_rule = format!(
                "complete -c {bin} -n \"{cond}\" -f -a '{}'",
                escape_fish_sq(alias)
            );
            if !desc.is_empty() {
                let _ = write!(alias_rule, " -d '{desc}'");
            }
            state.rules.push(alias_rule);
        }

        collect_fish(sub, bin, &next_path, state);
    }

    if subs.is_empty() {
        let positionals = visible_positionals(cmd);
        let mut has_path = false;
        let mut has_choices = false;
        for pos in positionals {
            let pvs = arg_possible_values(pos);
            if !pvs.is_empty() {
                has_choices = true;
                for (name, desc) in pvs {
                    let mut rule = format!(
                        "complete -c {bin} -n \"{cond}\" -f -a '{}'",
                        escape_fish_sq(&name)
                    );
                    if !desc.is_empty() {
                        let _ = write!(rule, " -d '{}'", escape_fish_sq(&desc));
                    }
                    state.rules.push(rule);
                }
            } else if arg_is_path(pos) {
                has_path = true;
            }
        }
        if !has_path && !has_choices {
            // Suppress stray file completions on commands whose positionals are
            // VM/project/snapshot names unless a path is explicitly expected.
            state
                .rules
                .push(format!("complete -c {bin} -n \"{cond}\" -f"));
        }
    }
}

fn generate_fish(cmd: &Command) -> String {
    let bin = cmd.get_name().to_string();
    let mut state = FishTraversal {
        value_flags: BTreeMap::new(),
        subcmd_transitions: BTreeMap::new(),
        rules: Vec::new(),
    };
    collect_fish(cmd, &bin, &[], &mut state);

    let mut out = String::new();
    let _ = writeln!(out, "# Generated by `{bin} completions fish`.");
    let _ = writeln!(out);
    let _ = writeln!(out, "function __hegn_takes_value");
    let _ = writeln!(out, "    switch \"$argv[1]:$argv[2]\"");
    for (path, flags) in &state.value_flags {
        let cases = flags
            .iter()
            .map(|f| format!("'{}:{}'", escape_fish_sq(path), escape_fish_sq(f)))
            .collect::<Vec<_>>()
            .join(" ");
        let _ = writeln!(out, "        case {cases}");
        let _ = writeln!(out, "            return 0");
    }
    let _ = writeln!(out, "        case '*'");
    let _ = writeln!(out, "            return 1");
    let _ = writeln!(out, "    end");
    let _ = writeln!(out, "end");
    let _ = writeln!(out);

    let _ = writeln!(out, "function __hegn_resolve_subcmd");
    let _ = writeln!(out, "    switch \"$argv[1]:$argv[2]\"");
    for ((path, tok), next) in &state.subcmd_transitions {
        let _ = writeln!(
            out,
            "        case '{}:{}'",
            escape_fish_sq(path),
            escape_fish_sq(tok)
        );
        let _ = writeln!(out, "            echo '{}'", escape_fish_sq(next));
    }
    let _ = writeln!(out, "    end");
    let _ = writeln!(out, "end");
    let _ = writeln!(out);

    let _ = writeln!(out, "function __hegn_cmd_path");
    let _ = writeln!(out, "    set -l tokens (commandline -opc)");
    let _ = writeln!(out, "    set -e tokens[1]");
    let _ = writeln!(out, "    set -l path ''");
    let _ = writeln!(out, "    set -l skip_next 0");
    let _ = writeln!(out, "    for tok in $tokens");
    let _ = writeln!(out, "        if test $skip_next -eq 1");
    let _ = writeln!(out, "            set skip_next 0");
    let _ = writeln!(out, "            continue");
    let _ = writeln!(out, "        end");
    let _ = writeln!(out, "        switch $tok");
    let _ = writeln!(out, "            case '--*=*'");
    let _ = writeln!(out, "                continue");
    let _ = writeln!(out, "            case '-*'");
    let _ = writeln!(
        out,
        "                if __hegn_takes_value \"$path\" \"$tok\""
    );
    let _ = writeln!(out, "                    set skip_next 1");
    let _ = writeln!(out, "                end");
    let _ = writeln!(out, "                continue");
    let _ = writeln!(out, "        end");
    let _ = writeln!(
        out,
        "        set -l next (__hegn_resolve_subcmd \"$path\" \"$tok\")"
    );
    let _ = writeln!(out, "        if test -n \"$next\"");
    let _ = writeln!(out, "            set path \"$next\"");
    let _ = writeln!(out, "        end");
    let _ = writeln!(out, "    end");
    let _ = writeln!(out, "    echo $path");
    let _ = writeln!(out, "end");
    let _ = writeln!(out);

    let _ = writeln!(out, "function __hegn_cmd_is");
    let _ = writeln!(out, "    set -l cur (__hegn_cmd_path)");
    let _ = writeln!(out, "    test \"$cur\" = \"$argv[1]\"");
    let _ = writeln!(out, "end");
    let _ = writeln!(out);

    for rule in state.rules {
        let _ = writeln!(out, "{rule}");
    }
    out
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
    fn generated_completions_include_commands_enums_and_exclude_hidden_items() {
        for shell in CompletionShell::ALL {
            let script = generate(shell);
            assert!(!script.is_empty(), "{shell:?} script must not be empty");

            for expected in [
                "projects",
                "project",
                "open",
                "attach",
                "launch",
                "logs",
                "vm",
                "snapshot",
                "check",
                "config",
                "profile",
                "skills",
                "images",
                "network",
                "doctor",
                "benchmark",
                "completions",
                "sync-back",
                "opencode",
                "claude-code",
                "worktree",
                "herdr",
                "bash",
                "zsh",
                "fish",
            ] {
                assert!(
                    script.contains(expected),
                    "{shell:?} script is missing '{expected}'"
                );
            }

            let flags = match shell {
                CompletionShell::Fish => ["-l config", "-l json", "-l harness"],
                CompletionShell::Bash | CompletionShell::Zsh => ["--config", "--json", "--harness"],
            };
            for flag in flags {
                assert!(
                    script.contains(flag),
                    "{shell:?} script is missing '{flag}'"
                );
            }

            for hidden in ["explicit-endpoints", "sandbox"] {
                assert!(
                    !script.contains(hidden),
                    "{shell:?} script must not expose hidden '{hidden}'"
                );
            }
        }
    }

    #[test]
    fn zsh_and_bash_headers_and_fish_helpers_are_present() {
        let bash = generate(CompletionShell::Bash);
        assert!(bash.contains("complete -F _hegn -o bashdefault -o default hegn"));

        let zsh = generate(CompletionShell::Zsh);
        assert!(zsh.starts_with("#compdef hegn\n"));
        assert!(zsh.contains("compdef _hegn hegn"));

        let fish = generate(CompletionShell::Fish);
        assert!(fish.contains("function __hegn_cmd_path"));
        assert!(fish.contains("complete -c hegn "));
    }

    #[test]
    fn install_to_writes_file_and_refuses_symlinks() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("completions/_hegn");
        install_to(CompletionShell::Zsh, &target).unwrap();
        assert!(target.is_file());
        let contents = fs::read_to_string(&target).unwrap();
        assert!(contents.starts_with("#compdef hegn\n"));

        #[cfg(unix)]
        {
            let real = dir.path().join("real");
            fs::write(&real, "keep").unwrap();
            let link = dir.path().join("link");
            std::os::unix::fs::symlink(&real, &link).unwrap();
            assert!(install_to(CompletionShell::Fish, &link).is_err());
            assert_eq!(fs::read_to_string(&real).unwrap(), "keep");
        }
    }
}
