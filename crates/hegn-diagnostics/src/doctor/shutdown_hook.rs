//! systemd **user** unit that checkpoints running VMs when the host shuts down.
//!
//! The unit runs `hegn __shutdown-checkpoint` from its `ExecStop`. systemd
//! stops the unit as part of `shutdown.target` because of
//! `Conflicts=shutdown.target` + `Before=shutdown.target`, which is the only
//! reliable hook available to an unprivileged user unit. `RemainAfterExit=yes`
//! keeps it active (and therefore stoppable) between boot and shutdown.
//!
//! Installation is a doctor setup action, not a public command.

use std::fs;
use std::io::Write;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use anyhow::{Context, Result, bail};
use serde::Serialize;

/// Name of the generated user unit.
pub const UNIT_NAME: &str = "hegn-checkpoint.service";

/// The user unit directory, honouring `$XDG_CONFIG_HOME` through `dirs`.
fn config_root() -> PathBuf {
    dirs::config_dir()
        .or_else(|| dirs::home_dir().map(|home| home.join(".config")))
        .unwrap_or_else(|| PathBuf::from(".config"))
}

/// Where the user unit lives on this host.
pub fn unit_path() -> PathBuf {
    config_root().join("systemd/user").join(UNIT_NAME)
}

/// Whether the unit file exists. Checking the file is cheap and does not need
/// systemd, so setup actions can use it directly.
pub fn installed() -> bool {
    unit_path().is_file()
}

/// Render the user unit.
///
/// The hegn path is systemd-quoted because a unit file is not a shell script:
/// a path containing spaces must stay one `ExecStop` argument.
pub fn render_unit(hegn: &Path) -> String {
    format!(
        "[Unit]\n\
         Description=hegn VM checkpoint on host shutdown\n\
         DefaultDependencies=no\n\
         Before=shutdown.target\n\
         Conflicts=shutdown.target\n\
         \n\
         [Service]\n\
         Type=oneshot\n\
         RemainAfterExit=yes\n\
         ExecStart=/bin/true\n\
         ExecStop={} __shutdown-checkpoint\n\
         TimeoutStopSec=180\n\
         \n\
         [Install]\n\
         WantedBy=default.target\n",
        systemd_quote(hegn)
    )
}

/// Quote one `ExecStop` argument for a systemd unit file.
///
/// systemd's parser removes the quotes, unescapes `\\` and `\"`, expands `$VAR`
/// environment references and `%` specifiers. Escaping all four keeps the path a
/// single literal argument, matching `network::service::exec_arg`.
pub fn systemd_quote(path: &Path) -> String {
    let raw = path.to_string_lossy();
    let mut quoted = String::with_capacity(raw.len() + 2);
    quoted.push('"');
    for character in raw.chars() {
        match character {
            '"' => quoted.push_str("\\\""),
            '\\' => quoted.push_str("\\\\"),
            '$' => quoted.push_str("$$"),
            '%' => quoted.push_str("%%"),
            _ => quoted.push(character),
        }
    }
    quoted.push('"');
    quoted
}

/// Install state of the checkpoint unit.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Status {
    pub unit_path: PathBuf,
    pub installed: bool,
    pub enabled: bool,
    pub active: bool,
    /// Whether the user's systemd instance survives logout (`loginctl`).
    pub linger: bool,
}

/// Inspect the unit without changing anything.
///
/// Any systemctl/loginctl failure (missing systemd, no user manager, an older
/// system) is reported as `false`; a diagnostic must never fail because it
/// could not ask systemd.
pub fn status() -> Status {
    let path = unit_path();
    status_from(
        path,
        systemctl_query(&["is-enabled", "--quiet", UNIT_NAME]),
        systemctl_query(&["is-active", "--quiet", UNIT_NAME]),
        linger_enabled(),
    )
}

/// Pure constructor used by tests and [`status`].
pub fn status_from(unit_path: PathBuf, enabled: bool, active: bool, linger: bool) -> Status {
    Status {
        installed: unit_path.is_file(),
        unit_path,
        enabled,
        active,
        linger,
    }
}

/// What an install changed, and anything the user still has to do.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct InstallReport {
    pub unit_path: PathBuf,
    pub linger: bool,
    pub warnings: Vec<String>,
}

/// Install and enable the checkpoint unit.
///
/// `enable --now` is idempotent: re-running doctor updates the unit file and
/// starts the oneshot again if systemd had stopped it.
pub fn install() -> Result<InstallReport> {
    let hegn = hegn_executable()?;
    install_at(&unit_path(), &hegn, linger_enabled(), systemctl_run)
}

