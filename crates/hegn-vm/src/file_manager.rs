//! Launch the configured host file manager on a mounted guest path.
//!
//! The configured command is a program plus optional arguments split on ASCII
//! whitespace, exactly like `$EDITOR` handling: nothing is passed through a
//! shell, so metacharacters in the command or target path stay inert. GUI file
//! managers are spawned detached with null stdio and reaped on a background
//! thread; terminal file managers run synchronously with inherited stdio so the
//! caller (the CLI or the TUI's suspended terminal) can hand over the tty.

use std::path::Path;
use std::process::{Command, Stdio};

use anyhow::{Context, Result, bail};

use hegn_config::Config;

/// A resolved file-manager invocation and how it should be launched.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileManager {
    pub program: String,
    pub args: Vec<String>,
    /// True when the command needs the terminal (TUI file manager).
    pub is_tui: bool,
}

impl FileManager {
    /// Resolve the invocation from the configuration.
    ///
    /// [`Config::resolve_file_manager`] resolves `"auto"` to `xdg-open` and
    /// detects known TUI file managers unless `file_manager_mode` overrides it.
    pub fn resolve(config: &Config) -> Result<Self> {
        let (command, is_tui) = config.resolve_file_manager();
        Self::from_command(&command, is_tui)
    }

    /// Split `command` without a shell and append nothing yet.
    ///
    /// Empty or whitespace-only commands are rejected instead of silently
    /// falling back to another program.
    pub fn from_command(command: &str, is_tui: bool) -> Result<Self> {
        let mut parts = command.split_ascii_whitespace();
        let program = parts
            .next()
            .context("file manager command is empty; set file_manager in config.toml")?;
        Ok(Self {
            program: program.to_string(),
            args: parts.map(str::to_string).collect(),
            is_tui,
        })
    }

    /// Build the `Command` for `target` without a shell.
    pub fn command(&self, target: &Path) -> Command {
        let mut command = Command::new(&self.program);
        command.args(&self.args);
        command.arg(target);
        command
    }

    /// Launch the file manager on `target`.
    ///
    /// GUI commands are detached; TUI commands inherit the terminal and wait
    /// for the process to exit. A TUI caller is responsible for suspending the
    /// terminal first.
    pub fn open(&self, target: &Path) -> Result<()> {
        if self.is_tui {
            self.open_tui(target)
        } else {
            self.open_gui(target)
        }
    }

    /// Spawn a GUI file manager detached and return immediately.
    ///
    /// stdin/stdout/stderr are `/dev/null` so the file manager can never steal
    /// or corrupt the TUI/CLI terminal. The child is waited on in a small
    /// background thread so a long-running TUI does not accumulate zombies.
    pub fn open_gui(&self, target: &Path) -> Result<()> {
        let mut child = self
            .command(target)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .with_context(|| format!("failed to launch file manager '{}'", self.program))?;
        let _ = std::thread::Builder::new()
            .name("hegn-file-manager-reap".into())
            .spawn(move || {
                let _ = child.wait();
            });
        Ok(())
    }

