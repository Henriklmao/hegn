//! `hegn shell` handlers and the shared shell-dotfile attach prompt.
//!
//! Before every interactive attach (`open`, `attach`, `launch`, `vm shell`) the
//! CLI checks whether the host dotfile for the VM's selected shell is pending
//! and offers to upload it over SSH. Non-interactive invocations never block:
//! they print one hint line on stderr and leave the state untouched. The prompt
//! is best-effort: a dotfile error or a failed upload warns and the attach
//! continues without recording `applied`.

use std::io::{BufRead, IsTerminal, Write};

use anyhow::{Context, Result};
use serde_json::json;

use hegn_agent::shell_dotfiles::{
    PendingShellDotfile, mark_skipped, pending_change, upload_and_mark, upload_approved_and_mark,
};
use hegn_config::Config;
use hegn_config::vm::VmConfig;
use hegn_session::ssh::SshTarget;
use hegn_vm::manager::VmManager;
use hegn_vm::registry::VmRegistry;

use super::vm::{SSH_READY_TIMEOUT, running_session, ssh_ready_context, ssh_target};
use crate::args::ShellCommands;

/// Dispatch `hegn shell` subcommands.
pub(crate) fn shell_command(command: ShellCommands, config: Config, json: bool) -> Result<i32> {
    match command {
        ShellCommands::Sync { name } => shell_sync(&name, &config, json),
    }
}

/// `hegn shell sync <vm>`: upload the current shell dotfile over SSH now.
fn shell_sync(selector: &str, config: &Config, json: bool) -> Result<i32> {
    let registry = VmRegistry::new(config.clone());
    let vm = registry.resolve(selector)?;
    let manager = registry.manager(vm.clone())?;
    let session = running_session(&manager, &vm)?;
    let target = ssh_target(config, &vm, &session)?;
    ssh_ready_context(&vm.name, target.wait_ready(SSH_READY_TIMEOUT))?;
    let change = upload_and_mark(config, &vm, &target)
        .with_context(|| format!("failed to sync shell dotfile to VM '{}'", vm.name))?;
    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "vm": vm.name,
                "shell": change.shell.slug(),
                "source": change.source,
                "target": change.target,
                "user": change.user.as_str(),
                "hash": change.hash,
            }))?
        );
    } else {
        println!("Synced shell dotfile to VM '{}'", vm.name);
        println!("  source   {}", change.source.display());
        println!("  shell    {}", change.shell.label());
        println!("  target   {}@{}", change.user.as_str(), change.target);
        println!("  hash     {}", change.hash);
    }
    Ok(0)
}

/// Result of checking and handling one pending shell dotfile.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DotfileOutcome {
    /// No source file or no change since the last decision.
    NoPending,
    /// Non-interactive invocation: one hint was printed, state is untouched.
    Hinted,
    /// The user declined (or the prompt defaulted to No); `skipped` persisted.
    Skipped,
    /// Upload succeeded and `applied` was recorded by the upload closure.
    Applied,
    /// Checking, reading or uploading failed; a warning was printed and the
    /// attach continues.
    Failed,
}

/// Whether an attach may prompt interactively.
///
/// `--json` promises machine-readable stdout and a prompt would corrupt the
/// terminal, so it is always non-interactive. Both stdin (the answer) and
/// stderr (the prompt) must be terminals.
pub(crate) fn attach_prompt_allowed(json: bool, stdin_tty: bool, stderr_tty: bool) -> bool {
    !json && stdin_tty && stderr_tty
}

fn should_prompt_attach(json: bool) -> bool {
    attach_prompt_allowed(
        json,
        std::io::stdin().is_terminal(),
        std::io::stderr().is_terminal(),
    )
}

/// Parse a `y/N` answer. Only `y` and `yes` (case-insensitive) mean Yes; an
/// empty line, EOF and anything else default to No.
fn parse_yes_no(line: &str) -> bool {
    matches!(line.trim().to_ascii_lowercase().as_str(), "y" | "yes")
}

