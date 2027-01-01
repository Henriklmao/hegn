//! Shell completion script generation, `$SHELL` detection, and user-local
//! installation for `bash`, `zsh`, and `fish`.
//!
//! Completion scripts are generated directly from [`Cli::command`] so every
//! subcommand, flag, option, and `ValueEnum` stays in sync with the clap AST
//! while hidden legacy commands, hidden flags, the auto-generated `help`
//! subcommand tree and duplicate command aliases stay out of the suggestions.
//! Project, VM, snapshot, harness and toolchain-profile values are resolved at
//! completion time through the hidden `hegn __complete <kind>` command.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use anyhow::Result;
use clap::{Arg, Command, CommandFactory, ValueHint};

pub use hegn_completions::{
    CompletionShell, InstallReport, ShellStatus, detect_shell, detect_shell_from, existing_install,
    existing_install_path, is_installed, status_all, user_install_path,
};

use super::args::{Cli, CompletionValueKind, HarnessArg};

/// Generate the completion script for `shell` from the `hegn` CLI definition.
pub fn generate(shell: CompletionShell) -> String {
    let mut cmd = Cli::command();
    generate_for_command(&mut cmd, shell)
}

/// Install the generated completion script for `shell`.
pub fn install(shell: CompletionShell) -> Result<InstallReport> {
    hegn_completions::install(shell, &generate(shell))
}

/// Write the generated completion script for `shell` to an explicit `path`.
pub fn install_to(shell: CompletionShell, path: &Path) -> Result<()> {
    hegn_completions::install_to(path, &generate(shell))
}

/// Generate the completion script for an arbitrary clap [`Command`].
///
/// The command is modified in place: the auto-generated `help` subcommand tree
/// is disabled recursively before `build()` so completion scripts never
/// enumerate `hegn help ...` (the real CLI keeps its `help` subcommand).
pub fn generate_for_command(cmd: &mut Command, shell: CompletionShell) -> String {
    prepare_command(cmd);
    cmd.build();
    match shell {
        CompletionShell::Bash => generate_bash(cmd),
        CompletionShell::Zsh => generate_zsh(cmd),
        CompletionShell::Fish => generate_fish(cmd),
    }
}

fn prepare_command(cmd: &mut Command) {
    let owned = std::mem::take(cmd);
    *cmd = owned.disable_help_subcommand(true);
    for sub in cmd.get_subcommands_mut() {
        prepare_command(sub);
    }
}

// ---------------------------------------------------------------------------
// Clap introspection helpers
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum PathKind {
    #[default]
    None,
    File,
    Dir,
    Any,
}

fn visible_subcommands(cmd: &Command) -> Vec<&Command> {
    cmd.get_subcommands()
        .filter(|sub| !sub.is_hide_set() && sub.get_name() != "help")
        .collect()
}

fn is_help_arg(arg: &Arg) -> bool {
    arg.get_id().as_str() == "help" || arg.get_long() == Some("help")
}

fn visible_options(cmd: &Command) -> Vec<&Arg> {
    cmd.get_arguments()
        .filter(|arg| {
            !arg.is_positional() && !arg.is_hide_set() && !arg.is_global_set() && !is_help_arg(arg)
        })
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

fn arg_path_kind(arg: &Arg) -> PathKind {
    match arg.get_value_hint() {
        ValueHint::DirPath => PathKind::Dir,
        ValueHint::FilePath | ValueHint::ExecutablePath => PathKind::File,
        ValueHint::AnyPath => PathKind::Any,
        _ => {
            if arg.get_value_parser().type_id() == clap::value_parser!(PathBuf).type_id() {
                let name = value_name(arg);
                if name == "DIR" {
                    PathKind::Dir
                } else {
                    PathKind::Any
                }
            } else {
                PathKind::None
            }
        }
    }
}

/// Dynamic values for a command path and argument.
fn dynamic_kind(path: &[String], arg: &Arg) -> Option<CompletionValueKind> {
    let value_type = arg.get_value_parser().type_id();
    // Only `HarnessArg` accepts the optional `none` value; plain `Harness`
    // arguments (profile show/path) use their static ValueEnum candidates so
    // completion never advertises a value clap rejects.
    if value_type == std::any::TypeId::of::<HarnessArg>() {
        return Some(CompletionValueKind::Harnesses);
    }

    let id = arg.get_id().as_str();
    match id {
        "profiles" => return Some(CompletionValueKind::Profiles),
        "vm" => return Some(CompletionValueKind::Vms),
        "project" | "parent" => return Some(CompletionValueKind::Projects),
        "selector" => return Some(CompletionValueKind::Selectors),
        "name" => {
            let first = path.first().map(String::as_str)?;
            let second = path.get(1).map(String::as_str);
            match (first, second) {
                ("vm", Some(sub)) if sub != "create" => return Some(CompletionValueKind::Vms),
                ("shell", Some("sync")) => return Some(CompletionValueKind::Selectors),
                ("snapshot", Some("restore" | "delete" | "show")) => {
                    return Some(CompletionValueKind::Snapshots);
                }
                _ => {}
            }
        }
        _ => {}
    }
    None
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

/// Bash and zsh keep the binary name as the first id component; the command
/// path used for dynamic-value decisions starts at the first real subcommand.
fn command_path(path: &[String]) -> &[String] {
    path.get(1..).unwrap_or(&[])
}

fn escape_bash_dq(value: &str) -> String {
    value
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('$', "\\$")
        .replace('`', "\\`")
}

fn escape_zsh_sq(value: &str) -> String {
    value.replace('\'', "'\\''")
}

fn escape_zsh_arg_desc(value: &str) -> String {
    let escaped = value
        .replace('\\', "\\\\")
        .replace('[', "\\[")
        .replace(']', "\\]")
        .replace(':', "\\:");
    escape_zsh_sq(&escaped)
}

fn escape_fish_sq(value: &str) -> String {
    value.replace('\\', "\\\\").replace('\'', "\\'")
}

fn zsh_dynamic_helper(kind: CompletionValueKind) -> &'static str {
    match kind {
        CompletionValueKind::Projects => "_hegn_complete_projects",
        CompletionValueKind::Vms => "_hegn_complete_vms",
        CompletionValueKind::Snapshots => "_hegn_complete_snapshots",
        CompletionValueKind::Harnesses => "_hegn_complete_harnesses",
        CompletionValueKind::Profiles => "_hegn_complete_profiles",
        CompletionValueKind::Selectors => "_hegn_complete_selectors",
    }
}

fn fish_dynamic_command(kind: CompletionValueKind) -> &'static str {
    match kind {
        CompletionValueKind::Projects => "projects",
        CompletionValueKind::Vms => "vms",
        CompletionValueKind::Snapshots => "snapshots",
        CompletionValueKind::Harnesses => "harnesses",
        CompletionValueKind::Profiles => "profiles",
        CompletionValueKind::Selectors => "selectors",
    }
}