/// Install the rendered unit and run systemctl through `run`.
///
/// The injected `run` keeps unit tests away from the real user manager. Any
/// systemctl failure removes the half-installed unit again.
fn install_at(
    unit_path: &Path,
    hegn: &Path,
    linger: bool,
    run: impl Fn(&[&str]) -> Result<()>,
) -> Result<InstallReport> {
    if !hegn.is_absolute() {
        bail!(
            "the hegn executable path must be absolute: {}",
            hegn.display()
        );
    }
    if hegn.to_str().is_none() {
        bail!(
            "the hegn executable path is not valid UTF-8: {}",
            hegn.display()
        );
    }
    // A newline or NUL would split the ExecStop= line or truncate the argument
    // in the unit file, so refuse to render it at all.
    let raw = hegn.to_string_lossy();
    if raw.contains(['\n', '\r', '\0']) {
        bail!(
            "the hegn executable path contains a control character: {:?}",
            raw
        );
    }

    let previously_installed = unit_path.is_file();
    write_unit(unit_path, &render_unit(hegn))?;
    if let Err(err) = run(&["daemon-reload"]).and_then(|()| run(&["enable", "--now", UNIT_NAME])) {
        // A fresh install must not leave a unit that systemd never loaded.
        // An update keeps the new file: it was already enabled, and deleting a
        // working shutdown hook over a transient systemctl failure is worse.
        if !previously_installed {
            let _ = fs::remove_file(unit_path);
        }
        let _ = run(&["daemon-reload"]);
        return Err(err).context("failed to install the shutdown checkpoint unit");
    }

    let mut warnings = Vec::new();
    if !linger {
        warnings.push(format!(
            "the checkpoint unit only runs while a user session exists; run `loginctl \
             enable-linger {}` (may require admin) so it also runs while logged out",
            current_user()
        ));
    }
    Ok(InstallReport {
        unit_path: unit_path.to_path_buf(),
        linger,
        warnings,
    })
}

/// Disable and remove the checkpoint unit. A missing unit is not an error.
pub fn remove() -> Result<()> {
    remove_at(&unit_path(), systemctl_run)
}

/// Disable/remove through `run`; the injected runner keeps tests offline.
fn remove_at(unit_path: &Path, run: impl Fn(&[&str]) -> Result<()>) -> Result<()> {
    // `disable --now` reports "Unit ... not loaded" when the unit file is
    // already gone; only a disable failure for an existing unit is real, and
    // ignoring it would leave a dangling enable symlink behind.
    let present = unit_path.is_file();
    let disabled = run(&["disable", "--now", UNIT_NAME]);
    if present {
        disabled.context("failed to disable the shutdown checkpoint unit")?;
    }
    match fs::remove_file(unit_path) {
        Ok(()) => {}
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
        Err(err) => {
            return Err(err).with_context(|| format!("failed to remove {}", unit_path.display()));
        }
    }
    run(&["daemon-reload"]).context("failed to reload the user systemd manager")?;
    Ok(())
}

fn hegn_executable() -> Result<PathBuf> {
    let candidate = hegn_shared::process::current_exe()
        .ok()
        .or_else(|| std::env::args_os().next().map(PathBuf::from))
        .context("failed to locate the hegn executable")?;
    let absolute = if candidate.is_absolute() {
        candidate
    } else {
        std::env::current_dir()
            .context("failed to determine the working directory")?
            .join(candidate)
    };
    let resolved = absolute.canonicalize().unwrap_or(absolute);
    if !resolved.is_absolute() {
        bail!(
            "the hegn executable path is not absolute: {}",
            resolved.display()
        );
    }
    Ok(resolved)
}