/// One stderr hint line naming source, shell, target and the manual sync command.
pub(crate) fn pending_dotfile_hint(vm: &VmConfig, change: &PendingShellDotfile) -> String {
    format!(
        "hegn: shell dotfile {} for {} is pending for VM '{}' (target: {}@{}); \
         run `hegn shell sync {}` to apply it",
        change.source.display(),
        change.shell.label(),
        vm.name,
        change.user.as_str(),
        change.target,
        vm.name
    )
}

/// Check for a pending shell dotfile and prompt or hint.
///
/// This is the testable core: the prompt reads from `input`, all messages go
/// to `stderr`, and `upload` is invoked only after an explicit Yes with the
/// [`PendingShellDotfile`] that was shown to the user. `upload` is responsible
/// for verifying that approved change, uploading it and recording `applied`
/// (production passes [`upload_approved_and_mark`] behind a target). Every
/// failure becomes a warning and the returned outcome; this function never
/// aborts an attach.
pub(crate) fn prompt_shell_dotfile(
    config: &Config,
    vm: &VmConfig,
    interactive: bool,
    input: &mut dyn BufRead,
    stderr: &mut dyn Write,
    upload: impl FnOnce(&PendingShellDotfile) -> Result<PendingShellDotfile>,
) -> DotfileOutcome {
    let change = match pending_change(config, vm) {
        Ok(Some(change)) => change,
        Ok(None) => return DotfileOutcome::NoPending,
        Err(error) => {
            let _ = writeln!(
                stderr,
                "warning: failed to check shell dotfile for VM '{}': {error:#}",
                vm.name
            );
            return DotfileOutcome::Failed;
        }
    };

    if !interactive {
        let _ = writeln!(stderr, "{}", pending_dotfile_hint(vm, &change));
        return DotfileOutcome::Hinted;
    }

    let _ = writeln!(
        stderr,
        "hegn: shell dotfile {} for {} is pending for VM '{}' (target: {}@{})",
        change.source.display(),
        change.shell.label(),
        vm.name,
        change.user.as_str(),
        change.target
    );
    let _ = write!(stderr, "Apply shell dotfile? [y/N] ");
    let _ = stderr.flush();

    let mut line = String::new();
    let apply = match input.read_line(&mut line) {
        Ok(_) => parse_yes_no(&line),
        Err(error) => {
            let _ = writeln!(
                stderr,
                "warning: failed to read shell dotfile answer: {error}"
            );
            false
        }
    };

    if !apply {
        if let Err(error) = mark_skipped(config, vm, &change) {
            let _ = writeln!(
                stderr,
                "warning: failed to record skipped shell dotfile for VM '{}': {error:#}",
                vm.name
            );
        }
        return DotfileOutcome::Skipped;
    }

    match upload(&change) {
        Ok(change) => {
            let _ = writeln!(
                stderr,
                "hegn: applied shell dotfile {} to {}@{}",
                change.source.display(),
                change.user.as_str(),
                change.target
            );
            DotfileOutcome::Applied
        }
        Err(error) => {
            let _ = writeln!(
                stderr,
                "warning: failed to apply shell dotfile for VM '{}': {error:#}; \
                 continuing without it",
                vm.name
            );
            DotfileOutcome::Failed
        }
    }
}

/// Run [`prompt_shell_dotfile`] against the process terminals.
pub(crate) fn handle_pending_dotfile(
    config: &Config,
    vm: &VmConfig,
    json: bool,
    upload: impl FnOnce(&PendingShellDotfile) -> Result<PendingShellDotfile>,
) -> DotfileOutcome {
    let interactive = should_prompt_attach(json);
    let stdin = std::io::stdin();
    let mut input = stdin.lock();
    let stderr = std::io::stderr();
    let mut err = stderr.lock();
    prompt_shell_dotfile(config, vm, interactive, &mut input, &mut err, upload)
}

