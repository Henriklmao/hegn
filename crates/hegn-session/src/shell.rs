//! Shell-neutral guest command helpers.
//!
//! hegn drives the guest through bash, zsh or fish as the login shell. These
//! helpers render the guarded `cd`, attach command and the static dotfile
//! upload wrapper so callers never have to hand-quote guest syntax.

use hegn_config::Shell;
use hegn_config::vm::SshUser;
use hegn_shared::text::{fish_quote, shell_quote};

/// A `cd` into `guest_path` that warns to stderr instead of failing the line.
///
/// A project mount can be gone while the VM keeps running, and the serial
/// console is also the recovery channel. The warning names the unavailable
/// path and the caller's command still runs from the current directory.
pub fn guarded_cd(shell: Shell, guest_path: &str) -> String {
    let warning = format!("hegn: {guest_path} is not available");
    match shell {
        Shell::Bash | Shell::Zsh => format!(
            "cd {} 2>/dev/null || {{ printf '%s\\n' {} >&2; }}",
            shell_quote(guest_path),
            shell_quote(&warning)
        ),
        Shell::Fish => format!(
            "cd {} 2>/dev/null; or printf '%s\\n' {} >&2",
            fish_quote(guest_path),
            fish_quote(&warning)
        ),
    }
}

/// Prefix a trimmed command with a guarded `cd` into `guest_path`.
pub fn cwd_command(shell: Shell, guest_path: &str, command: Option<&str>) -> String {
    let cd = guarded_cd(shell, guest_path);
    match command.map(str::trim).filter(|command| !command.is_empty()) {
        Some(command) => format!("{cd}; {command}"),
        None => cd,
    }
}

/// The remote command for an SSH session, anchored in the guest project path.
///
/// With a path and no command the remote shell is replaced by an interactive
/// login shell starting in that directory. Without a path the command is
/// passed through unchanged.
pub fn session_command(
    shell: Shell,
    guest_path: Option<&str>,
    command: Option<&str>,
) -> Option<String> {
    let command = command.map(str::trim).filter(|command| !command.is_empty());
    match (guest_path, command) {
        (Some(path), Some(command)) => Some(cwd_command(shell, path, Some(command))),
        (Some(path), None) => {
            let cd = guarded_cd(shell, path);
            Some(match shell {
                Shell::Bash | Shell::Zsh => {
                    format!("{cd}; exec \"${{SHELL:-/bin/sh}}\" -l")
                }
                Shell::Fish => format!("{cd}; exec $SHELL -l"),
            })
        }
        (None, Some(command)) => Some(command.to_string()),
        (None, None) => None,
    }
}

/// Build the remote command that writes stdin to the selected shell's rc file.
///
/// The target is the static absolute path derived from the validated guest
/// account and shell, not `$HOME`, so guest startup files cannot redirect the
/// upload. The wrapper runs under `/bin/sh` regardless of the guest login
/// shell, so the script itself contains neither single quotes nor backslashes.
pub fn dotfile_upload_command(user: SshUser, shell: Shell) -> String {
    let target = format!("{}/{}", user.home(), shell.guest_rc_path());
    dotfile_upload_command_for_target(&target)
}