// ---------------------------------------------------------------------------
// Bash generator
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct BashValueOpt {
    flag: String,
    values: Vec<String>,
    path: PathKind,
    dynamic: Option<CompletionValueKind>,
}

#[derive(Debug, Clone, Default)]
struct BashPositional {
    values: Vec<String>,
    path: PathKind,
    dynamic: Option<CompletionValueKind>,
}

#[derive(Debug, Clone, Default)]
struct BashCmdInfo {
    id: String,
    flags: Vec<String>,
    transitions: Vec<(String, String)>,
    suggestions: Vec<String>,
    value_opts: Vec<BashValueOpt>,
    positionals: Vec<BashPositional>,
}

fn collect_bash_cmds(cmd: &Command, path: &[String], out: &mut Vec<BashCmdInfo>) {
    let id = sanitize_ident(path);
    let cmd_path = command_path(path);
    let mut info = BashCmdInfo {
        id: id.clone(),
        ..BashCmdInfo::default()
    };

    for arg in visible_options(cmd) {
        let flags = opt_flags(arg);
        info.flags.extend(flags.iter().cloned());
        if arg_takes_value(arg) {
            let values = arg_possible_values(arg)
                .into_iter()
                .map(|(name, _)| name)
                .collect::<Vec<_>>();
            let path_kind = arg_path_kind(arg);
            let dynamic = dynamic_kind(cmd_path, arg);
            for flag in flags {
                info.value_opts.push(BashValueOpt {
                    flag,
                    values: values.clone(),
                    path: path_kind,
                    dynamic,
                });
            }
        }
    }

    for sub in visible_subcommands(cmd) {
        let mut child_path = path.to_vec();
        child_path.push(sub.get_name().to_string());
        let child_id = sanitize_ident(&child_path);
        info.suggestions.push(sub.get_name().to_string());
        info.transitions
            .push((sub.get_name().to_string(), child_id.clone()));
        for alias in sub.get_visible_aliases() {
            info.transitions.push((alias.to_string(), child_id.clone()));
        }
        collect_bash_cmds(sub, &child_path, out);
    }

    info.positionals = visible_positionals(cmd)
        .into_iter()
        .map(|pos| BashPositional {
            values: arg_possible_values(pos)
                .into_iter()
                .map(|(name, _)| name)
                .collect(),
            path: arg_path_kind(pos),
            dynamic: dynamic_kind(cmd_path, pos),
        })
        .collect();

    out.push(info);
}

fn bash_push(out: &mut String, line: &str) {
    out.push_str(line);
    out.push('\n');
}

fn bash_common_flags() -> &'static str {
    " -h --help --config --json"
}

