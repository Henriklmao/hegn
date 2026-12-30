//! Serial-console integrations and the host-side actions that open them.
//!
//! Host-side integrations only decide where the serial console is displayed;
//! the launched command always runs inside the VM. `auto` prefers herdr, then
//! tmux, then the current terminal.

use std::env;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail};
use hegn_config::launch::Integration;

use super::command::LaunchSpec;
use super::herdr_agent::{herdr_agent_for_command, is_known_herdr_agent};
#[cfg(test)]
use hegn_shared::text::shell_quote;

/// Host-side action needed to show the launched command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LaunchAction {
    /// Send the command to the embedded console.
    Embedded { command: String },
    /// Suspend the TUI and attach the current terminal.
    External {
        vm: String,
        command: Option<String>,
        bar: bool,
    },
    /// Run a host command that opens another terminal.
    Spawn { program: String, args: Vec<String> },
    /// Ask herdr for a new tab, then run the attach command in its root pane.
    HerdrTab {
        command: String,
        cwd: PathBuf,
        label: String,
        herdr_agent: Option<String>,
    },
}

/// Herdr agent identifier implied by a launch spec.
///
/// Shell launches never carry a hint; named launches are mapped through the
/// executable at the start of their command.
fn herdr_agent_for_spec(spec: &LaunchSpec) -> Option<String> {
    if spec.is_shell() {
        None
    } else {
        herdr_agent_for_command(&spec.command).map(str::to_string)
    }
}

/// Window/tab label for a multiplexer pane.
///
/// The project name keeps tabs distinguishable: one VM can host several
/// projects and several tabs can point at the same VM. The attached project
/// wins over the pane's working directory, which may be a VM-level path. Falls
/// back to the VM name when neither yields a name.
pub fn tab_label(attach_project: Option<&Path>, project: &Path, vm: &str) -> String {
    attach_project
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or(project)
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| vm.to_string())
}

/// Translate a resolved spec into the action the TUI/CLI should perform.
///
/// `attach_project` selects the project whose guest directory an `attach`
/// integration should open. It is ignored for non-attach launches.
///
/// `label` overrides the multiplexer window/tab name. Callers pass one when the
/// project is only known out of band; otherwise the name is derived from
/// `attach_project`, then `project`, then the VM.
pub fn action(
    spec: &LaunchSpec,
    vm: &str,
    project: &Path,
    hegn: &Path,
    attach_project: Option<&Path>,
    label: Option<&str>,
) -> Result<LaunchAction> {
    let integration = spec.integration.resolve();
    let label = hegn_session::logs::sanitize_label(
        &label
            .map(str::to_string)
            .unwrap_or_else(|| tab_label(attach_project, project, vm)),
    );
    let command = (!spec.is_shell()).then(|| spec.command.clone());
    match integration {
        Integration::Embedded => Ok(LaunchAction::Embedded {
            command: spec.command.clone(),
        }),
        Integration::External => Ok(LaunchAction::External {
            vm: vm.to_string(),
            command,
            bar: spec.bar,
        }),
        Integration::Tmux => {
            if env::var_os("TMUX").is_none() {
                bail!("tmux launch integration requires running hegn inside tmux");
            }
            // Pass direct argv after `--` so tmux execs `hegn` directly without
            // routing arguments through the user's `$SHELL` (avoiding fish/csh
            // quoting mismatches).
            let mut args = vec![
                "new-window".into(),
                "-n".into(),
                label,
                "-c".into(),
                project.display().to_string(),
                "--".into(),
            ];
            args.extend(attach_argv(
                hegn,
                vm,
                attach_project,
                command.as_deref(),
                spec.bar,
            ));
            Ok(LaunchAction::Spawn {
                program: "tmux".into(),
                args,
            })
        }
        Integration::Herdr => {
            if env::var("HERDR_ENV").ok().as_deref() != Some("1") {
                bail!("herdr launch integration requires running hegn inside herdr");
            }
            Ok(LaunchAction::HerdrTab {
                command: attach_shell_command(
                    hegn,
                    vm,
                    attach_project,
                    command.as_deref(),
                    spec.bar,
                ),
                cwd: project.to_path_buf(),
                label,
                herdr_agent: herdr_agent_for_spec(spec),
            })
        }
        Integration::Auto => unreachable!("Auto is resolved before building an action"),
    }
}

