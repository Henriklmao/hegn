//! `hegn completions`: generate or install shell completions for bash, zsh,
//! and fish.

use anyhow::Result;

use crate::cli::args::{CompletionCommands, CompletionShell};
use crate::cli::completions::{
    InstallReport, ShellStatus, detect_shell, existing_install_path, generate, install, status_all,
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
        Some(CompletionCommands::Bash) => {
            emit_or_install(CompletionShell::Bash, install_flag, json)
        }
        Some(CompletionCommands::Zsh) => emit_or_install(CompletionShell::Zsh, install_flag, json),
        Some(CompletionCommands::Fish) => {
            emit_or_install(CompletionShell::Fish, install_flag, json)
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

fn emit_or_install(shell: CompletionShell, install_flag: bool, json: bool) -> Result<i32> {
    if install_flag {
        return run_install(shell, json);
    }
    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "shell": shell.as_str(),
                "script": generate(shell),
            }))?
        );
    } else {
        use std::io::Write;
        if let Err(err) = std::io::stdout().write_all(generate(shell).as_bytes())
            && err.kind() != std::io::ErrorKind::BrokenPipe
        {
            return Err(err.into());
        }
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
        println!("{}", serde_json::to_string_pretty(report)?);
    } else {
        println!(
            "Installed {} completions to {}",
            report.shell,
            report.path.display()
        );
        if let Some(note) = &report.note {
            println!("{note}");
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
        let question = if let Some(existing) = existing_install_path(shell) {
            format!(
                "Shell completions for {} are already installed at {}.\nReinstall at {}?",
                shell.as_str(),
                existing.display(),
                target.display()
            )
        } else {
            format!(
                "Install hegn completions for {} to {}?",
                shell.as_str(),
                target.display()
            )
        };
        if confirm(json, &question, "--install")? {
            return run_install(shell, false);
        }
    }
    print_status(false)?;
    println!();
    println!("Print a completion script:");
    println!("  hegn completions bash|zsh|fish");
    println!("Install to your user directory:");
    println!("  hegn completions install [bash|zsh|fish]");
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
        println!(
            "{}",
            serde_json::to_string_pretty(&Out {
                detected_shell: detect_shell().map(CompletionShell::as_str),
                shells: statuses,
            })?
        );
        return Ok(());
    }
    match detect_shell() {
        Some(shell) => println!("Detected shell: {}", shell.as_str()),
        None => {
            let raw = std::env::var("SHELL").unwrap_or_default();
            if raw.trim().is_empty() {
                println!("Detected shell: none ($SHELL is unset)");
            } else {
                println!("Detected shell: {raw} (unsupported; use bash, zsh, or fish)");
            }
        }
    }
    println!("{:<8} {:<11} PATH", "SHELL", "STATUS");
    for status in statuses {
        let state = if status.installed {
            "installed"
        } else {
            "missing"
        };
        let path = status
            .existing_path
            .or(status.install_path)
            .map(|p| p.display().to_string())
            .unwrap_or_else(|| "-".to_string());
        println!("{:<8} {:<11} {}", status.shell, state, path);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn emit_or_install_prints_or_installs_cleanly() {
        assert_eq!(
            emit_or_install(CompletionShell::Bash, false, false).unwrap(),
            0
        );
        assert_eq!(
            emit_or_install(CompletionShell::Zsh, false, false).unwrap(),
            0
        );
        assert_eq!(
            emit_or_install(CompletionShell::Fish, false, false).unwrap(),
            0
        );
    }

    #[test]
    fn resolve_target_shell_uses_explicit_value_first() {
        assert_eq!(
            resolve_target_shell(Some(CompletionShell::Fish)).unwrap(),
            CompletionShell::Fish
        );
    }
}
