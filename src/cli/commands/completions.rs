//! `hegn completions`: generate or install shell completions for bash, zsh,
//! and fish.

use std::io::Write;

use anyhow::Result;

use crate::cli::args::{CompletionCommands, CompletionShell};
use crate::cli::completions::{
    InstallReport, ShellStatus, detect_shell, existing_install, generate, install, status_all,
    user_install_path,
};
use crate::cli::output::should_prompt;

use super::vm::confirm;

pub(crate) fn completions_command(
    install_flag: bool,
    command: Option<CompletionCommands>,
    json: bool,
) -> Result<i32> {
    match command {
        Some(CompletionCommands::Bash { install }) => {
            emit_or_install(CompletionShell::Bash, install_flag || install, json)
        }
        Some(CompletionCommands::Zsh { install }) => {
            emit_or_install(CompletionShell::Zsh, install_flag || install, json)
        }
        Some(CompletionCommands::Fish { install }) => {
            emit_or_install(CompletionShell::Fish, install_flag || install, json)
        }
        Some(CompletionCommands::Install { shell }) => {
            let shell = resolve_target_shell(shell)?;
            run_install(shell, json)
        }
        Some(CompletionCommands::Status) => {
            print_status(json)?;
            Ok(0)
        }
        None if install_flag => {
            let shell = resolve_target_shell(None)?;
            run_install(shell, json)
        }
        None => bare_completions(json),
    }
}

/// Write to stdout without panicking when the reader closes the pipe (for
/// example `hegn completions ... | head` or a shell cancelling Tab completion).
fn write_stdout(text: &str) -> Result<()> {
    let mut stdout = std::io::stdout().lock();
    match stdout.write_all(text.as_bytes()) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == std::io::ErrorKind::BrokenPipe => Ok(()),
        Err(err) => Err(err.into()),
    }
}

fn print_line(text: &str) -> Result<()> {
    write_stdout(&format!("{text}\n"))
}

fn emit_or_install(shell: CompletionShell, install_flag: bool, json: bool) -> Result<i32> {
    if install_flag {
        return run_install(shell, json);
    }
    if json {
        print_line(&serde_json::to_string_pretty(&serde_json::json!({
            "shell": shell.as_str(),
            "script": generate(shell),
        }))?)?;
    } else {
        write_stdout(&generate(shell))?;
    }
    Ok(0)
}

fn resolve_target_shell(explicit: Option<CompletionShell>) -> Result<CompletionShell> {
    if let Some(shell) = explicit {
        return Ok(shell);
    }
    detect_shell().ok_or_else(|| {
        let raw = std::env::var("SHELL").unwrap_or_default();
        if raw.trim().is_empty() {
            anyhow::anyhow!(
                "could not detect your shell ($SHELL is unset); pass bash, zsh, or fish explicitly"
            )
        } else {
            anyhow::anyhow!("unsupported $SHELL '{raw}'; supported shells are bash, zsh, and fish")
        }
    })
}

fn run_install(shell: CompletionShell, json: bool) -> Result<i32> {
    let report = install(shell)?;
    print_install_report(&report, json)?;
    Ok(0)
}

fn print_install_report(report: &InstallReport, json: bool) -> Result<()> {
    if json {
        print_line(&serde_json::to_string_pretty(report)?)?;
    } else {
        print_line(&format!(
            "Installed {} completions to {}",
            report.shell,
            report.path.display()
        ))?;
        if let Some(note) = &report.note {
            print_line(note)?;
        }
    }
    Ok(())
}

fn bare_completions(json: bool) -> Result<i32> {
    if json {
        print_status(true)?;
        return Ok(0);
    }
    if should_prompt(json)
        && let Some(shell) = detect_shell()
    {
        let target = user_install_path(shell)?;
        match existing_install(shell) {
            Some((existing, true)) => {
                print_line(&format!(
                    "Shell completions for {} are managed by a symlink at {}; replace the link manually to reinstall.",
                    shell.as_str(),
                    existing.display()
                ))?;
            }
            Some((existing, false)) => {
                let question = format!(
                    "Shell completions for {} are already installed at {}.\nReinstall at {}?",
                    shell.as_str(),
                    existing.display(),
                    target.display()
                );
                if confirm(json, &question, "--install")? {
                    return run_install(shell, false);
                }
            }
            None => {
                let question = format!(
                    "Install hegn completions for {} to {}?",
                    shell.as_str(),
                    target.display()
                );
                if confirm(json, &question, "--install")? {
                    return run_install(shell, false);
                }
            }
        }
    }
    print_status(false)?;
    print_line("")?;
    print_line("Print a completion script:")?;
    print_line("  hegn completions bash|zsh|fish")?;
    print_line("Install to your user directory:")?;
    print_line("  hegn completions install [bash|zsh|fish]")?;
    Ok(0)
}

fn print_status(json: bool) -> Result<()> {
    let statuses = status_all();
    if json {
        #[derive(serde::Serialize)]
        struct Out {
            detected_shell: Option<&'static str>,
            shells: Vec<ShellStatus>,
        }
        print_line(&serde_json::to_string_pretty(&Out {
            detected_shell: detect_shell().map(CompletionShell::as_str),
            shells: statuses,
        })?)?;
        return Ok(());
    }
    match detect_shell() {
        Some(shell) => print_line(&format!("Detected shell: {}", shell.as_str()))?,
        None => {
            let raw = std::env::var("SHELL").unwrap_or_default();
            if raw.trim().is_empty() {
                print_line("Detected shell: none ($SHELL is unset)")?;
            } else {
                print_line(&format!(
                    "Detected shell: {raw} (unsupported; use bash, zsh, or fish)"
                ))?;
            }
        }
    }
    print_line(&format!("{:<8} {:<11} PATH", "SHELL", "STATUS"))?;
    let mut symlinked = false;
    for status in statuses {
        let state = if status.installed {
            if status.existing_symlink {
                symlinked = true;
                "symlink"
            } else {
                "installed"
            }
        } else {
            "missing"
        };
        let path = status
            .existing_path
            .or(status.install_path)
            .map(|p| p.display().to_string())
            .unwrap_or_else(|| "-".to_string());
        print_line(&format!("{:<8} {:<11} {}", status.shell, state, path))?;
    }
    if symlinked {
        print_line("")?;
        print_line(
            "Symlinked completion targets are left untouched; replace the link manually to reinstall.",
        )?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generated_scripts_are_not_empty() {
        for shell in CompletionShell::ALL {
            assert!(generate(shell).len() > 100, "{shell:?} script is empty");
        }
    }

    #[test]
    fn resolve_target_shell_uses_explicit_value_first() {
        assert_eq!(
            resolve_target_shell(Some(CompletionShell::Fish)).unwrap(),
            CompletionShell::Fish
        );
    }
}