fn write_unit(unit_path: &Path, contents: &str) -> Result<()> {
    let parent = unit_path
        .parent()
        .context("the shutdown hook unit path has no parent directory")?;
    let existed = parent.exists();
    fs::create_dir_all(parent).with_context(|| format!("failed to create {}", parent.display()))?;
    if !existed {
        fs::set_permissions(parent, fs::Permissions::from_mode(0o700))
            .with_context(|| format!("failed to restrict permissions on {}", parent.display()))?;
    }

    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or_default();
    let temporary = parent.join(format!(".{UNIT_NAME}.{}.{stamp}.tmp", std::process::id()));
    let result = (|| -> Result<()> {
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o644)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
            .open(&temporary)
            .with_context(|| format!("failed to create {}", temporary.display()))?;
        file.write_all(contents.as_bytes())
            .with_context(|| format!("failed to write {}", temporary.display()))?;
        file.sync_all()
            .with_context(|| format!("failed to sync {}", temporary.display()))?;
        file.set_permissions(fs::Permissions::from_mode(0o644))
            .with_context(|| format!("failed to set permissions on {}", temporary.display()))?;
        fs::rename(&temporary, unit_path)
            .with_context(|| format!("failed to replace {}", unit_path.display()))?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    result
}

fn systemctl_run(args: &[&str]) -> Result<()> {
    let output = Command::new("systemctl")
        .arg("--user")
        .args(args)
        .stdin(Stdio::null())
        .output()
        .context("failed to run systemctl --user")?;
    if output.status.success() {
        return Ok(());
    }
    let stderr = String::from_utf8_lossy(&output.stderr);
    let stdout = String::from_utf8_lossy(&output.stdout);
    let detail = if stderr.trim().is_empty() {
        stdout.trim()
    } else {
        stderr.trim()
    };
    bail!("systemctl --user {} failed: {detail}", args.join(" "));
}

/// `systemctl --user <args>` success as a boolean.
fn systemctl_query(args: &[&str]) -> bool {
    Command::new("systemctl")
        .arg("--user")
        .args(args)
        .output()
        .is_ok_and(|output| output.status.success())
}

fn linger_enabled() -> bool {
    let user = current_user();
    match Command::new("loginctl")
        .args(["show-user", &user, "-p", "Linger"])
        .output()
    {
        Ok(output) if output.status.success() => {
            parse_linger(&String::from_utf8_lossy(&output.stdout))
        }
        _ => false,
    }
}

/// Parse `loginctl show-user -p Linger` output (`Linger=yes` / `Linger=no`).
pub fn parse_linger(output: &str) -> bool {
    output.lines().any(|line| {
        line.trim()
            .strip_prefix("Linger=")
            .is_some_and(|value| value.trim().eq_ignore_ascii_case("yes"))
    })
}

fn current_user() -> String {
    std::env::var("USER").unwrap_or_else(|_| "unknown".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unit_hooks_execstop_into_shutdown() {
        let unit = render_unit(Path::new("/usr/bin/hegn"));
        assert!(
            unit.contains("ExecStop=\"/usr/bin/hegn\" __shutdown-checkpoint"),
            "{unit}"
        );
        assert!(unit.contains("Before=shutdown.target"), "{unit}");
        assert!(unit.contains("Conflicts=shutdown.target"), "{unit}");
        assert!(unit.contains("DefaultDependencies=no"), "{unit}");
        assert!(unit.contains("RemainAfterExit=yes"), "{unit}");
        assert!(unit.contains("TimeoutStopSec=180"), "{unit}");
        assert!(unit.contains("ExecStart=/bin/true"), "{unit}");
        assert!(unit.contains("WantedBy=default.target"), "{unit}");
        assert!(
            !unit.contains("multi-user.target"),
            "this is a user unit, not a system unit: {unit}"
        );
    }

    #[test]
    fn unit_quoting_keeps_spaces_and_metacharacters_literal() {
        assert_eq!(
            systemd_quote(Path::new("/usr/bin/hegn")),
            "\"/usr/bin/hegn\""
        );
        assert_eq!(
            systemd_quote(Path::new("/opt/my hegn/bin/hegn")),
            "\"/opt/my hegn/bin/hegn\""
        );
        assert_eq!(
            systemd_quote(Path::new("/opt/a\"b\\c")),
            "\"/opt/a\\\"b\\\\c\""
        );
        assert_eq!(
            systemd_quote(Path::new("/opt/$HOME/100%")),
            "\"/opt/$$HOME/100%%\""
        );
    }

    #[test]
    fn rendered_unit_quotes_a_path_with_spaces() {
        let unit = render_unit(Path::new("/opt/my hegn/bin/hegn"));
        assert!(
            unit.contains("ExecStop=\"/opt/my hegn/bin/hegn\" __shutdown-checkpoint"),
            "{unit}"
        );
    }

    #[test]
    fn linger_output_is_parsed() {
        assert!(parse_linger("Linger=yes\n"));
        assert!(parse_linger("Linger=YES"));
        assert!(!parse_linger("Linger=no\n"));
        assert!(!parse_linger(""));
        assert!(!parse_linger("SomethingElse=yes"));
    }

    #[test]
    fn status_reads_the_unit_file_and_reports_systemd_state() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(UNIT_NAME);

        let absent = status_from(path.clone(), false, false, false);
        assert!(!absent.installed);
        assert!(!absent.enabled);
        assert!(!absent.active);
        assert!(!absent.linger);

        fs::write(&path, render_unit(Path::new("/usr/bin/hegn"))).unwrap();
        let present = status_from(path.clone(), true, true, true);
        assert!(present.installed);
        assert!(present.enabled);
        assert!(present.active);
        assert!(present.linger);
        assert_eq!(present.unit_path, path);
    }

    type RecordedCalls = std::rc::Rc<std::cell::RefCell<Vec<Vec<String>>>>;

    fn recording_runner() -> (RecordedCalls, impl Fn(&[&str]) -> Result<()>) {
        let calls = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let recorded = std::rc::Rc::clone(&calls);
        let run = move |args: &[&str]| {
            recorded
                .borrow_mut()
                .push(args.iter().map(|arg| (*arg).to_string()).collect());
            Ok(())
        };
        (calls, run)
    }

    #[test]
    fn install_writes_the_unit_and_enables_it() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("systemd/user").join(UNIT_NAME);
        let (calls, run) = recording_runner();

        let report = install_at(&path, Path::new("/usr/bin/hegn"), true, run).unwrap();

        assert_eq!(report.unit_path, path);
        assert!(report.linger);
        assert!(report.warnings.is_empty(), "{report:?}");
        let unit = fs::read_to_string(&path).unwrap();
        assert!(unit.contains("ExecStop=\"/usr/bin/hegn\" __shutdown-checkpoint"));
        assert_eq!(
            *calls.borrow(),
            vec![
                vec!["daemon-reload".to_string()],
                vec![
                    "enable".to_string(),
                    "--now".to_string(),
                    UNIT_NAME.to_string()
                ],
            ]
        );
        let parent = path.parent().unwrap();
        assert_eq!(
            fs::metadata(parent).unwrap().permissions().mode() & 0o777,
            0o700
        );
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o644
        );
    }

    #[test]
    fn install_without_linger_returns_an_actionable_warning() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(UNIT_NAME);
        let (_calls, run) = recording_runner();

        let report = install_at(&path, Path::new("/usr/bin/hegn"), false, run).unwrap();

        assert!(!report.linger);
        assert_eq!(report.warnings.len(), 1, "{report:?}");
        assert!(report.warnings[0].contains("loginctl enable-linger"));
        assert!(report.warnings[0].contains("only runs while a user session exists"));
    }

    #[test]
    fn install_rejects_a_control_character_in_the_binary_path() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(UNIT_NAME);
        let (_calls, run) = recording_runner();

        let err = install_at(
            &path,
            Path::new("/opt/hegn\nExecStart=/bin/false"),
            true,
            run,
        )
        .unwrap_err()
        .to_string();
        assert!(err.contains("control character"), "{err}");
        assert!(!path.exists(), "a rejected path must not leave a unit");
    }

    #[test]
    fn install_rejects_a_relative_binary_and_cleans_up_a_failed_enable() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(UNIT_NAME);
        let (_calls, run) = recording_runner();
        assert!(install_at(&path, Path::new("hegn"), true, run).is_err());
        assert!(!path.exists());

        let failing = |args: &[&str]| {
            if args == &["enable", "--now", UNIT_NAME][..] {
                bail!("user manager is not running");
            }
            Ok(())
        };
        let err = install_at(&path, Path::new("/usr/bin/hegn"), true, failing).unwrap_err();
        assert!(format!("{err:#}").contains("failed to install"));
        assert!(!path.exists(), "a failed enable must not leave the unit");

        // Updating an existing unit must not delete a working hook.
        fs::write(&path, render_unit(Path::new("/usr/bin/hegn"))).unwrap();
        let still_failing = |args: &[&str]| {
            if args == &["enable", "--now", UNIT_NAME][..] {
                bail!("user manager is not running");
            }
            Ok(())
        };
        assert!(install_at(&path, Path::new("/usr/bin/hegn"), true, still_failing).is_err());
        assert!(path.exists(), "an update failure keeps the existing unit");
    }

    #[test]
    fn remove_keeps_the_unit_when_disable_fails() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(UNIT_NAME);
        fs::write(&path, render_unit(Path::new("/usr/bin/hegn"))).unwrap();

        let err = remove_at(&path, |_| bail!("permission denied")).unwrap_err();
        assert!(format!("{err:#}").contains("failed to disable"));
        assert!(path.exists());
    }

    #[test]
    fn remove_disables_the_unit_and_deletes_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(UNIT_NAME);
        fs::write(&path, render_unit(Path::new("/usr/bin/hegn"))).unwrap();
        let (calls, run) = recording_runner();

        remove_at(&path, run).unwrap();

        assert!(!path.exists());
        assert_eq!(
            *calls.borrow(),
            vec![
                vec![
                    "disable".to_string(),
                    "--now".to_string(),
                    UNIT_NAME.to_string()
                ],
                vec!["daemon-reload".to_string()],
            ]
        );
    }
}