    /// Run a terminal file manager with inherited stdio and wait for it.
    pub fn open_tui(&self, target: &Path) -> Result<()> {
        let status = self
            .command(target)
            .stdin(Stdio::inherit())
            .stdout(Stdio::inherit())
            .stderr(Stdio::inherit())
            .status()
            .with_context(|| format!("failed to launch file manager '{}'", self.program))?;
        if !status.success() {
            bail!("file manager '{}' exited with {status}", self.program);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    use std::path::PathBuf;
    use std::time::{Duration, Instant};

    use hegn_config::FileManagerMode;

    fn write_script(path: &Path, body: &str) {
        fs::write(path, format!("#!/bin/sh\nset -eu\n{body}\n")).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
    }

    fn args_of(command: &Command) -> Vec<String> {
        command
            .get_args()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect()
    }

    #[test]
    fn commands_are_split_without_a_shell_and_the_target_is_appended() {
        let manager = FileManager::from_command("yazi --hidden", true).unwrap();
        assert_eq!(manager.program, "yazi");
        assert_eq!(manager.args, ["--hidden"]);
        assert!(manager.is_tui);
        let command = manager.command(Path::new("/mnt/vm/projects/demo"));
        assert_eq!(command.get_program().to_string_lossy(), "yazi");
        assert_eq!(args_of(&command), ["--hidden", "/mnt/vm/projects/demo"]);

        let manager = FileManager::from_command("nautilus --new-window", false).unwrap();
        assert_eq!(manager.program, "nautilus");
        assert_eq!(manager.args, ["--new-window"]);
        assert!(!manager.is_tui);
    }

    #[test]
    fn metacharacters_stay_inert_arguments_and_program_names() {
        let manager = FileManager::from_command("vi; rm -rf /", false).unwrap();
        assert_eq!(
            manager.program, "vi;",
            "shell metacharacters must stay part of the program name"
        );
        assert_eq!(manager.args, ["rm", "-rf", "/"]);

        // Execute a fake manager whose arguments contain shell syntax; a shell
        // would expand or execute them, direct `Command::new` must not.
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("args.log");
        let script = dir.path().join("fake-fm");
        write_script(
            &script,
            &format!("printf '%s\\n' \"$@\" > {}", log.display()),
        );
        let command = format!("{} --hidden", script.display());
        let manager = FileManager::from_command(&command, true).unwrap();
        let target = PathBuf::from(format!(
            "{}; touch {}",
            dir.path().join("a b").display(),
            dir.path().join("evil").display()
        ));
        manager.open(&target).unwrap();
        let logged = fs::read_to_string(&log).unwrap();
        assert_eq!(
            logged.lines().collect::<Vec<_>>(),
            ["--hidden", target.to_str().unwrap()]
        );
        assert!(
            !dir.path().join("evil").exists(),
            "no shell command was executed"
        );
    }

    #[test]
    fn empty_commands_are_rejected() {
        for command in ["", "   ", "\t\n"] {
            let error = FileManager::from_command(command, false)
                .unwrap_err()
                .to_string();
            assert!(error.contains("file manager command is empty"), "{error}");
        }
    }

    #[test]
    fn resolve_uses_gui_and_tui_detection_from_config() {
        let mut config = Config::default();
        let manager = FileManager::resolve(&config).unwrap();
        assert_eq!(manager.program, "xdg-open");
        assert!(!manager.is_tui);

        config.file_manager = "/usr/bin/yazi --hidden".into();
        let manager = FileManager::resolve(&config).unwrap();
        assert_eq!(manager.program, "/usr/bin/yazi");
        assert_eq!(manager.args, ["--hidden"]);
        assert!(manager.is_tui);

        config.file_manager = "nautilus --new-window".into();
        let manager = FileManager::resolve(&config).unwrap();
        assert_eq!(manager.program, "nautilus");
        assert!(!manager.is_tui);

        config.file_manager = "yazi".into();
        config.file_manager_mode = FileManagerMode::Gui;
        let manager = FileManager::resolve(&config).unwrap();
        assert!(!manager.is_tui, "explicit gui overrides auto detection");

        config.file_manager = "nautilus".into();
        config.file_manager_mode = FileManagerMode::Tui;
        let manager = FileManager::resolve(&config).unwrap();
        assert!(manager.is_tui, "explicit tui overrides auto detection");
    }

    #[test]
    fn gui_managers_spawn_detached_and_receive_the_target() {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("args.log");
        let script = dir.path().join("gui-manager");
        write_script(
            &script,
            &format!("printf '%s\\n' \"$@\" > {}", log.display()),
        );
        let config = Config {
            file_manager: format!("{} --new-window", script.display()),
            file_manager_mode: FileManagerMode::Gui,
            ..Config::default()
        };
        let manager = FileManager::resolve(&config).unwrap();
        assert!(!manager.is_tui);

        let target = dir.path().join("mounted projects");
        manager.open(&target).unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while !log.is_file() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        let logged = fs::read_to_string(&log).expect("fake GUI manager did not run");
        assert_eq!(
            logged.lines().collect::<Vec<_>>(),
            ["--new-window", target.to_str().unwrap()]
        );
    }

    #[test]
    fn tui_managers_run_synchronously_and_report_failure() {
        let dir = tempfile::tempdir().unwrap();
        let ok = FileManager::from_command("/bin/true", true).unwrap();
        ok.open(dir.path()).unwrap();

        let failed = FileManager::from_command("/bin/false", true).unwrap();
        let error = failed.open(dir.path()).unwrap_err().to_string();
        assert!(error.contains("/bin/false"), "{error}");
        assert!(error.contains("exited with"), "{error}");
    }
}
