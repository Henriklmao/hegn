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
use std::path::{Path, PathBuf};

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

/// `systemctl --user <args>` success as a boolean.
fn systemctl_query(args: &[&str]) -> bool {
    std::process::Command::new("systemctl")
        .arg("--user")
        .args(args)
        .output()
        .is_ok_and(|output| output.status.success())
}

fn linger_enabled() -> bool {
    let user = current_user();
    match std::process::Command::new("loginctl")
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
}