/// Handle a pending dotfile when the SSH target is already known and ready.
pub(crate) fn handle_pending_dotfile_with_target(
    config: &Config,
    vm: &VmConfig,
    target: &SshTarget,
    json: bool,
) -> DotfileOutcome {
    handle_pending_dotfile(config, vm, json, |approved| {
        upload_approved_and_mark(config, vm, target, approved)
    })
}

/// Handle a pending dotfile for a best-effort upload (serial attach).
///
/// The SSH session and target are resolved only after the user chooses Yes, so
/// declining never depends on SSH. No readiness wait is performed: a direct
/// upload attempt fails fast (the SSH client has its own connect timeout) and
/// the caller continues with the serial console.
pub(crate) fn handle_pending_dotfile_best_effort(
    config: &Config,
    vm: &VmConfig,
    manager: &VmManager,
    json: bool,
) -> DotfileOutcome {
    handle_pending_dotfile(config, vm, json, |approved| {
        let session = running_session(manager, vm)?;
        let target = ssh_target(config, vm, &session)?;
        upload_approved_and_mark(config, vm, &target, approved)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::config;
    use hegn_agent::shell_dotfiles::{
        DotfileDecision, ShellDotfilesState, mark_applied, state_path,
    };
    use hegn_config::Shell;
    use std::io::Cursor;

    fn test_config() -> (tempfile::TempDir, Config) {
        let (dir, mut config) = config();
        config.shell_dir = dir.path().join("shell");
        (dir, config)
    }

    fn test_vm() -> VmConfig {
        VmConfig::from_config(&Config::default(), "demo", None)
    }

    fn write_source(config: &Config, shell: Shell, contents: &[u8]) -> std::path::PathBuf {
        std::fs::create_dir_all(&config.shell_dir).unwrap();
        let path = config.shell_dir.join(shell.dotfile());
        std::fs::write(&path, contents).unwrap();
        path
    }

    fn state(config: &Config, vm: &VmConfig) -> ShellDotfilesState {
        let path = state_path(config, vm);
        let raw = std::fs::read_to_string(path).unwrap();
        serde_json::from_str(&raw).unwrap()
    }

    #[test]
    fn prompt_allowed_requires_text_output_and_both_terminals() {
        assert!(attach_prompt_allowed(false, true, true));
        assert!(!attach_prompt_allowed(false, false, true));
        assert!(!attach_prompt_allowed(false, true, false));
        assert!(!attach_prompt_allowed(true, true, true));
        assert!(!attach_prompt_allowed(true, false, false));
    }

    #[test]
    fn yes_no_parsing_defaults_to_no() {
        for yes in ["y", "Y", "yes", "YES", " Yes \n"] {
            assert!(parse_yes_no(yes), "{yes:?} must mean yes");
        }
        for no in ["", "\n", "n", "no", "N", "maybe", "yeah", "1"] {
            assert!(!parse_yes_no(no), "{no:?} must default to no");
        }
    }

    #[test]
    fn no_pending_change_is_a_silent_noop() {
        let (_dir, config) = test_config();
        let vm = test_vm();
        let mut stderr = Vec::new();
        let mut input = Cursor::new(Vec::<u8>::new());
        let mut called = false;

        let outcome = prompt_shell_dotfile(&config, &vm, true, &mut input, &mut stderr, |_| {
            called = true;
            anyhow::bail!("must not upload")
        });

        assert_eq!(outcome, DotfileOutcome::NoPending);
        assert!(stderr.is_empty(), "{}", String::from_utf8_lossy(&stderr));
        assert!(!called);
        assert!(!state_path(&config, &vm).exists());
    }

    #[test]
    fn non_interactive_prints_one_hint_and_leaves_state_pending() {
        let (_dir, config) = test_config();
        let vm = test_vm();
        let source = write_source(&config, Shell::Bash, b"export A=1\n");
        let mut stderr = Vec::new();
        let mut input = Cursor::new(b"y\n".as_slice());
        let mut called = false;

        let outcome = prompt_shell_dotfile(&config, &vm, false, &mut input, &mut stderr, |_| {
            called = true;
            anyhow::bail!("must not upload")
        });

        assert_eq!(outcome, DotfileOutcome::Hinted);
        assert!(!called);
        let text = String::from_utf8(stderr).unwrap();
        assert_eq!(text.lines().count(), 1, "{text}");
        assert!(text.contains(&source.display().to_string()), "{text}");
        assert!(text.contains("Bash"), "{text}");
        assert!(text.contains("root@/root/.bashrc"), "{text}");
        assert!(text.contains("hegn shell sync demo"), "{text}");
        assert!(!state_path(&config, &vm).exists());
        assert!(pending_change(&config, &vm).unwrap().is_some());
    }

    #[test]
    fn empty_answer_or_eof_skips_and_persists_skipped_state() {
        for answer in [&b"\n"[..], &b""[..]] {
            let (_dir, config) = test_config();
            let vm = test_vm();
            write_source(&config, Shell::Bash, b"export A=1\n");
            let mut stderr = Vec::new();
            let mut input = Cursor::new(answer);
            let mut called = false;

            let outcome = prompt_shell_dotfile(&config, &vm, true, &mut input, &mut stderr, |_| {
                called = true;
                anyhow::bail!("must not upload")
            });

            assert_eq!(outcome, DotfileOutcome::Skipped);
            assert!(!called);
            let persisted = state(&config, &vm);
            assert_eq!(persisted.entries["bash"].decision, DotfileDecision::Skipped);
            assert_eq!(persisted.entries["bash"].path, "/root/.bashrc");
            assert!(pending_change(&config, &vm).unwrap().is_none());

            let text = String::from_utf8(stderr).unwrap();
            assert!(text.contains("Apply shell dotfile? [y/N]"), "{text}");
            assert!(text.contains("shell dotfile"), "{text}");
        }
    }

    #[test]
    fn explicit_yes_with_successful_upload_persists_applied_state() {
        let (_dir, config) = test_config();
        let vm = test_vm();
        write_source(&config, Shell::Bash, b"export A=1\n");
        let mut stderr = Vec::new();
        let mut input = Cursor::new(b"YeS\n".as_slice());
        let mut called = false;

        let outcome =
            prompt_shell_dotfile(&config, &vm, true, &mut input, &mut stderr, |approved| {
                called = true;
                mark_applied(&config, &vm, approved)?;
                Ok(approved.clone())
            });

        assert_eq!(outcome, DotfileOutcome::Applied);
        assert!(called);
        let persisted = state(&config, &vm);
        assert_eq!(persisted.entries["bash"].decision, DotfileDecision::Applied);
        assert!(pending_change(&config, &vm).unwrap().is_none());
        let text = String::from_utf8(stderr).unwrap();
        assert!(text.contains("applied shell dotfile"), "{text}");
        assert!(text.contains("root@/root/.bashrc"), "{text}");
    }

    #[test]
    fn callback_receives_the_approved_pending_change_and_hash() {
        let (_dir, config) = test_config();
        let vm = test_vm();
        let source = write_source(&config, Shell::Bash, b"export A=1\n");
        let expected = pending_change(&config, &vm).unwrap().unwrap();
        let mut stderr = Vec::new();
        let mut input = Cursor::new(b"y\n".as_slice());
        let mut received = None;

        let outcome =
            prompt_shell_dotfile(&config, &vm, true, &mut input, &mut stderr, |approved| {
                received = Some(approved.clone());
                mark_applied(&config, &vm, approved)?;
                Ok(approved.clone())
            });

        assert_eq!(outcome, DotfileOutcome::Applied);
        let received = received.expect("callback must receive the approved change");
        assert_eq!(received, expected);
        assert_eq!(received.shell, Shell::Bash);
        assert_eq!(received.source, source);
        assert_eq!(received.user.as_str(), "root");
        assert_eq!(received.target, "/root/.bashrc");
        assert_eq!(received.hash, expected.hash);
        assert_eq!(received.hash.len(), 64);
    }

    #[test]
    fn explicit_yes_with_failed_upload_warns_and_writes_no_state() {
        let (_dir, config) = test_config();
        let vm = test_vm();
        write_source(&config, Shell::Bash, b"export A=1\n");
        let mut stderr = Vec::new();
        let mut input = Cursor::new(b"y\n".as_slice());

        let outcome = prompt_shell_dotfile(&config, &vm, true, &mut input, &mut stderr, |_| {
            anyhow::bail!("SSH transport down")
        });

        assert_eq!(outcome, DotfileOutcome::Failed);
        assert!(!state_path(&config, &vm).exists());
        assert!(pending_change(&config, &vm).unwrap().is_some());
        let text = String::from_utf8(stderr).unwrap();
        assert!(
            text.contains("warning: failed to apply shell dotfile"),
            "{text}"
        );
        assert!(text.contains("SSH transport down"), "{text}");
        assert!(!text.contains("applied shell dotfile"), "{text}");
    }

    #[test]
    fn pending_change_errors_warn_and_continue() {
        let (_dir, config) = test_config();
        let vm = test_vm();
        // A directory at the source path makes pending_change fail.
        std::fs::create_dir_all(config.shell_dir.join(Shell::Bash.dotfile())).unwrap();
        let mut stderr = Vec::new();
        let mut input = Cursor::new(b"y\n".as_slice());
        let mut called = false;

        let outcome = prompt_shell_dotfile(&config, &vm, true, &mut input, &mut stderr, |_| {
            called = true;
            anyhow::bail!("must not upload")
        });

        assert_eq!(outcome, DotfileOutcome::Failed);
        assert!(!called);
        assert!(!state_path(&config, &vm).exists());
        let text = String::from_utf8(stderr).unwrap();
        assert!(
            text.contains("warning: failed to check shell dotfile"),
            "{text}"
        );
        assert!(text.contains("not a regular file"), "{text}");
    }

    #[test]
    fn shell_sync_requires_a_running_vm() {
        let (_dir, config) = test_config();
        hegn_config::vm::VmStore::new(&config)
            .save(&VmConfig::from_config(&config, "demo", None))
            .unwrap();

        let err = shell_command(
            ShellCommands::Sync {
                name: "demo".into(),
            },
            config,
            false,
        )
        .unwrap_err()
        .to_string();
        assert!(err.contains("is not running"), "{err}");
        assert!(err.contains("hegn vm start demo"), "{err}");
    }

    #[test]
    fn shell_sync_resolves_projects_and_rejects_unknown_selectors() {
        use chrono::Utc;
        use hegn_project::{ProjectEntry, ProjectKind, ProjectRegistry};

        let (dir, config) = test_config();
        let store = hegn_config::vm::VmStore::new(&config);
        store
            .save(&VmConfig::from_config(&config, "demo", None))
            .unwrap();
        let project = dir.path().join("projects/app");
        std::fs::create_dir_all(&project).unwrap();
        let mut registry = ProjectRegistry::load(&config.state_dir).unwrap();
        registry
            .upsert(ProjectEntry {
                name: "app".into(),
                path: project.canonicalize().unwrap(),
                vm: None,
                read_only: false,
                kind: ProjectKind::External,
                parent: None,
                managed: false,
                hidden: false,
                created_at: Utc::now(),
            })
            .unwrap();
        registry.assign("app", "demo", false).unwrap();

        let err = shell_command(
            ShellCommands::Sync { name: "app".into() },
            config.clone(),
            false,
        )
        .unwrap_err()
        .to_string();
        assert!(err.contains("VM 'demo' is not running"), "{err}");

        let err = shell_command(
            ShellCommands::Sync {
                name: "missing".into(),
            },
            config,
            false,
        )
        .unwrap_err()
        .to_string();
        assert!(err.contains("no VM named 'missing'"), "{err}");
    }
}
