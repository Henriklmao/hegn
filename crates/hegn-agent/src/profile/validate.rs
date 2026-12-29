//! Profile validation and path expansion.
//!
//! Every value is checked before it reaches a root-owned guest script. Guest
//! targets are restricted to user and configuration locations, and sources may
//! not point at the filesystem root or the user's whole home directory.

use std::path::{Component, Path};

use anyhow::{Result, bail};

use super::{MAX_ENV_VALUE, MAX_TARGET_LEN, MAX_UPDATE_COMMAND_LEN};

pub use hegn_shared::paths::expand_home;

pub(super) fn validate_source(source: &Path) -> Result<()> {
    let expanded = expand_home(source);
    if expanded.as_os_str().is_empty() {
        bail!("profile source path cannot be empty");
    }
    if expanded == Path::new("/") {
        bail!("profile source cannot be the filesystem root");
    }
    if let Ok(canonical) = expanded.canonicalize()
        && canonical == Path::new("/")
    {
        bail!(
            "profile source {} resolves to the filesystem root",
            source.display()
        );
    }
    if let (Ok(canonical), Some(home)) = (expanded.canonicalize(), dirs::home_dir())
        && canonical == home
    {
        bail!(
            "profile source {} is the home directory; point it at a config subdirectory",
            source.display()
        );
    }
    if !expanded.is_absolute() {
        bail!(
            "profile source {} must be absolute or start with ~",
            source.display()
        );
    }
    if expanded.to_string_lossy().contains('\0') {
        bail!("profile source path contains a NUL byte");
    }
    Ok(())
}

pub(super) fn validate_guest_path(target: &str) -> Result<()> {
    if target.len() > MAX_TARGET_LEN {
        bail!("guest target {target:?} is too long");
    }
    if !target.starts_with('/') || target == "/" {
        bail!("guest target {target:?} must be an absolute path below /");
    }
    if target
        .chars()
        .any(|c| !(c.is_ascii_alphanumeric() || matches!(c, '/' | '-' | '_' | '.')))
    {
        bail!("guest target {target:?} contains unsupported characters");
    }
    if target.contains("//") {
        bail!("guest target {target:?} contains an empty path component");
    }
    if target.ends_with('/') {
        bail!("guest target {target:?} must not end with a slash");
    }
    for component in Path::new(target).components() {
        match component {
            Component::RootDir | Component::Normal(_) => {}
            _ => bail!("guest target {target:?} contains '.' or '..'"),
        }
    }
    const ALLOWED_ROOTS: &[&str] = &[
        "/root/",
        "/home/",
        "/etc/",
        "/usr/local/",
        "/opt/",
        "/projects/",
    ];
    if !ALLOWED_ROOTS.iter().any(|root| target.starts_with(root)) {
        bail!(
            "guest target {target:?} must stay under /root, /home, /etc, /usr/local, /opt or /projects"
        );
    }
    Ok(())
}

pub(super) fn validate_mode(mode: &str) -> Result<()> {
    if !(3..=4).contains(&mode.len()) || !mode.chars().all(|c| matches!(c, '0'..='7')) {
        bail!("profile mode {mode:?} must be an octal mode such as \"0600\"");
    }
    Ok(())
}

pub(super) fn validate_env(name: &str, value: &str) -> Result<()> {
    if name.is_empty()
        || !name
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        || !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
    {
        bail!("invalid environment variable name {name:?}");
    }
    if value.len() > MAX_ENV_VALUE {
        bail!("environment value for {name} is too long");
    }
    if value.contains(['\0', '\n', '\r']) {
        bail!("environment value for {name} must be a single line without NUL bytes");
    }
    Ok(())
}

pub(super) fn validate_update_command(command: &str) -> Result<()> {
    if command.is_empty() {
        bail!("update command cannot be empty");
    }
    if command.trim() != command {
        bail!("update command must not have leading or trailing whitespace");
    }
    if command.len() > MAX_UPDATE_COMMAND_LEN {
        bail!("update command is too long (max {MAX_UPDATE_COMMAND_LEN} bytes)");
    }
    if command.contains(['\n', '\r']) {
        bail!("update command must be a single line");
    }
    if command.chars().any(|ch| {
        (ch.is_control() && ch != '\t')
            || matches!(ch, '\u{2028}' | '\u{2029}')
            || (ch.is_whitespace() && !matches!(ch, ' ' | '\t'))
    }) {
        bail!("update command contains control characters or Unicode line separators");
    }
    Ok(())
}

#[cfg(test)]
#[allow(clippy::field_reassign_with_default)]
mod tests {
    use super::*;
    use crate::profile::model::{Profile, ProfileFile};
    use hegn_shared::text::shell_quote_always as shell_quote;
    use std::path::PathBuf;

    #[test]
    fn rejects_unsafe_targets_and_packages() {
        let mut profile = Profile::default();
        profile.packages = vec!["git;reboot".into()];
        assert!(profile.validate().is_err());
        profile.packages.clear();
        profile.files = vec![ProfileFile {
            source: PathBuf::from("~/.config/x"),
            target: "/usr/bin/x".into(),
            mode: None,
        }];
        assert!(profile.validate().is_err());
        profile.files[0].target = "/root/.config/x".into();
        assert!(profile.validate().is_ok());
        profile.files[0].source = PathBuf::from("relative");
        assert!(profile.validate().is_err());
        profile.files[0].source = PathBuf::from("/");
        assert!(
            profile.validate().is_err(),
            "the filesystem root is not a profile source"
        );
    }