/// Build the upload wrapper for an explicit absolute target path.
///
/// Production derives the target from [`SshUser::home`] and
/// [`Shell::guest_rc_path`]; the helper lets runtime tests use a tempdir target.
fn dotfile_upload_command_for_target(target: &str) -> String {
    let script = format!(
        "set -e; umask 077; t=\"{target}\"; d=$(dirname \"$t\"); mkdir -p \"$d\"; \
         p=$(mktemp \"$d/.hegn-dotfile.XXXXXX\"); \
         if chmod 600 \"$p\"; then \
         if cat > \"$p\"; then \
         if mv -fT \"$p\" \"$t\"; then :; else rm -f \"$p\"; exit 1; fi; \
         else rm -f \"$p\"; exit 1; fi; \
         else rm -f \"$p\"; exit 1; fi"
    );
    format!("/bin/sh -c '{script}'")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::process::{Command, Output, Stdio};

    #[test]
    fn guarded_cd_posix_and_fish_exact_output() {
        assert_eq!(
            guarded_cd(Shell::Bash, "/projects/demo"),
            "cd /projects/demo 2>/dev/null || { printf '%s\\n' 'hegn: /projects/demo is not available' >&2; }"
        );
        assert_eq!(
            guarded_cd(Shell::Zsh, "/projects/demo"),
            guarded_cd(Shell::Bash, "/projects/demo")
        );
        assert_eq!(
            guarded_cd(Shell::Fish, "/projects/demo"),
            "cd /projects/demo 2>/dev/null; or printf '%s\\n' 'hegn: /projects/demo is not available' >&2"
        );
    }

    #[test]
    fn cwd_command_keeps_the_command_verbatim_and_trims_blank() {
        assert_eq!(
            cwd_command(Shell::Bash, "/projects/demo", Some("opencode")),
            "cd /projects/demo 2>/dev/null || { printf '%s\\n' 'hegn: /projects/demo is not available' >&2; }; opencode"
        );
        assert_eq!(
            cwd_command(Shell::Bash, "/projects/demo", Some("  ")),
            guarded_cd(Shell::Bash, "/projects/demo")
        );
        assert_eq!(
            cwd_command(Shell::Fish, "/projects/a b", Some("printf '%s' \"x\"")),
            "cd '/projects/a b' 2>/dev/null; or printf '%s\\n' 'hegn: /projects/a b is not available' >&2; printf '%s' \"x\""
        );
    }

    #[test]
    fn session_command_mirrors_cli_shapes_per_shell() {
        assert_eq!(
            session_command(Shell::Bash, Some("/projects/a b"), Some("opencode")),
            Some(
                "cd '/projects/a b' 2>/dev/null || { printf '%s\\n' 'hegn: /projects/a b is not available' >&2; }; opencode"
                    .into()
            )
        );
        assert_eq!(
            session_command(Shell::Bash, Some("/projects/demo"), None),
            Some(
                "cd /projects/demo 2>/dev/null || { printf '%s\\n' 'hegn: /projects/demo is not available' >&2; }; exec \"${SHELL:-/bin/sh}\" -l"
                    .into()
            )
        );
        assert_eq!(
            session_command(Shell::Fish, Some("/projects/demo"), None),
            Some(
                "cd /projects/demo 2>/dev/null; or printf '%s\\n' 'hegn: /projects/demo is not available' >&2; exec $SHELL -l"
                    .into()
            )
        );
        assert_eq!(
            session_command(Shell::Fish, None, Some("opencode")),
            Some("opencode".into())
        );
        assert_eq!(session_command(Shell::Zsh, None, None), None);
    }

    #[test]
    fn hostile_guest_paths_are_quoted_without_injection() {
        let hostile = "/projects/a'b \"c\" $HOME $(id) \\ ; rm -rf /";
        for (shell, quote) in [
            (Shell::Bash, shell_quote(hostile)),
            (Shell::Fish, fish_quote(hostile)),
        ] {
            let command = guarded_cd(shell, hostile);
            assert!(command.contains(&quote), "{command}");
            let warning = format!("hegn: {hostile} is not available");
            match shell {
                Shell::Bash | Shell::Zsh => {
                    assert!(command.contains(&shell_quote(&warning)));
                }
                Shell::Fish => {
                    assert!(command.contains(&fish_quote(&warning)));
                }
            }
        }
        // The quoting is applied to the path as data; a hostile path never
        // becomes a separate shell statement before the guard's `2>/dev/null`.
        let fish = guarded_cd(Shell::Fish, "x; rm -rf /");
        assert!(fish.starts_with("cd 'x; rm -rf /' 2>/dev/null; or printf"));
        let bash = guarded_cd(Shell::Bash, "x; rm -rf /");
        assert!(bash.starts_with("cd 'x; rm -rf /' 2>/dev/null || { printf"));
    }

    #[test]
    fn upload_script_is_static_and_has_no_single_quote_or_backslash() {
        for user in SshUser::ALL {
            for shell in Shell::ALL {
                let target = format!("{}/{}", user.home(), shell.guest_rc_path());
                let command = dotfile_upload_command(user, shell);
                assert!(command.starts_with("/bin/sh -c '"), "{command}");
                assert!(command.ends_with('\''), "{command}");
                let script = &command["/bin/sh -c '".len()..command.len() - 1];
                assert!(!script.contains('\''), "{script}");
                assert!(!script.contains('\\'), "{script}");
                assert!(script.contains(&format!("t=\"{target}\"")), "{script}");
                assert!(!script.contains("$HOME"), "{script}");
                assert!(script.contains("umask 077"), "{script}");
                assert!(script.contains("mktemp"), "{script}");
                assert!(script.contains(".hegn-dotfile.XXXXXX"), "{script}");
                assert!(script.contains("chmod 600"), "{script}");
                assert!(script.contains("rm -f"), "{script}");
                assert!(script.contains("mv -fT"), "{script}");
                assert!(script.contains("mkdir -p"), "{script}");
            }
        }

        let root_bash = dotfile_upload_command(SshUser::Root, Shell::Bash);
        assert!(root_bash.contains("t=\"/root/.bashrc\""), "{root_bash}");
        let hegn_fish = dotfile_upload_command(SshUser::Hegn, Shell::Fish);
        assert!(
            hegn_fish.contains("t=\"/home/hegn/.config/fish/config.fish\""),
            "{hegn_fish}"
        );
        let ubuntu_zsh = dotfile_upload_command(SshUser::Ubuntu, Shell::Zsh);
        assert!(
            ubuntu_zsh.contains("t=\"/home/ubuntu/.zshrc\""),
            "{ubuntu_zsh}"
        );
    }

    #[test]
    fn posix_commands_parse_with_sh_n() {
        if Command::new("sh")
            .arg("-n")
            .arg("-c")
            .arg("true")
            .output()
            .is_err()
        {
            return;
        }
        for command in [
            guarded_cd(Shell::Bash, "/projects/a b"),
            cwd_command(Shell::Bash, "/projects/a b", Some("opencode")),
            session_command(Shell::Bash, Some("/projects/demo"), None).unwrap(),
            dotfile_upload_command(SshUser::Root, Shell::Bash),
        ] {
            let output = Command::new("sh")
                .arg("-n")
                .arg("-c")
                .arg(&command)
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "sh -n rejected {command}: {}",
                String::from_utf8_lossy(&output.stderr)
            );
        }
    }

    #[test]
    fn fish_commands_parse_with_fish_n_when_available() {
        if Command::new("fish").arg("--version").output().is_err() {
            return;
        }
        for command in [
            guarded_cd(Shell::Fish, "/projects/a b"),
            guarded_cd(Shell::Fish, "/projects/a'b $HOME"),
            cwd_command(Shell::Fish, "/projects/a b", Some("opencode")),
            session_command(Shell::Fish, Some("/projects/demo"), None).unwrap(),
            session_command(Shell::Fish, Some("/projects/a b"), Some("opencode")).unwrap(),
            dotfile_upload_command(SshUser::Root, Shell::Bash),
            dotfile_upload_command(SshUser::Hegn, Shell::Fish),
        ] {
            let output = Command::new("fish")
                .arg("-n")
                .arg("-c")
                .arg(&command)
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "fish -n rejected {command}: {}",
                String::from_utf8_lossy(&output.stderr)
            );
        }
    }

    #[test]
    fn guarded_cd_runs_and_warns_in_sh_and_fish() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("gone");
        let missing = missing.display().to_string();
        let expected = format!("hegn: {missing} is not available");

        if Command::new("sh")
            .arg("-n")
            .arg("-c")
            .arg("true")
            .output()
            .is_ok()
        {
            let command = cwd_command(Shell::Bash, &missing, Some("pwd -P"));
            let output = Command::new("sh")
                .arg("-c")
                .arg(&command)
                .current_dir(dir.path())
                .output()
                .unwrap();
            assert!(output.status.success(), "{command}");
            assert_eq!(String::from_utf8_lossy(&output.stderr).trim_end(), expected);
            assert_eq!(
                String::from_utf8_lossy(&output.stdout).trim_end(),
                dir.path().canonicalize().unwrap().display().to_string()
            );
        }

        if Command::new("fish").arg("--version").output().is_ok() {
            let command = cwd_command(Shell::Fish, &missing, Some("pwd -P"));
            let output = Command::new("fish")
                .arg("--no-config")
                .arg("-c")
                .arg(&command)
                .current_dir(dir.path())
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{command}: {}",
                String::from_utf8_lossy(&output.stderr)
            );
            assert_eq!(String::from_utf8_lossy(&output.stderr).trim_end(), expected);
            assert_eq!(
                String::from_utf8_lossy(&output.stdout).trim_end(),
                dir.path().canonicalize().unwrap().display().to_string()
            );
        }
    }

    fn dotfile_upload_available() -> bool {
        Command::new("sh")
            .arg("-c")
            .arg("command -v mktemp >/dev/null 2>&1")
            .status()
            .is_ok_and(|status| status.success())
    }

    fn run_dotfile_upload(home: &std::path::Path, shell: Shell, contents: &[u8]) -> Output {
        let target = home.join(shell.guest_rc_path());
        let command = dotfile_upload_command_for_target(target.to_str().unwrap());
        let script = &command["/bin/sh -c '".len()..command.len() - 1];
        let mut child = Command::new("sh")
            .arg("-c")
            .arg(script)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child.stdin.take().unwrap().write_all(contents).unwrap();
        child.wait_with_output().unwrap()
    }

    fn dotfile_leftovers(dir: &std::path::Path) -> Vec<String> {
        let mut leftovers: Vec<String> = std::fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|name| name.starts_with(".hegn-dotfile."))
            .collect();
        leftovers.sort();
        leftovers
    }

    #[test]
    fn dotfile_upload_writes_target_privately_without_leftovers() {
        use std::os::unix::fs::PermissionsExt;

        if !dotfile_upload_available() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        std::fs::create_dir_all(&home).unwrap();
        let contents = b"export HEGN_TEST=1\n";

        let output = run_dotfile_upload(&home, Shell::Bash, contents);
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let target = home.join(".bashrc");
        assert_eq!(std::fs::read(&target).unwrap(), contents);
        let mode = std::fs::metadata(&target).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        assert!(dotfile_leftovers(&home).is_empty());

        let fish_output = run_dotfile_upload(&home, Shell::Fish, contents);
        assert!(
            fish_output.status.success(),
            "{}",
            String::from_utf8_lossy(&fish_output.stderr)
        );
        let fish_target = home.join(".config/fish/config.fish");
        assert_eq!(std::fs::read(&fish_target).unwrap(), contents);
        assert!(dotfile_leftovers(fish_target.parent().unwrap()).is_empty());
    }

    #[test]
    fn dotfile_upload_replaces_symlink_without_following_it() {
        use std::os::unix::fs::{PermissionsExt, symlink};

        if !dotfile_upload_available() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        std::fs::create_dir_all(&home).unwrap();
        let victim = dir.path().join("victim");
        std::fs::write(&victim, b"original").unwrap();
        std::fs::set_permissions(&victim, std::fs::Permissions::from_mode(0o644)).unwrap();
        symlink(&victim, home.join(".bashrc")).unwrap();

        let output = run_dotfile_upload(&home, Shell::Bash, b"replaced\n");
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let target = home.join(".bashrc");
        assert!(
            !std::fs::symlink_metadata(&target)
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert_eq!(std::fs::read(&target).unwrap(), b"replaced\n");
        let mode = std::fs::metadata(&target).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        assert_eq!(std::fs::read(&victim).unwrap(), b"original");
        let victim_mode = std::fs::metadata(&victim).unwrap().permissions().mode() & 0o777;
        assert_eq!(victim_mode, 0o644);
        assert!(dotfile_leftovers(&home).is_empty());
    }

    #[test]
    fn dotfile_upload_refuses_a_directory_target_and_replaces_a_directory_symlink() {
        use std::os::unix::fs::symlink;

        if !dotfile_upload_available() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();

        // A real directory target must fail instead of moving the temp file
        // into it and pretending the rc file was installed.
        let home = dir.path().join("home-dir");
        std::fs::create_dir_all(home.join(".bashrc")).unwrap();
        let output = run_dotfile_upload(&home, Shell::Bash, b"fresh\n");
        assert!(
            !output.status.success(),
            "a directory target must be refused: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(home.join(".bashrc").is_dir());
        assert!(dotfile_leftovers(&home).is_empty());

        // A symlink to a directory is replaced itself; the directory it points
        // at stays untouched and receives no temp file.
        let home = dir.path().join("home-link");
        std::fs::create_dir_all(&home).unwrap();
        let pointed = dir.path().join("pointed-dir");
        std::fs::create_dir_all(&pointed).unwrap();
        symlink(&pointed, home.join(".bashrc")).unwrap();
        let output = run_dotfile_upload(&home, Shell::Bash, b"fresh\n");
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let target = home.join(".bashrc");
        assert!(
            !std::fs::symlink_metadata(&target)
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert_eq!(std::fs::read(&target).unwrap(), b"fresh\n");
        assert!(pointed.is_dir());
        assert!(std::fs::read_dir(&pointed).unwrap().next().is_none());
        assert!(dotfile_leftovers(&home).is_empty());
    }

    #[test]
    fn dotfile_upload_ignores_preplanted_predictable_temp_names() {
        use std::os::unix::fs::symlink;

        if !dotfile_upload_available() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        std::fs::create_dir_all(&home).unwrap();
        let victim = dir.path().join("victim");
        std::fs::write(&victim, b"original").unwrap();
        std::fs::write(home.join(".hegn-dotfile.1234"), b"stale").unwrap();
        symlink(&victim, home.join(".hegn-dotfile.9999")).unwrap();

        let output = run_dotfile_upload(&home, Shell::Bash, b"fresh\n");
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let target = home.join(".bashrc");
        assert_eq!(std::fs::read(&target).unwrap(), b"fresh\n");
        assert!(
            !std::fs::symlink_metadata(&target)
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert_eq!(std::fs::read(&victim).unwrap(), b"original");
        assert_eq!(
            dotfile_leftovers(&home),
            vec![".hegn-dotfile.1234", ".hegn-dotfile.9999"]
        );
    }
}