fn generate_bash(cmd: &Command) -> String {
    let bin = cmd.get_name().to_string();
    let root_path = vec![bin.clone()];
    let mut cmds = Vec::new();
    collect_bash_cmds(cmd, &root_path, &mut cmds);

    let mut out = String::new();
    let _ = writeln!(out, "# Generated by `{bin} completions bash`.");
    let _ = writeln!(out, "_{bin}_opt_takes_value() {{");
    bash_push(&mut out, "    case \"$1:$2\" in");
    bash_push(&mut out, "        *:--config) return 0 ;;");
    let mut value_pairs = BTreeSet::new();
    for info in &cmds {
        for opt in &info.value_opts {
            value_pairs.insert(format!(
                "{}:{}",
                escape_bash_dq(&info.id),
                escape_bash_dq(&opt.flag)
            ));
        }
    }
    for pair in &value_pairs {
        let _ = writeln!(out, "        \"{pair}\") return 0 ;;");
    }
    bash_push(&mut out, "        *) return 1 ;;");
    bash_push(&mut out, "    esac");
    bash_push(&mut out, "}");
    bash_push(&mut out, "");

    let _ = writeln!(out, "_{bin}_resolve_subcmd() {{");
    bash_push(&mut out, "    case \"$1:$2\" in");
    for info in &cmds {
        for (token, target) in &info.transitions {
            let _ = writeln!(
                out,
                "        \"{}:{}\") printf '%s' \"{}\" ;;",
                escape_bash_dq(&info.id),
                escape_bash_dq(token),
                escape_bash_dq(target)
            );
        }
    }
    bash_push(&mut out, "    esac");
    bash_push(&mut out, "}");
    bash_push(&mut out, "");

    let _ = writeln!(out, "_{bin}_complete_opt_value() {{");
    bash_push(
        &mut out,
        "    local cmd=\"$1\" opt=\"$2\" cur=\"$3\" prefix=\"$4\"",
    );
    bash_push(
        &mut out,
        "    local words=\"\" is_path=0 is_dir=0 dynamic=\"\"",
    );
    bash_push(&mut out, "    case \"$cmd:$opt\" in");
    bash_push(&mut out, "        *:--config) is_path=1 ;;");
    for info in &cmds {
        for opt in &info.value_opts {
            let key = format!("{}:{}", escape_bash_dq(&info.id), escape_bash_dq(&opt.flag));
            if let Some(kind) = opt.dynamic {
                let _ = writeln!(
                    out,
                    "        \"{key}\") dynamic=\"{}\" ;;",
                    escape_bash_dq(fish_dynamic_command(kind))
                );
            } else if !opt.values.is_empty() {
                let joined = escape_bash_dq(&opt.values.join(" "));
                let _ = writeln!(out, "        \"{key}\") words=\"{joined}\" ;;");
            } else {
                match opt.path {
                    PathKind::Dir => {
                        let _ = writeln!(out, "        \"{key}\") is_dir=1 ;;");
                    }
                    PathKind::File | PathKind::Any => {
                        let _ = writeln!(out, "        \"{key}\") is_path=1 ;;");
                    }
                    PathKind::None => {}
                }
            }
        }
    }
    bash_push(&mut out, "    esac");
    bash_push(&mut out, "    if [[ -n \"$dynamic\" ]]; then");
    bash_push(&mut out, "        local item");
    bash_push(&mut out, "        while IFS= read -r item; do");
    bash_push(&mut out, "            COMPREPLY+=(\"${prefix}${item}\")");
    bash_push(
        &mut out,
        "        done < <(command hegn __complete \"$dynamic\" 2>/dev/null)",
    );
    bash_push(&mut out, "    elif [[ -n \"$words\" ]]; then");
    bash_push(&mut out, "        local item");
    bash_push(&mut out, "        while IFS= read -r item; do");
    bash_push(&mut out, "            COMPREPLY+=(\"${prefix}${item}\")");
    bash_push(
        &mut out,
        "        done < <(compgen -W \"$words\" -- \"$cur\")",
    );
    bash_push(&mut out, "    elif [[ $is_dir -eq 1 ]]; then");
    bash_push(&mut out, "        local item");
    bash_push(&mut out, "        while IFS= read -r item; do");
    bash_push(&mut out, "            COMPREPLY+=(\"${prefix}${item}\")");
    bash_push(&mut out, "        done < <(compgen -d -- \"$cur\")");
    bash_push(&mut out, "    elif [[ $is_path -eq 1 ]]; then");
    bash_push(&mut out, "        local item");
    bash_push(&mut out, "        while IFS= read -r item; do");
    bash_push(&mut out, "            COMPREPLY+=(\"${prefix}${item}\")");
    bash_push(&mut out, "        done < <(compgen -f -- \"$cur\")");
    bash_push(&mut out, "    fi");
    bash_push(&mut out, "}");
    bash_push(&mut out, "");

    let _ = writeln!(out, "_{bin}() {{");
    bash_push(&mut out, "    local i cur prev pos_index=0 prefix=\"\"");
    bash_push(&mut out, "    COMPREPLY=()");
    bash_push(&mut out, "    cur=\"${COMP_WORDS[COMP_CWORD]}\"");
    bash_push(&mut out, "    prev=\"\"");
    bash_push(&mut out, "    if [[ $COMP_CWORD -gt 0 ]]; then");
    bash_push(&mut out, "        prev=\"${COMP_WORDS[COMP_CWORD-1]}\"");
    bash_push(&mut out, "    fi");
    bash_push(&mut out, "");
    let _ = writeln!(out, "    local cmd=\"{}\"", escape_bash_dq(&bin));
    bash_push(&mut out, "    local skip_next=0");
    bash_push(&mut out, "    for ((i = 1; i < COMP_CWORD; i++)); do");
    bash_push(&mut out, "        local word=\"${COMP_WORDS[i]}\"");
    bash_push(&mut out, "        if [[ $skip_next -eq 1 ]]; then");
    bash_push(&mut out, "            skip_next=0");
    bash_push(&mut out, "            continue");
    bash_push(&mut out, "        fi");
    bash_push(&mut out, "        case \"$word\" in");
    bash_push(&mut out, "            --*=*) continue ;;");
    bash_push(&mut out, "            -*)");
    let _ = writeln!(
        out,
        "                if _{bin}_opt_takes_value \"$cmd\" \"$word\"; then"
    );
    bash_push(&mut out, "                    skip_next=1");
    bash_push(&mut out, "                fi");
    bash_push(&mut out, "                continue");
    bash_push(&mut out, "                ;;");
    bash_push(&mut out, "        esac");
    bash_push(&mut out, "        local next_cmd");
    let _ = writeln!(
        out,
        "        next_cmd=$(_{bin}_resolve_subcmd \"$cmd\" \"$word\")"
    );
    bash_push(&mut out, "        if [[ -n \"$next_cmd\" ]]; then");
    bash_push(&mut out, "            cmd=\"$next_cmd\"");
    bash_push(&mut out, "        else");
    bash_push(&mut out, "            pos_index=$((pos_index + 1))");
    bash_push(&mut out, "        fi");
    bash_push(&mut out, "    done");
    bash_push(&mut out, "");
    bash_push(&mut out, "    if [[ $skip_next -eq 1 ]]; then");
    let _ = writeln!(
        out,
        "        _{bin}_complete_opt_value \"$cmd\" \"$prev\" \"$cur\" \"\""
    );
    bash_push(&mut out, "        return 0");
    bash_push(&mut out, "    fi");
    bash_push(&mut out, "");
    bash_push(&mut out, "    if [[ \"$cur\" == --*=* ]]; then");
    bash_push(&mut out, "        local opt=\"${cur%%=*}\"");
    bash_push(&mut out, "        local val=\"${cur#*=}\"");
    let _ = writeln!(
        out,
        "        _{bin}_complete_opt_value \"$cmd\" \"$opt\" \"$val\" \"${{opt}}=\""
    );
    bash_push(&mut out, "        return 0");
    bash_push(&mut out, "    fi");
    bash_push(&mut out, "");
    bash_push(&mut out, "    if [[ \"$cur\" == -* ]]; then");
    let _ = writeln!(out, "        local flags=\"{}\"", bash_common_flags());
    bash_push(&mut out, "        case \"$cmd\" in");
    for info in &cmds {
        if info.flags.is_empty() {
            continue;
        }
        let joined = info
            .flags
            .iter()
            .map(|flag| escape_bash_dq(flag))
            .collect::<Vec<_>>()
            .join(" ");
        let _ = writeln!(
            out,
            "            \"{}\") flags+=\" {joined}\" ;;",
            escape_bash_dq(&info.id)
        );
    }
    bash_push(&mut out, "        esac");
    bash_push(
        &mut out,
        "        COMPREPLY=($(compgen -W \"$flags\" -- \"$cur\"))",
    );
    bash_push(&mut out, "        return 0");
    bash_push(&mut out, "    fi");
    bash_push(&mut out, "");
    bash_push(
        &mut out,
        "    local words=\"\" is_path=0 is_dir=0 dynamic=\"\"",
    );
    bash_push(&mut out, "    case \"$cmd\" in");
    for info in &cmds {
        if !info.suggestions.is_empty() {
            let names = info.suggestions.join(" ");
            let _ = writeln!(
                out,
                "        \"{}\") words=\"{}\" ;;",
                escape_bash_dq(&info.id),
                escape_bash_dq(&names)
            );
            continue;
        }
        if info.positionals.is_empty() {
            continue;
        }
        let _ = writeln!(out, "        \"{}\")", escape_bash_dq(&info.id));
        bash_push(&mut out, "            case \"$pos_index\" in");
        for (index, pos) in info.positionals.iter().enumerate() {
            let mut action = String::new();
            if let Some(kind) = pos.dynamic {
                action = format!("dynamic=\"{}\"", escape_bash_dq(fish_dynamic_command(kind)));
            } else if !pos.values.is_empty() {
                action = format!("words=\"{}\"", escape_bash_dq(&pos.values.join(" ")));
            } else {
                match pos.path {
                    PathKind::Dir => action = "is_dir=1".to_string(),
                    PathKind::File | PathKind::Any => action = "is_path=1".to_string(),
                    PathKind::None => {}
                }
            }
            if !action.is_empty() {
                let _ = writeln!(out, "                {index}) {action} ;;");
            }
        }
        bash_push(&mut out, "            esac");
        bash_push(&mut out, "            ;;");
    }
    bash_push(&mut out, "    esac");
    bash_push(&mut out, "    if [[ -n \"$dynamic\" ]]; then");
    bash_push(
        &mut out,
        "        compopt +o default +o bashdefault 2>/dev/null || true",
    );
    bash_push(&mut out, "        local item");
    bash_push(&mut out, "        while IFS= read -r item; do");
    bash_push(&mut out, "            COMPREPLY+=(\"${item}\")");
    bash_push(
        &mut out,
        "        done < <(command hegn __complete \"$dynamic\" 2>/dev/null)",
    );
    bash_push(&mut out, "    elif [[ -n \"$words\" ]]; then");
    bash_push(
        &mut out,
        "        compopt +o default +o bashdefault 2>/dev/null || true",
    );
    bash_push(
        &mut out,
        "        COMPREPLY=($(compgen -W \"$words\" -- \"$cur\"))",
    );
    bash_push(&mut out, "    elif [[ $is_dir -eq 1 ]]; then");
    bash_push(
        &mut out,
        "        compopt +o default +o bashdefault 2>/dev/null || true",
    );
    bash_push(&mut out, "        COMPREPLY=($(compgen -d -- \"$cur\"))");
    bash_push(&mut out, "    elif [[ $is_path -eq 1 ]]; then");
    bash_push(&mut out, "        COMPREPLY=($(compgen -f -- \"$cur\"))");
    bash_push(&mut out, "    else");
    bash_push(
        &mut out,
        "        compopt +o default +o bashdefault 2>/dev/null || true",
    );
    bash_push(&mut out, "    fi");
    bash_push(&mut out, "}");
    bash_push(&mut out, "");
    let _ = writeln!(out, "complete -F _{bin} -o bashdefault -o default {bin}");
    out
}