/// Build the direct argument vector for `hegn attach`.
fn attach_argv(
    hegn: &Path,
    vm: &str,
    project: Option<&Path>,
    command: Option<&str>,
    bar: bool,
) -> Vec<String> {
    let mut argv = vec![hegn.to_string_lossy().into_owned()];
    // tmux/herdr panes start from their own server environment, so pass the
    // config explicitly instead of relying on environment inheritance.
    if let Some(config) = env::var_os("HEGN_CONFIG") {
        argv.push("--config".into());
        argv.push(config.to_string_lossy().into_owned());
    }
    argv.push("attach".into());
    if let Some(project) = project.filter(|path| !path.as_os_str().is_empty()) {
        let project = project.display().to_string();
        if project.starts_with('-') {
            argv.push("--".into());
        }
        argv.push(project);
    } else {
        // The first positional of `hegn attach` is a project name. Target the
        // VM explicitly so a VM that is not also a registered project still
        // resolves.
        argv.push("--vm".into());
        argv.push(vm.to_string());
    }
    if let Some(command) = command {
        argv.push("--command".into());
        argv.push(command.to_string());
    }
    if !bar {
        argv.push("--no-bar".into());
    }
    argv
}

/// Quote one argument safely for both POSIX shells (`sh`/`bash`/`zsh`) and
/// `fish` (where `\` inside single quotes escapes `'` and `\`).
fn shell_quote_cross_shell(value: &str) -> String {
    if !value.is_empty()
        && value
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || "-_./:=@%+,".contains(ch))
    {
        return value.to_string();
    }
    let mut out = String::with_capacity(value.len() + 2);
    out.push('\'');
    for ch in value.chars() {
        match ch {
            '\'' => out.push_str(r#"'\''"#),
            '\\' => out.push_str(r"'\\'"),
            other => out.push(other),
        }
    }
    out.push('\'');
    out
}

/// Build the `hegn attach` command used inside tmux/herdr panes.
///
/// A project selector is preferred because it also sets the guest working
/// directory and environment. Without one, the VM is targeted explicitly so a
/// VM that is not also a registered project still resolves.
pub fn attach_shell_command(
    hegn: &Path,
    vm: &str,
    project: Option<&Path>,
    command: Option<&str>,
    bar: bool,
) -> String {
    attach_argv(hegn, vm, project, command, bar)
        .iter()
        .map(|arg| shell_quote_cross_shell(arg))
        .collect::<Vec<_>>()
        .join(" ")
}

/// Arguments for `herdr tab create`.
fn herdr_tab_args(cwd: &Path, label: &str) -> Vec<String> {
    vec![
        "tab".into(),
        "create".into(),
        "--cwd".into(),
        cwd.display().to_string(),
        "--label".into(),
        label.into(),
        "--focus".into(),
    ]
}

/// Extract an id from a JSON string or an object that carries one.
fn id_from_value(value: Option<&serde_json::Value>, keys: &[&str]) -> Option<String> {
    let value = value?;
    if let Some(id) = value.as_str() {
        return Some(id.to_string());
    }
    keys.iter().find_map(|key| {
        value
            .get(*key)
            .and_then(serde_json::Value::as_str)
            .map(str::to_string)
    })
}