    #[test]
    fn rejects_unsafe_env_values() {
        let mut profile = Profile::default();
        profile
            .environment
            .insert("OPENAI_API_KEY".into(), "line\nbreak".into());
        assert!(profile.validate().is_err());
        profile.environment.insert("BAD-NAME".into(), "x".into());
        assert!(profile.validate().is_err());
        profile.environment.clear();
        profile
            .environment
            .insert("OPENAI_API_KEY".into(), "sk-'quoted'".into());
        assert!(profile.validate().is_ok());
        assert!(shell_quote("sk-'quoted'").contains(r#"'\''"#));
    }

    #[test]
    fn guest_targets_reject_traversal_relative_and_disallowed_roots() {
        for bad in [
            "",
            "/",
            "root/x",
            "~/.config/x",
            "/root",
            "/root/",
            "/root//x",
            "/root/../etc/passwd",
            "/tmp/x",
            "/usr/bin/x",
            "/etc",
            "/root/x y",
            "/root/x;reboot",
            "/root/x\nYAML",
            "/projectspace/x",
        ] {
            assert!(
                validate_guest_path(bad).is_err(),
                "{bad:?} must be rejected"
            );
        }

        let too_long = format!("/root/{}", "a".repeat(MAX_TARGET_LEN));
        assert!(validate_guest_path(&too_long).is_err());
    }

    #[test]
    fn guest_targets_accept_the_documented_roots() {
        for good in [
            "/root/.config/opencode/opencode.json",
            "/home/user/.config/x",
            "/etc/profile.d/hegn.sh",
            "/usr/local/bin/tool",
            "/opt/vendor/tool",
            "/projects/project",
            "/projects/parser/x",
        ] {
            assert!(
                validate_guest_path(good).is_ok(),
                "{good:?} must be accepted"
            );
        }
    }

    #[test]
    fn modes_must_be_three_or_four_octal_digits() {
        for good in ["000", "600", "0600", "755", "0755", "7777"] {
            assert!(validate_mode(good).is_ok(), "{good:?} must be accepted");
        }
        for bad in ["", "77", "06000", "0899", "abcd", "-600", "0o600"] {
            assert!(validate_mode(bad).is_err(), "{bad:?} must be rejected");
        }
    }

    #[test]
    fn environment_names_and_values_are_strict() {
        for good in ["_", "_A", "A1", "OPENAI_API_KEY", "a_b_c"] {
            assert!(validate_env(good, "value").is_ok(), "{good:?}");
        }
        for bad in ["", "1A", "A-B", "A B", "A.B", "A\nB", "A\u{0}B"] {
            assert!(validate_env(bad, "value").is_err(), "{bad:?}");
        }
        for bad in ["line\nbreak", "carriage\rreturn", "nul\u{0}byte"] {
            assert!(validate_env("OK", bad).is_err(), "{bad:?}");
        }
        assert!(validate_env("OK", &"x".repeat(MAX_ENV_VALUE)).is_ok());
        assert!(validate_env("OK", &"x".repeat(MAX_ENV_VALUE + 1)).is_err());
    }

    #[test]
    fn sources_must_be_absolute_and_free_of_nul_bytes() {
        assert!(validate_source(Path::new("relative")).is_err());
        assert!(validate_source(Path::new("/")).is_err());
        let nul = PathBuf::from("/tmp/profile\u{0}name");
        assert!(validate_source(&nul).is_err());

        let dir = tempfile::tempdir().unwrap();
        let real = dir.path().join("config.toml");
        std::fs::write(&real, b"x").unwrap();
        assert!(validate_source(&real).is_ok());
        assert!(validate_source(&dir.path().join("missing")).is_ok());
    }

    #[test]
    fn update_commands_accept_single_line_commands() {
        assert!(validate_update_command("rustup update stable").is_ok());
        assert!(validate_update_command("npm install -g sv\t# tab is allowed").is_ok());
        assert!(validate_update_command("echo normal space").is_ok());
        let longest = "x".repeat(MAX_UPDATE_COMMAND_LEN);
        assert!(validate_update_command(&longest).is_ok());
    }

    #[test]
    fn update_commands_reject_empty_newlines_controls_and_long_values() {
        for bad in [
            "",
            "   ",
            " leading",
            "trailing ",
            "two\nlines",
            "two\rlines",
            "nul\u{0}byte",
            "bell\u{7}",
            "delete\u{7f}",
            "line\u{2028}separator",
            "paragraph\u{2029}separator",
            "non\u{a0}breaking space",
            "ideographic\u{3000}space",
        ] {
            assert!(
                validate_update_command(bad).is_err(),
                "{bad:?} must be rejected"
            );
        }
        let too_long = "x".repeat(MAX_UPDATE_COMMAND_LEN + 1);
        assert!(validate_update_command(&too_long).is_err());
    }

    #[test]
    fn profiles_validate_update_commands_and_the_count() {
        let mut profile = Profile::default();
        profile.update = vec!["uv self update".into()];
        assert!(profile.validate().is_ok());

        let too_long = "x".repeat(MAX_UPDATE_COMMAND_LEN + 1);
        for bad in ["".to_string(), "multi\nline".to_string(), too_long] {
            profile.update = vec![bad.clone()];
            assert!(profile.validate().is_err(), "{bad:?} must be rejected");
        }

        profile.update = vec!["cmd".into(); super::super::MAX_UPDATE_COMMANDS + 1];
        assert!(profile.validate().is_err());
    }

    #[test]
    fn expand_home_only_touches_a_leading_tilde() {
        let home = dirs::home_dir().unwrap();
        assert_eq!(
            expand_home(Path::new("~/.config/x")),
            home.join(".config/x")
        );
        assert_eq!(expand_home(Path::new("/tmp/x")), PathBuf::from("/tmp/x"));
        assert_eq!(expand_home(Path::new("a/~/b")), PathBuf::from("a/~/b"));
        assert_eq!(expand_home(Path::new("~user/x")), PathBuf::from("~user/x"));
    }
}