// ---------------------------------------------------------------------------
// Zsh generator
// ---------------------------------------------------------------------------

fn zsh_opt_spec(arg: &Arg, path: &[String]) -> Vec<String> {
    let desc = escape_zsh_arg_desc(&arg_description(arg));
    let repeatable = if arg_is_repeatable(arg) { "*" } else { "" };
    let dynamic = dynamic_kind(path, arg);
    let val_spec = if arg_takes_value(arg) {
        let vname = escape_zsh_arg_desc(&value_name(arg));
        if let Some(kind) = dynamic {
            format!(":{vname}:{}", zsh_dynamic_helper(kind))
        } else {
            let pvs = arg_possible_values(arg);
            if !pvs.is_empty() {
                let choices = pvs
                    .into_iter()
                    .map(|(name, _)| escape_zsh_sq(&name))
                    .collect::<Vec<_>>()
                    .join(" ");
                format!(":{vname}:({choices})")
            } else {
                match arg_path_kind(arg) {
                    PathKind::Dir => format!(":{vname}:_files -/"),
                    PathKind::File | PathKind::Any => format!(":{vname}:_files"),
                    PathKind::None => format!(":{vname}: "),
                }
            }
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
    let cmd_path = command_path(path);
    let subs = visible_subcommands(cmd);
    let opts = visible_options(cmd);
    let positionals = visible_positionals(cmd);

    let _ = writeln!(out, "{fn_name}() {{");
    bash_push(out, "    local context state state_descr line");
    bash_push(out, "    typeset -A opt_args");
    bash_push(out, "");

    if !subs.is_empty() {
        bash_push(out, "    local -a commands");
        bash_push(out, "    commands=(");
        for sub in &subs {
            let desc = escape_zsh_sq(&cmd_description(sub));
            let _ = writeln!(out, "        '{}:{}'", sub.get_name(), desc);
        }
        bash_push(out, "    )");
        bash_push(out, "");
    }

    let mut arg_lines = Vec::new();
    for arg in opts {
        arg_lines.extend(zsh_opt_spec(arg, cmd_path));
    }
    if !subs.is_empty() {
        arg_lines.push("'1: :->cmds'".to_string());
        arg_lines.push("'*::arg:->args'".to_string());
    } else {
        for (idx, pos) in positionals.iter().enumerate() {
            let vname = escape_zsh_arg_desc(&value_name(pos));
            let dynamic = dynamic_kind(cmd_path, pos);
            let pvs = arg_possible_values(pos);
            let prefix = if pos.get_num_args().is_some_and(|r| r.max_values() > 1) {
                "*".to_string()
            } else {
                (idx + 1).to_string()
            };
            if let Some(kind) = dynamic {
                arg_lines.push(format!("'{prefix}:{vname}:{}'", zsh_dynamic_helper(kind)));
            } else if !pvs.is_empty() {
                let choices = pvs
                    .into_iter()
                    .map(|(name, _)| escape_zsh_sq(&name))
                    .collect::<Vec<_>>()
                    .join(" ");
                arg_lines.push(format!("'{prefix}:{vname}:({choices})'"));
            } else {
                match arg_path_kind(pos) {
                    PathKind::Dir => arg_lines.push(format!("'{prefix}:{vname}:_files -/'")),
                    PathKind::File | PathKind::Any => {
                        arg_lines.push(format!("'{prefix}:{vname}:_files'"));
                    }
                    PathKind::None => arg_lines.push(format!("'{prefix}:{vname}: '")),
                }
            }
        }
    }

    if arg_lines.is_empty() {
        bash_push(
            out,
            "    _arguments -C \"${_hegn_global_opts[@]}\" && return 0",
        );
    } else {
        bash_push(out, "    _arguments -C \"${_hegn_global_opts[@]}\" \\");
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
        bash_push(out, "");
        bash_push(out, "    case \"$state\" in");
        bash_push(out, "        cmds)");
        let _ = writeln!(
            out,
            "            _describe -t commands '{prompt} command' commands"
        );
        bash_push(out, "            ;;");
        bash_push(out, "        args)");
        bash_push(out, "            case \"$line[1]\" in");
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
        bash_push(out, "            esac");
        bash_push(out, "            ;;");
        bash_push(out, "    esac");
    }
    bash_push(out, "}");
    bash_push(out, "");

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
    bash_push(&mut out, "");
    bash_push(&mut out, "_hegn_complete_values() {");
    bash_push(&mut out, "    local kind=\"$1\"");
    bash_push(&mut out, "    local -a values");
    bash_push(
        &mut out,
        "    values=(${(f)\"$(command hegn __complete \"$kind\" 2>/dev/null)\"})",
    );
    bash_push(&mut out, "    (( ${#values} )) && compadd -a values");
    bash_push(&mut out, "}");
    bash_push(
        &mut out,
        "_hegn_complete_projects() { _hegn_complete_values projects }",
    );
    bash_push(
        &mut out,
        "_hegn_complete_vms() { _hegn_complete_values vms }",
    );
    bash_push(
        &mut out,
        "_hegn_complete_snapshots() { _hegn_complete_values snapshots }",
    );
    bash_push(
        &mut out,
        "_hegn_complete_harnesses() { _hegn_complete_values harnesses }",
    );
    bash_push(
        &mut out,
        "_hegn_complete_profiles() { _hegn_complete_values profiles }",
    );
    bash_push(
        &mut out,
        "_hegn_complete_selectors() { _hegn_complete_values selectors }",
    );
    bash_push(&mut out, "");
    bash_push(&mut out, "typeset -ga _hegn_global_opts");
    bash_push(&mut out, "_hegn_global_opts=(");
    bash_push(
        &mut out,
        "    '--config[Path to config.toml (defaults to ~/.config/hegn/config.toml)]:PATH:_files'",
    );
    bash_push(
        &mut out,
        "    '--json[Emit machine-readable JSON where supported]'",
    );
    bash_push(&mut out, "    '(-h --help)-h[Print help]'");
    bash_push(&mut out, "    '(-h --help)--help[Print help]'");
    bash_push(&mut out, ")");
    bash_push(&mut out, "");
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

struct FishTraversal {
    value_flags: BTreeMap<String, BTreeSet<String>>,
    subcmd_transitions: BTreeMap<(String, String), String>,
    rules: Vec<String>,
}

impl FishTraversal {
    fn push_rule(&mut self, rule: String) {
        if !self.rules.contains(&rule) {
            self.rules.push(rule);
        }
    }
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
            if let Some(kind) = dynamic_kind(path, arg) {
                let _ = write!(
                    rule,
                    " -x -a '(command hegn __complete {} 2>/dev/null)'",
                    fish_dynamic_command(kind)
                );
            } else {
                let pvs = arg_possible_values(arg);
                if !pvs.is_empty() {
                    let choices = pvs
                        .into_iter()
                        .map(|(name, _)| escape_fish_sq(&name))
                        .collect::<Vec<_>>()
                        .join(" ");
                    let _ = write!(rule, " -x -a '{choices}'");
                } else {
                    match arg_path_kind(arg) {
                        PathKind::Dir => {
                            let _ = write!(rule, " -x -a '(__fish_complete_directories)'");
                        }
                        PathKind::File | PathKind::Any => {
                            let _ = write!(rule, " -r -F");
                        }
                        PathKind::None => {
                            let _ = write!(rule, " -x");
                        }
                    }
                }
            }
        }
        state.push_rule(rule);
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
        for alias in sub.get_visible_aliases() {
            state
                .subcmd_transitions
                .insert((path_str.clone(), alias.to_string()), next_str.clone());
        }

        let mut rule = format!(
            "complete -c {bin} -n \"{cond}\" -f -a '{}'",
            escape_fish_sq(sub.get_name())
        );
        if !desc.is_empty() {
            let _ = write!(rule, " -d '{desc}'");
        }
        state.push_rule(rule);

        collect_fish(sub, bin, &next_path, state);
    }

    if subs.is_empty() {
        let positionals = visible_positionals(cmd);
        let mut has_path = false;
        for (index, pos) in positionals.into_iter().enumerate() {
            let cond = format!("{cond}; and test (__hegn_pos_index) -eq {index}");
            if let Some(kind) = dynamic_kind(path, pos) {
                state.push_rule(format!(
                    "complete -c {bin} -n \"{cond}\" -f -a '(command hegn __complete {} 2>/dev/null)'",
                    fish_dynamic_command(kind)
                ));
                continue;
            }
            let pvs = arg_possible_values(pos);
            if !pvs.is_empty() {
                let choices = pvs
                    .into_iter()
                    .map(|(name, _)| escape_fish_sq(&name))
                    .collect::<Vec<_>>()
                    .join(" ");
                state.push_rule(format!("complete -c {bin} -n \"{cond}\" -f -a '{choices}'"));
                continue;
            }
            match arg_path_kind(pos) {
                PathKind::Dir => {
                    state.push_rule(format!(
                        "complete -c {bin} -n \"{cond}\" -f -a '(__fish_complete_directories)'"
                    ));
                }
                PathKind::File | PathKind::Any => {
                    has_path = true;
                    state.push_rule(format!("complete -c {bin} -n \"{cond}\" -F"));
                }
                PathKind::None => {}
            }
        }
        if !has_path {
            // Suppress stray file completions on commands whose positionals
            // are VM/project/snapshot names or fixed choices. File/AnyPath
            // positionals set `has_path` and keep the shell's file fallback.
            state.push_rule(format!("complete -c {bin} -n \"{cond}\" -f"));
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
    bash_push(&mut out, "");
    bash_push(&mut out, "function __hegn_takes_value");
    bash_push(&mut out, "    switch \"$argv[1]:$argv[2]\"");
    bash_push(&mut out, "        case '*:--config'");
    bash_push(&mut out, "            return 0");
    for (path, flags) in &state.value_flags {
        let cases = flags
            .iter()
            .map(|flag| format!("'{}:{}'", escape_fish_sq(path), escape_fish_sq(flag)))
            .collect::<Vec<_>>()
            .join(" ");
        let _ = writeln!(out, "        case {cases}");
        bash_push(&mut out, "            return 0");
    }
    bash_push(&mut out, "        case '*'");
    bash_push(&mut out, "            return 1");
    bash_push(&mut out, "    end");
    bash_push(&mut out, "end");
    bash_push(&mut out, "");

    bash_push(&mut out, "function __hegn_resolve_subcmd");
    bash_push(&mut out, "    switch \"$argv[1]:$argv[2]\"");
    for ((path, tok), next) in &state.subcmd_transitions {
        let _ = writeln!(
            out,
            "        case '{}:{}'",
            escape_fish_sq(path),
            escape_fish_sq(tok)
        );
        let _ = writeln!(out, "            echo '{}'", escape_fish_sq(next));
    }
    bash_push(&mut out, "    end");
    bash_push(&mut out, "end");
    bash_push(&mut out, "");

    bash_push(&mut out, "function __hegn_cmd_path");
    bash_push(&mut out, "    set -l tokens (commandline -opc)");
    bash_push(&mut out, "    set -e tokens[1]");
    bash_push(&mut out, "    set -l path ''");
    bash_push(&mut out, "    set -l skip_next 0");
    bash_push(&mut out, "    for tok in $tokens");
    bash_push(&mut out, "        if test $skip_next -eq 1");
    bash_push(&mut out, "            set skip_next 0");
    bash_push(&mut out, "            continue");
    bash_push(&mut out, "        end");
    bash_push(&mut out, "        switch $tok");
    bash_push(&mut out, "            case '--*=*'");
    bash_push(&mut out, "                continue");
    bash_push(&mut out, "            case '-*'");
    bash_push(
        &mut out,
        "                if __hegn_takes_value \"$path\" \"$tok\"",
    );
    bash_push(&mut out, "                    set skip_next 1");
    bash_push(&mut out, "                end");
    bash_push(&mut out, "                continue");
    bash_push(&mut out, "        end");
    bash_push(
        &mut out,
        "        set -l next (__hegn_resolve_subcmd \"$path\" \"$tok\")",
    );
    bash_push(&mut out, "        if test -n \"$next\"");
    bash_push(&mut out, "            set path \"$next\"");
    bash_push(&mut out, "        end");
    bash_push(&mut out, "    end");
    bash_push(&mut out, "    echo $path");
    bash_push(&mut out, "end");
    bash_push(&mut out, "");

    // Positional index for commands with more than one positional argument
    // (for example `vm primary <VM> <PROJECT>`), so Fish does not offer the
    // wrong dynamic value set at each position.
    bash_push(&mut out, "function __hegn_pos_index");
    bash_push(&mut out, "    set -l tokens (commandline -opc)");
    bash_push(&mut out, "    set -e tokens[1]");
    bash_push(&mut out, "    set -l path ''");
    bash_push(&mut out, "    set -l skip_next 0");
    bash_push(&mut out, "    set -l count 0");
    bash_push(&mut out, "    for tok in $tokens");
    bash_push(&mut out, "        if test $skip_next -eq 1");
    bash_push(&mut out, "            set skip_next 0");
    bash_push(&mut out, "            continue");
    bash_push(&mut out, "        end");
    bash_push(&mut out, "        switch $tok");
    bash_push(&mut out, "            case '--*=*'");
    bash_push(&mut out, "                continue");
    bash_push(&mut out, "            case '-*'");
    bash_push(
        &mut out,
        "                if __hegn_takes_value \"$path\" \"$tok\"",
    );
    bash_push(&mut out, "                    set skip_next 1");
    bash_push(&mut out, "                end");
    bash_push(&mut out, "                continue");
    bash_push(&mut out, "        end");
    bash_push(
        &mut out,
        "        set -l next (__hegn_resolve_subcmd \"$path\" \"$tok\")",
    );
    bash_push(&mut out, "        if test -n \"$next\"");
    bash_push(&mut out, "            set path \"$next\"");
    bash_push(&mut out, "        else");
    bash_push(&mut out, "            set count (math $count + 1)");
    bash_push(&mut out, "        end");
    bash_push(&mut out, "    end");
    bash_push(&mut out, "    echo $count");
    bash_push(&mut out, "end");
    bash_push(&mut out, "");

    bash_push(&mut out, "function __hegn_cmd_is");
    bash_push(&mut out, "    set -l cur (__hegn_cmd_path)");
    bash_push(&mut out, "    test \"$cur\" = \"$argv[1]\"");
    bash_push(&mut out, "end");
    bash_push(&mut out, "");

    // Common flags are valid on every command; emit them exactly once instead
    // of repeating them for every subcommand path.
    bash_push(&mut out, "complete -c hegn -s h -l help -d 'Print help'");
    bash_push(
        &mut out,
        "complete -c hegn -l json -d 'Emit machine-readable JSON where supported'",
    );
    bash_push(
        &mut out,
        "complete -c hegn -l config -d 'Path to config.toml (defaults to ~/.config/hegn/config.toml)' -r -F",
    );
    bash_push(&mut out, "");

    for rule in state.rules {
        bash_push(&mut out, &rule);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::args::Cli;
    use std::fs;

    fn built_cli() -> Command {
        let mut cmd = Cli::command();
        prepare_command(&mut cmd);
        cmd.build();
        cmd
    }

    #[test]
    fn generated_completions_include_commands_values_and_dynamic_hooks() {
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

            for dynamic in [
                "projects",
                "vms",
                "snapshots",
                "harnesses",
                "profiles",
                "selectors",
            ] {
                let found = match shell {
                    CompletionShell::Bash => script.contains(&format!("dynamic=\"{dynamic}\"")),
                    CompletionShell::Zsh => script.contains(&format!("_hegn_complete_{dynamic}")),
                    CompletionShell::Fish => script.contains(&format!("__complete {dynamic}")),
                };
                assert!(found, "{shell:?} script is missing the {dynamic} completer");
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

            for hidden in [
                "explicit-endpoints",
                "sandbox",
                "__hegn__help",
                "_hegn__help",
            ] {
                assert!(
                    !script.contains(hidden),
                    "{shell:?} script must not expose hidden '{hidden}'"
                );
            }
        }
    }

    #[test]
    fn global_flags_are_emitted_once_in_fish() {
        let fish = generate(CompletionShell::Fish);
        assert_eq!(fish.matches("-l config").count(), 1, "{fish}");
        assert_eq!(fish.matches("-l json").count(), 1, "{fish}");
        assert_eq!(fish.matches("-l help").count(), 1, "{fish}");
        assert!(!fish.contains("__hegn_cmd_is 'help'"), "{fish}");
    }

    #[test]
    fn aliases_stay_resolvable_but_are_not_suggested() {
        let cmd = built_cli();
        let vm = cmd.find_subcommand("vm").expect("vm subcommand");
        let names = visible_subcommands(vm)
            .into_iter()
            .map(|sub| sub.get_name().to_string())
            .collect::<Vec<_>>();
        assert!(names.contains(&"list".to_string()));
        assert!(!names.contains(&"ls".to_string()));

        let fish = generate(CompletionShell::Fish);
        assert!(!fish.contains("-a 'ls'"), "{fish}");
        assert!(!fish.contains("-a 'log'"), "{fish}");

        let zsh = generate(CompletionShell::Zsh);
        assert!(!zsh.contains("'ls:"), "{zsh}");
    }

    #[test]
    fn install_flag_is_only_suggested_for_the_shell_subcommands() {
        let fish = generate(CompletionShell::Fish);
        for line in fish
            .lines()
            .filter(|line| line.contains("__hegn_cmd_is 'completions install'"))
        {
            assert!(!line.contains("-l install"), "{line}");
        }
        for line in fish
            .lines()
            .filter(|line| line.contains("__hegn_cmd_is 'completions status'"))
        {
            assert!(!line.contains("-l install"), "{line}");
        }
        assert!(
            fish.lines()
                .any(|line| line.contains("__hegn_cmd_is 'completions bash'")
                    && line.contains("-l install")),
            "{fish}"
        );
    }

    #[test]
    fn dynamic_kinds_match_existing_values_only() {
        let cmd = built_cli();

        let open = cmd.find_subcommand("open").expect("open");
        let project = open
            .get_arguments()
            .find(|arg| arg.get_id().as_str() == "project")
            .expect("project positional");
        assert_eq!(
            dynamic_kind(&["open".to_string()], project),
            Some(CompletionValueKind::Projects)
        );

        let attach = cmd.find_subcommand("attach").expect("attach");
        let vm = attach
            .get_arguments()
            .find(|arg| arg.get_long() == Some("vm"))
            .expect("attach --vm");
        assert_eq!(
            dynamic_kind(&["attach".to_string()], vm),
            Some(CompletionValueKind::Vms)
        );

        let launch = cmd.find_subcommand("launch").expect("launch");
        let selector = launch
            .get_arguments()
            .find(|arg| arg.get_id().as_str() == "selector")
            .expect("launch selector");
        assert_eq!(
            dynamic_kind(&["launch".to_string()], selector),
            Some(CompletionValueKind::Selectors)
        );

        let snapshot = cmd.find_subcommand("snapshot").expect("snapshot");
        let restore = snapshot.find_subcommand("restore").expect("restore");
        let name = restore
            .get_arguments()
            .find(|arg| arg.get_id().as_str() == "name")
            .expect("restore name");
        assert_eq!(
            dynamic_kind(&["snapshot".to_string(), "restore".to_string()], name),
            Some(CompletionValueKind::Snapshots)
        );

        let create = snapshot.find_subcommand("create").expect("create");
        let new_name = create
            .get_arguments()
            .find(|arg| arg.get_id().as_str() == "name")
            .expect("create name");
        assert_eq!(
            dynamic_kind(&["snapshot".to_string(), "create".to_string()], new_name),
            None
        );

        let vm_cmd = cmd.find_subcommand("vm").expect("vm");
        let vm_create = vm_cmd.find_subcommand("create").expect("vm create");
        let harness = vm_create
            .get_arguments()
            .find(|arg| arg.get_long() == Some("harness"))
            .expect("vm create --harness");
        assert_eq!(
            dynamic_kind(&["vm".to_string(), "create".to_string()], harness),
            Some(CompletionValueKind::Harnesses)
        );
        let shell = vm_create
            .get_arguments()
            .find(|arg| arg.get_long() == Some("shell"))
            .expect("vm create --shell");
        assert_eq!(
            dynamic_kind(&["vm".to_string(), "create".to_string()], shell),
            None,
            "--shell uses static ValueEnum candidates"
        );
        let profile = vm_create
            .get_arguments()
            .find(|arg| arg.get_long() == Some("profile"))
            .expect("vm create --profile");
        assert_eq!(
            dynamic_kind(&["vm".to_string(), "create".to_string()], profile),
            Some(CompletionValueKind::Profiles)
        );

        let profile_cmd = cmd.find_subcommand("profile").expect("profile");
        let show = profile_cmd.find_subcommand("show").expect("profile show");
        let profile_harness = show
            .get_arguments()
            .find(|arg| arg.get_id().as_str() == "harness")
            .expect("profile show harness");
        assert_eq!(
            dynamic_kind(
                &["profile".to_string(), "show".to_string()],
                profile_harness
            ),
            None,
            "plain Harness arguments use static agent candidates without none"
        );
        let profile_candidates: Vec<String> = arg_possible_values(profile_harness)
            .into_iter()
            .map(|(name, _)| name)
            .collect();
        assert!(
            profile_candidates.contains(&"opencode".to_string()),
            "{profile_candidates:?}"
        );
        assert!(
            !profile_candidates.contains(&"none".to_string()),
            "{profile_candidates:?}"
        );
    }

    #[test]
    fn vm_files_and_unmount_complete_vm_names() {
        let cmd = built_cli();
        let vm_cmd = cmd.find_subcommand("vm").expect("vm");
        for sub in ["files", "unmount"] {
            let sub_cmd = vm_cmd
                .find_subcommand(sub)
                .unwrap_or_else(|| panic!("vm {sub}"));
            let name = sub_cmd
                .get_arguments()
                .find(|arg| arg.get_id().as_str() == "name")
                .unwrap_or_else(|| panic!("vm {sub} name"));
            assert_eq!(
                dynamic_kind(&["vm".to_string(), sub.to_string()], name),
                Some(CompletionValueKind::Vms)
            );
        }
        for shell in CompletionShell::ALL {
            let script = generate(shell);
            for expected in ["files", "unmount"] {
                assert!(
                    script.contains(expected),
                    "{shell:?} script is missing '{expected}'"
                );
            }
        }
    }

    #[test]
    fn bash_generator_escapes_possible_values() {
        let mut cmd = Command::new("hegn");
        cmd = cmd.arg(
            Arg::new("value")
                .value_name("VALUE")
                .value_parser(["a\"b", "a$b", "a`b", "a\\b"]),
        );
        let script = generate_for_command(&mut cmd, CompletionShell::Bash);
        assert!(script.contains(r#"a\"b"#), "{script}");
        assert!(script.contains(r#"a\$b"#), "{script}");
        assert!(script.contains(r#"a\`b"#), "{script}");
        assert!(script.contains(r#"a\\b"#), "{script}");

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("weird.bash");
        fs::write(&path, &script).unwrap();
        match std::process::Command::new("bash")
            .arg("-n")
            .arg(&path)
            .status()
        {
            Ok(status) => assert!(status.success(), "escaped bash did not parse"),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => panic!("failed to run bash: {err}"),
        }
    }

    #[test]
    fn hidden_value_provider_is_not_suggested() {
        let bash = generate(CompletionShell::Bash);
        let root = bash
            .lines()
            .find(|line| line.trim_start().starts_with("\"hegn\") words="))
            .expect("root bash word list");
        assert!(!root.contains("__complete"), "{root}");

        let fish = generate(CompletionShell::Fish);
        assert!(!fish.contains("-a '__complete'"), "{fish}");

        let zsh = generate(CompletionShell::Zsh);
        assert!(!zsh.contains("'__complete:"), "{zsh}");
    }

    #[test]
    fn generated_bash_is_syntactically_valid_when_bash_is_available() {
        let script = generate(CompletionShell::Bash);
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("hegn.bash");
        fs::write(&path, script).unwrap();
        match std::process::Command::new("bash")
            .arg("-n")
            .arg(&path)
            .status()
        {
            Ok(status) => assert!(status.success(), "generated bash did not parse"),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => panic!("failed to run bash: {err}"),
        }
    }

    #[test]
    fn generated_zsh_and_fish_parse_when_the_shells_are_available() {
        let dir = tempfile::tempdir().unwrap();
        let zsh_path = dir.path().join("_hegn");
        fs::write(&zsh_path, generate(CompletionShell::Zsh)).unwrap();
        match std::process::Command::new("zsh")
            .arg("-n")
            .arg(&zsh_path)
            .status()
        {
            Ok(status) => assert!(status.success(), "generated zsh did not parse"),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => panic!("failed to run zsh: {err}"),
        }

        let fish_path = dir.path().join("hegn.fish");
        fs::write(&fish_path, generate(CompletionShell::Fish)).unwrap();
        match std::process::Command::new("fish")
            .arg("-n")
            .arg(&fish_path)
            .status()
        {
            Ok(status) => assert!(status.success(), "generated fish did not parse"),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => panic!("failed to run fish: {err}"),
        }
    }
}