/// Parse the tab and root-pane ids from `herdr tab create --json` output.
fn parse_tab_ids(stdout: &str) -> Result<(String, String)> {
    let value: serde_json::Value = serde_json::from_str(stdout)
        .with_context(|| format!("herdr returned invalid JSON for the new tab: {stdout}"))?;
    let tab = id_from_value(value.pointer("/result/tab"), &["tab_id", "id"])
        .or_else(|| id_from_value(value.pointer("/result/tab_id"), &["id"]))
        .with_context(|| format!("herdr did not return a tab id (response: {stdout})"))?;
    let root_pane = id_from_value(value.pointer("/result/root_pane"), &["pane_id", "id"])
        .with_context(|| format!("herdr did not return a root pane id (response: {stdout})"))?;
    Ok((tab, root_pane))
}

/// Run a command, retrying briefly while the executable is held open for
/// writing (`ETXTBSY`).
///
/// A concurrent `fork` can inherit a write descriptor to a freshly written
/// executable; retrying avoids a spurious "Text file busy" failure.
fn command_output_retrying_busy(command: &mut Command) -> std::io::Result<std::process::Output> {
    const ATTEMPTS: usize = 10;
    let mut attempt = 0;
    loop {
        match command.output() {
            Err(err) if err.raw_os_error() == Some(libc::ETXTBSY) && attempt + 1 < ATTEMPTS => {
                attempt += 1;
                std::thread::sleep(Duration::from_millis(5 * attempt as u64));
            }
            result => return result,
        }
    }
}

/// Create a herdr tab and run the attach command in its root pane.
pub fn spawn_herdr_tab(
    command: &str,
    cwd: &Path,
    label: &str,
    herdr_agent: Option<&str>,
) -> Result<()> {
    spawn_herdr_tab_with(Path::new("herdr"), command, cwd, label, herdr_agent)
}

/// Whether the `herdr` binary can be executed.
pub fn herdr_available() -> bool {
    let mut command = Command::new("herdr");
    command.arg("--version");
    command_output_retrying_busy(&mut command).is_ok_and(|output| output.status.success())
}

fn spawn_herdr_tab_with(
    program: &Path,
    command: &str,
    cwd: &Path,
    label: &str,
    herdr_agent: Option<&str>,
) -> Result<()> {
    if let Some(agent) = herdr_agent
        && !is_known_herdr_agent(agent)
    {
        bail!("unknown herdr agent id {agent:?}");
    }
    let mut create = Command::new(program);
    create.args(herdr_tab_args(cwd, label));
    let output = command_output_retrying_busy(&mut create)
        .context("failed to run herdr; is it installed?")?;
    if !output.status.success() {
        bail!(
            "herdr tab create failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    let (tab, root_pane) = parse_tab_ids(&String::from_utf8_lossy(&output.stdout))?;
    if let Err(err) = dispatch_herdr_command(program, &root_pane, command, herdr_agent) {
        // Never leave a ready host shell in the project directory behind.
        let mut close = Command::new(program);
        close.args(["tab", "close", &tab]);
        let _ = command_output_retrying_busy(&mut close);
        return Err(err);
    }
    Ok(())
}

static HERDR_MARKER_SEQ: AtomicU64 = AtomicU64::new(0);

struct HerdrMarkers {
    dir: PathBuf,
    ready: PathBuf,
    started: PathBuf,
}

impl HerdrMarkers {
    fn new() -> Result<Self> {
        for _ in 0..64 {
            let seq = HERDR_MARKER_SEQ.fetch_add(1, Ordering::Relaxed);
            let nanos = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |elapsed| elapsed.as_nanos());
            let dir = std::env::temp_dir()
                .join(format!("hegn-herdr-{}-{seq}-{nanos}", std::process::id()));
            let mut builder = std::fs::DirBuilder::new();
            #[cfg(unix)]
            {
                use std::os::unix::fs::DirBuilderExt;
                builder.mode(0o700);
            }
            match builder.create(&dir) {
                Ok(()) => {
                    return Ok(Self {
                        ready: dir.join("ready"),
                        started: dir.join("started"),
                        dir,
                    });
                }
                Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(err) => {
                    return Err(err).with_context(|| {
                        format!("failed to create herdr marker directory {}", dir.display())
                    });
                }
            }
        }
        bail!("could not allocate a unique herdr marker directory");
    }
}

impl Drop for HerdrMarkers {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn wait_for_marker(path: &Path, timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    loop {
        if path.exists() {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn run_herdr_pane(program: &Path, pane: &str, command: &str) -> Result<()> {
    let mut run = Command::new(program);
    run.args(["pane", "run", pane, command]);
    let output = command_output_retrying_busy(&mut run)
        .context("failed to run the launch command in herdr")?;
    if !output.status.success() {
        let message = String::from_utf8_lossy(&output.stderr).trim().to_string();
        bail!("herdr pane run failed: {message}");
    }
    Ok(())
}

/// Clear the visible screen and scrollback before replacing the pane shell.
///
/// The readiness probes and the attach line are typed into the fresh host
/// shell by herdr and echoed by its line editor. Clearing right before `exec`
/// removes that bootstrap noise so the pane only shows the guest session.
const CLEAR_PANE_DISPLAY: &str = r"printf '\033[2J\033[3J\033[H'";

/// Queue the command only after the new tab's shell accepts input.
///
/// `herdr pane run` acknowledges admission even when the pane's shell is still
/// starting and drops the keystrokes; that used to leave a plain host shell in
/// the project directory. An idempotent marker probe waits until the shell
/// actually executes input. The final `exec` replaces the shell so an exiting
/// or failed attach closes the pane instead of falling back to a host shell.
fn dispatch_herdr_command(
    program: &Path,
    pane: &str,
    command: &str,
    herdr_agent: Option<&str>,
) -> Result<()> {
    let markers = HerdrMarkers::new()?;

    let ready_quoted = shell_quote_cross_shell(&markers.ready.display().to_string());
    let probe = format!("printf '' > {ready_quoted}");
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        run_herdr_pane(program, pane, &probe)?;
        if wait_for_marker(&markers.ready, Duration::from_millis(200)) {
            break;
        }
        if Instant::now() >= deadline {
            bail!("herdr pane '{pane}' did not accept the attach command in time");
        }
    }
    let _ = std::fs::remove_file(&markers.ready);

    let started_quoted = shell_quote_cross_shell(&markers.started.display().to_string());
    let wrapped = match herdr_agent {
        Some(agent) => format!(
            "printf '' > {started_quoted}; {CLEAR_PANE_DISPLAY}; exec env HERDR_AGENT={} {command}",
            shell_quote_cross_shell(agent)
        ),
        None => format!("printf '' > {started_quoted}; {CLEAR_PANE_DISPLAY}; exec {command}"),
    };
    run_herdr_pane(program, pane, &wrapped)?;
    if !wait_for_marker(&markers.started, Duration::from_secs(2)) {
        bail!("herdr pane '{pane}' did not execute the attach command");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::launch::command::LaunchSpec;

    #[test]
    fn external_actions_carry_the_command_and_bar_setting() {
        let spec = LaunchSpec {
            name: "opencode".into(),
            command: "opencode".into(),
            integration: Integration::External,
            bar: false,
        };
        let action = action(
            &spec,
            "demo",
            Path::new("/tmp/demo"),
            Path::new("/bin/hegn"),
            None,
            None,
        )
        .unwrap();
        assert_eq!(
            action,
            LaunchAction::External {
                vm: "demo".into(),
                command: Some("opencode".into()),
                bar: false
            }
        );
    }

    #[test]
    fn attach_shell_commands_are_quoted() {
        let command = attach_shell_command(
            Path::new("/usr/bin/hegn"),
            "demo",
            None,
            Some("opencode --model 'x y'"),
            false,
        );
        assert!(command.contains("'/usr/bin/hegn'") || command.contains("/usr/bin/hegn"));
        assert!(command.contains(" attach --vm demo"), "{command}");
        assert!(command.contains("--no-bar"));
        assert!(command.contains("opencode --model"));
        assert!(command.contains(r#"'\''"#));
    }

    #[test]
    fn attach_shell_command_targets_the_vm_flag() {
        let command = attach_shell_command(Path::new("/usr/bin/hegn"), "main", None, None, true);
        assert_eq!(command, "/usr/bin/hegn attach --vm main");
    }

    #[test]
    fn attach_shell_command_prefers_a_project_selector() {
        let command = attach_shell_command(
            Path::new("/usr/bin/hegn"),
            "main",
            Some(Path::new("/projects/disp")),
            None,
            true,
        );
        assert_eq!(command, "/usr/bin/hegn attach /projects/disp");
        assert!(!command.contains("--vm"), "{command}");
    }

    #[test]
    fn shell_quoting_wraps_empty_and_metacharacter_values() {
        assert_eq!(shell_quote("/usr/bin/hegn"), "/usr/bin/hegn");
        assert_eq!(shell_quote("demo-1_2"), "demo-1_2");
        assert_eq!(shell_quote(""), "''");
        assert_eq!(shell_quote("a b"), "'a b'");
        assert_eq!(shell_quote("$(id)"), "'$(id)'");
        assert_eq!(shell_quote("a;reboot"), "'a;reboot'");
        assert_eq!(shell_quote("it's"), r#"'it'\''s'"#);
        for value in ["a b", "$(id)", "a;b", "a\nb", "x\"y", "`id`"] {
            let quoted = shell_quote(value);
            assert!(
                quoted.starts_with('\'') && quoted.ends_with('\''),
                "{value:?} must be single-quoted: {quoted}"
            );
        }
    }

    #[test]
    fn attach_commands_quote_vm_and_command_arguments() {
        let command = attach_shell_command(
            Path::new("/usr/bin/hegn"),
            "demo;reboot",
            None,
            Some("$(rm -rf /)"),
            true,
        );
        assert!(command.contains("'demo;reboot'"), "{command}");
        assert!(command.contains("--vm 'demo;reboot'"), "{command}");
        assert!(command.contains("'$(rm -rf /)'"), "{command}");
        assert!(!command.contains("--no-bar"));
    }

    #[test]
    fn a_shell_launch_has_no_command_in_external_actions() {
        let spec = LaunchSpec {
            name: "shell".into(),
            command: String::new(),
            integration: Integration::External,
            bar: true,
        };
        let action = action(
            &spec,
            "demo",
            Path::new("/tmp/demo"),
            Path::new("/bin/hegn"),
            None,
            None,
        )
        .unwrap();
        assert_eq!(
            action,
            LaunchAction::External {
                vm: "demo".into(),
                command: None,
                bar: true
            }
        );
    }

    #[test]
    fn embedded_actions_keep_the_full_command() {
        let spec = LaunchSpec {
            name: "review".into(),
            command: "opencode --model test".into(),
            integration: Integration::Embedded,
            bar: false,
        };
        let action = action(
            &spec,
            "demo",
            Path::new("/tmp/demo"),
            Path::new("/bin/hegn"),
            None,
            None,
        )
        .unwrap();
        assert_eq!(
            action,
            LaunchAction::Embedded {
                command: "opencode --model test".into()
            }
        );
    }

    #[test]
    fn tab_labels_prefer_the_project_name() {
        // The attached project wins over the pane's working directory.
        assert_eq!(
            tab_label(
                Some(Path::new("/projects/disp")),
                Path::new("/projects/other"),
                "main"
            ),
            "disp"
        );
        // Without an attached project, the working directory names the tab.
        assert_eq!(
            tab_label(None, Path::new("/projects/disp"), "hegn-main"),
            "disp"
        );
        // Unknown project: fall back to the VM name, never to a bare path.
        assert_eq!(tab_label(None, Path::new(""), "hegn-main"), "hegn-main");
        assert_eq!(
            tab_label(Some(Path::new("")), Path::new("/"), "main"),
            "main"
        );
    }

    #[test]
    fn herdr_tab_args_carry_cwd_label_and_focus() {
        assert_eq!(
            herdr_tab_args(Path::new("/tmp/demo"), "demo"),
            vec![
                "tab",
                "create",
                "--cwd",
                "/tmp/demo",
                "--label",
                "demo",
                "--focus"
            ]
        );
    }

    #[test]
    fn parse_tab_ids_accepts_strings_and_objects() {
        let (tab, pane) =
            parse_tab_ids(r#"{"result":{"tab":"tab_1","root_pane":"pane_1"}}"#).unwrap();
        assert_eq!((tab.as_str(), pane.as_str()), ("tab_1", "pane_1"));
        let (tab, pane) =
            parse_tab_ids(r#"{"result":{"tab":{"tab_id":"t"},"root_pane":{"pane_id":"p"}}}"#)
                .unwrap();
        assert_eq!((tab.as_str(), pane.as_str()), ("t", "p"));
    }

    #[test]
    fn parse_tab_ids_rejects_garbage_and_missing_panes() {
        assert!(parse_tab_ids("not json").is_err());
        let err = parse_tab_ids(r#"{"result":{"tab":"tab_1"}}"#)
            .unwrap_err()
            .to_string();
        assert!(err.contains("root pane"), "{err}");
        assert!(err.contains("response"), "{err}");
    }

    #[cfg(unix)]
    #[test]
    fn herdr_command_waits_for_the_new_shell_and_never_returns_to_it() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("calls.log");
        let count = dir.path().join("count");
        let target = dir.path().join("attached");
        let program = dir.path().join("herdr");
        std::fs::write(
            &program,
            format!(
                "#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{}'\ncase \"$1 $2\" in\n\
                 'tab create') echo '{{\"result\":{{\"tab\":\"t1\",\"root_pane\":\"p1\"}}}}' ;;\n\
                 'pane run')\n\
                   n=$(cat '{}' 2>/dev/null || echo 0)\n\
                   n=$((n + 1)); echo \"$n\" > '{}'\n\
                   if [ \"$n\" -gt 1 ]; then /bin/sh -c \"$4\"; fi ;;\n\
                 'tab close') : ;;\n\
                 esac\nexit 0\n",
                log.display(),
                count.display(),
                count.display(),
            ),
        )
        .unwrap();
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();

        spawn_herdr_tab_with(
            &program,
            &format!("touch '{}'", target.display()),
            Path::new("/tmp"),
            "hegn-demo",
            None,
        )
        .unwrap();

        assert!(target.exists(), "the attach command must eventually run");
        let calls = std::fs::read_to_string(&log).unwrap();
        assert!(
            calls
                .lines()
                .filter(|line| line.starts_with("pane run"))
                .count()
                >= 3,
            "expected dropped probe + accepted probe + wrapped command: {calls}"
        );
        assert!(
            calls.contains("; exec touch '"),
            "the command must replace the pane shell, not return to it: {calls}"
        );
        assert!(
            !calls.contains("HERDR_AGENT"),
            "a plain attach must not export an agent hint: {calls}"
        );
        let start_call = calls
            .lines()
            .find(|line| line.contains("exec touch '"))
            .expect("start command must be logged");
        assert!(
            start_call.contains(CLEAR_PANE_DISPLAY),
            "the echoed bootstrap lines must be cleared before attach: {start_call}"
        );
        assert!(
            start_call.find(CLEAR_PANE_DISPLAY) < start_call.find("exec touch '"),
            "clearing must happen before exec: {start_call}"
        );
        assert!(!calls.contains("tab close"), "{calls}");
    }

    #[cfg(unix)]
    #[test]
    fn failed_pane_run_closes_the_new_tab() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("calls.log");
        let program = dir.path().join("herdr");
        std::fs::write(
            &program,
            format!(
                "#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{}'\ncase \"$1 $2\" in\n\
                 'tab create') echo '{{\"result\":{{\"tab\":\"t1\",\"root_pane\":\"p1\"}}}}' ;;\n\
                 'pane run') echo boom >&2; exit 1 ;;\nesac\nexit 0\n",
                log.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();

        let err = spawn_herdr_tab_with(
            &program,
            "hegn attach --vm demo",
            Path::new("/tmp"),
            "hegn-demo",
            None,
        )
        .unwrap_err()
        .to_string();
        assert!(err.contains("pane run failed"), "{err}");
        let calls = std::fs::read_to_string(&log).unwrap();
        assert!(calls.contains("tab create"), "{calls}");
        assert!(calls.contains("tab close t1"), "{calls}");
    }

    #[test]
    fn herdr_specs_detect_agent_commands_and_skip_shells() {
        let agent = LaunchSpec {
            name: "opencode".into(),
            command: "FOO=1 opencode --model x".into(),
            integration: Integration::Herdr,
            bar: false,
        };
        assert_eq!(herdr_agent_for_spec(&agent).as_deref(), Some("opencode"));

        let shell = LaunchSpec {
            name: "shell".into(),
            command: String::new(),
            integration: Integration::Herdr,
            bar: true,
        };
        assert_eq!(herdr_agent_for_spec(&shell), None);

        let unknown = LaunchSpec {
            name: "build".into(),
            command: "make test".into(),
            integration: Integration::Herdr,
            bar: false,
        };
        assert_eq!(herdr_agent_for_spec(&unknown), None);
    }

    #[cfg(unix)]
    #[test]
    fn herdr_agent_launch_exports_the_hint_before_exec() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("calls.log");
        let target = dir.path().join("attached");
        let program = dir.path().join("herdr");
        std::fs::write(
            &program,
            format!(
                "#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{}'\ncase \"$1 $2\" in\n\
                 'tab create') echo '{{\"result\":{{\"tab\":\"t1\",\"root_pane\":\"p1\"}}}}' ;;\n\
                 'pane run') /bin/sh -c \"$4\" ;;\n\
                 esac\nexit 0\n",
                log.display(),
            ),
        )
        .unwrap();
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();

        spawn_herdr_tab_with(
            &program,
            &format!("touch '{}'", target.display()),
            Path::new("/tmp"),
            "hegn-demo",
            Some("opencode"),
        )
        .unwrap();

        assert!(target.exists(), "the attach command must eventually run");
        let calls = std::fs::read_to_string(&log).unwrap();
        let start_call = calls
            .lines()
            .find(|line| line.contains("exec env HERDR_AGENT=opencode "))
            .unwrap_or_else(|| panic!("start command must carry the agent hint: {calls}"));
        assert!(
            start_call.contains("exec env HERDR_AGENT=opencode touch '"),
            "the env hint must wrap the command: {start_call}"
        );
        assert!(
            start_call.contains(CLEAR_PANE_DISPLAY),
            "the echoed bootstrap lines must be cleared before attach: {start_call}"
        );
        assert!(
            start_call.find(CLEAR_PANE_DISPLAY) < start_call.find("exec env HERDR_AGENT=opencode "),
            "clearing must happen before exec: {start_call}"
        );
        assert!(!calls.contains("; exec touch '"), "{calls}");
    }

    #[test]
    fn herdr_tab_rejects_unknown_agent_ids_before_spawning() {
        let err = spawn_herdr_tab_with(
            Path::new("/nonexistent/herdr"),
            "true",
            Path::new("/tmp"),
            "hegn-demo",
            Some("opencode\nrm -rf /"),
        )
        .unwrap_err()
        .to_string();
        assert!(err.contains("unknown herdr agent id"), "{err}");
        assert!(is_known_herdr_agent("opencode"));
        assert!(!is_known_herdr_agent("unknown"));
    }

    #[test]
    fn cross_shell_quoting_escapes_backslashes_for_fish_and_posix() {
        let quoted = shell_quote_cross_shell(r"a\';id;#");
        assert_eq!(quoted, r"'a'\\''\'';id;#'");
    }
}
