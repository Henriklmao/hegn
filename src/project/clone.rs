//! Safe `git clone` into the projects root.
//!
//! The clone runs with repository hooks, fsmonitor, LFS smudging and local
//! protocol access disabled, into a temporary sibling directory that is only
//! renamed into place after git succeeds. The repository is scanned afterwards;
//! nothing from the cloned repository is executed on the host.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, bail};

use crate::security::{Decision, Inspection, SecurityEngine};

use super::meta::validate_project_name;
use super::scan::{RepoReport, scan_repo};

/// Everything needed to run one clone. The inspection is kept so the caller can
/// show tirith findings before executing.
#[derive(Debug, Clone)]
pub struct ClonePlan {
    pub url: String,
    pub target: PathBuf,
    pub inspection: Inspection,
}

/// A cloned repository plus its security scan.
#[derive(Debug, Clone)]
pub struct CloneOutcome {
    pub path: PathBuf,
    pub report: RepoReport,
}

/// Validate a clone URL before it is handed to git.
///
/// Only HTTPS, `ssh://` and scp-style `user@host:path` URLs are accepted. Local
/// paths, `file://`, plain `http://`, `git://`, leading dashes (option
/// injection), whitespace/control characters and overlong inputs are rejected.
pub fn validate_clone_url(url: &str) -> Result<()> {
    if url.is_empty() {
        bail!("clone URL cannot be empty");
    }
    if url.len() > 2048 {
        bail!("clone URL is too long (maximum 2048 bytes)");
    }
    if url.starts_with('-') {
        bail!("clone URL must not start with '-'");
    }
    if url
        .chars()
        .any(|c| c.is_whitespace() || c.is_control() || c == '\0')
    {
        bail!("clone URL must not contain whitespace or control characters");
    }

    let lower = url.to_ascii_lowercase();
    for prefix in ["file://", "http://", "git://", "ftp://"] {
        if lower.starts_with(prefix) {
            bail!(
                "unsupported clone URL scheme '{}'; use https:// or ssh",
                prefix.trim_end_matches("://")
            );
        }
    }

    if let Some(rest) = url.strip_prefix("https://") {
        let host = rest.split('/').next().unwrap_or_default();
        if host.is_empty() {
            bail!("https clone URL has no host");
        }
        return Ok(());
    }
    if let Some(rest) = url.strip_prefix("ssh://") {
        let authority = rest.split('/').next().unwrap_or_default();
        let host = authority.rsplit('@').next().unwrap_or_default();
        let host = host.split(':').next().unwrap_or_default();
        if host.is_empty() {
            bail!("ssh clone URL has no host");
        }
        if !rest.contains('/') {
            bail!("ssh clone URL has no repository path");
        }
        return Ok(());
    }
    if url.contains("://") {
        bail!("unsupported clone URL scheme; use https:// or ssh");
    }

    // scp-style `user@host:path`.
    let Some((authority, path)) = url.split_once(':') else {
        bail!("clone URL must be https://, ssh:// or user@host:path");
    };
    if path.is_empty() {
        bail!("scp clone URL has no repository path");
    }
    let Some((user, host)) = authority.rsplit_once('@') else {
        bail!("clone URL must be https://, ssh:// or user@host:path");
    };
    if user.is_empty() || host.is_empty() {
        bail!("scp clone URL must contain a user and host");
    }
    if host.contains('/') || host.contains('\\') {
        bail!("scp clone URL has an invalid host");
    }
    if path.starts_with('/') && path.chars().all(|c| c == '/') {
        bail!("scp clone URL has an empty repository path");
    }
    Ok(())
}

/// Derive a safe project name from the last URL segment, dropping `.git`.
pub fn derive_name(url: &str) -> Option<String> {
    let url = url.trim_end_matches('/');
    let segment = url.rsplit(['/', ':']).next()?;
    let segment = segment.strip_suffix(".git").unwrap_or(segment);
    if segment.is_empty() {
        return None;
    }
    validate_project_name(segment).ok().map(str::to_string)
}

/// Strip credentials from a clone URL before it is shown or logged.
///
/// Tokens are commonly embedded as `https://user:token@host/repo`. The full
/// URL is still handed to git, but every display, error and inspection string
/// uses this redacted form.
pub fn redact_clone_url(url: &str) -> String {
    let Some(scheme_end) = url.find("://") else {
        // scp-style URLs only carry a user name, never a secret.
        return url.to_string();
    };
    let authority_start = scheme_end + 3;
    let rest = &url[authority_start..];
    let authority_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let authority = &rest[..authority_end];
    let Some(at) = authority.rfind('@') else {
        return url.to_string();
    };
    let host = &authority[at + 1..];
    format!(
        "{}***@{}{}",
        &url[..authority_start],
        host,
        &rest[authority_end..]
    )
}

/// Build a clone plan after validating the URL, name and security inspection.
///
/// `Decision::Block` is an error. `Decision::Warn` is carried in the plan; the
/// caller must show the findings (or abort in `--strict` mode).
pub fn plan_clone(
    root: &Path,
    url: &str,
    name: &str,
    engine: &SecurityEngine,
) -> Result<ClonePlan> {
    validate_clone_url(url)?;
    let name = validate_project_name(name)?.to_string();
    let target = root.join(&name);
    match fs::symlink_metadata(&target) {
        Ok(_) => bail!("{} already exists", target.display()),
        Err(err) if err.kind() == io::ErrorKind::NotFound => {}
        Err(err) => {
            return Err(err).with_context(|| format!("failed to inspect {}", target.display()));
        }
    }

    let command = format!(
        "git clone -- {} {}",
        redact_clone_url(url),
        target.display()
    );
    let inspection = engine.inspect(&command, Some(root));
    if inspection.decision == Decision::Block {
        bail!(
            "clone blocked by the security policy:\n{}",
            inspection.explanation()
        );
    }
    Ok(ClonePlan {
        url: url.to_string(),
        target,
        inspection,
    })
}

/// Execute a clone into a temporary sibling and rename it into place.
pub fn execute_clone(plan: &ClonePlan) -> Result<CloneOutcome> {
    // Re-validate even though `plan_clone` checks first: `ClonePlan` fields are
    // public and this is the function that actually starts git.
    validate_clone_url(&plan.url)?;
    run_clone(plan, false)
}

#[cfg(test)]
pub(crate) fn execute_clone_with_file_protocol(plan: &ClonePlan) -> Result<CloneOutcome> {
    run_clone(plan, true)
}

fn run_clone(plan: &ClonePlan, allow_file_protocol: bool) -> Result<CloneOutcome> {
    let root = plan
        .target
        .parent()
        .with_context(|| format!("clone target {} has no parent", plan.target.display()))?;
    let name = plan
        .target
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .context("clone target has no name")?;
    fs::create_dir_all(root).with_context(|| format!("failed to create {}", root.display()))?;

    match fs::symlink_metadata(&plan.target) {
        Ok(_) => bail!("{} already exists", plan.target.display()),
        Err(err) if err.kind() == io::ErrorKind::NotFound => {}
        Err(err) => {
            return Err(err)
                .with_context(|| format!("failed to inspect {}", plan.target.display()));
        }
    }

    let temp = root.join(format!(".clone-{name}-{}", std::process::id()));
    match fs::symlink_metadata(&temp) {
        Ok(_) => bail!(
            "temporary clone directory {} already exists; remove it and retry",
            temp.display()
        ),
        Err(err) if err.kind() == io::ErrorKind::NotFound => {}
        Err(err) => {
            return Err(err).with_context(|| format!("failed to inspect {}", temp.display()));
        }
    }

    let result = clone_into(plan, &temp, allow_file_protocol).and_then(|()| {
        fs::rename(&temp, &plan.target).with_context(|| {
            format!(
                "failed to move cloned repository into {}",
                plan.target.display()
            )
        })
    });
    if let Err(err) = result {
        let _ = fs::remove_dir_all(&temp);
        return Err(err);
    }

    let report = scan_repo(&plan.target);
    Ok(CloneOutcome {
        path: plan.target.clone(),
        report,
    })
}

fn clone_into(plan: &ClonePlan, temp: &Path, allow_file_protocol: bool) -> Result<()> {
    let mut command = Command::new("git");
    command.args([
        "-c",
        "core.hooksPath=/dev/null",
        "-c",
        "core.fsmonitor=false",
        "-c",
        "filter.lfs.smudge=",
        "-c",
        "filter.lfs.process=",
        "-c",
        "filter.lfs.required=false",
        "-c",
        "protocol.file.allow=never",
    ]);
    if allow_file_protocol {
        command.args(["-c", "protocol.file.allow=always"]);
    }
    command.args(["clone", "--no-recurse-submodules", "--"]);
    command.arg(&plan.url);
    command.arg(temp);
    command
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_LFS_SKIP_SMUDGE", "1")
        .env("GIT_OPTIONAL_LOCKS", "0");

    let output = command.output().context("failed to run git clone")?;
    if output.status.success() {
        return Ok(());
    }
    let stderr = String::from_utf8_lossy(&output.stderr);
    let stderr = stderr.trim();
    let hint = if stderr.contains("Authentication failed")
        || stderr.contains("Permission denied (publickey)")
        || stderr.contains("could not read Username")
        || stderr.contains("Could not read from remote repository")
    {
        "\nno key or SSH agent for the remote host was available (check ~/.ssh/config and ssh-agent)"
    } else {
        ""
    };
    let redacted = redact_clone_url(&plan.url);
    let stderr = if redacted != plan.url {
        stderr.replace(&plan.url, &redacted)
    } else {
        stderr.to_string()
    };
    bail!("git clone failed: {stderr}{hint}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::SecurityMode;

    fn engine() -> SecurityEngine {
        SecurityEngine::new(SecurityMode::Enforce)
    }

    #[test]
    fn accepts_https_ssh_and_scp_urls() {
        for url in [
            "https://github.com/example/demo.git",
            "https://example.com/org/repo",
            "ssh://git@github.com/example/demo.git",
            "ssh://git@example.com:2222/org/demo.git",
            "git@github.com:example/demo.git",
            "user@host:path/to/repo",
        ] {
            validate_clone_url(url).unwrap_or_else(|err| panic!("{url}: {err}"));
        }
    }

    #[test]
    fn rejects_unsafe_or_unsupported_urls() {
        for url in [
            "",
            "-x",
            " file:///tmp/demo",
            "file:///tmp/demo",
            "http://example.com/demo.git",
            "git://example.com/demo.git",
            "/tmp/demo",
            "../demo",
            "https://exa mple.com/demo",
            "https://example.com/demo\nsecond",
            "https://",
            "ssh://host",
            "example.com:demo",
        ] {
            assert!(validate_clone_url(url).is_err(), "{url:?} must be refused");
        }
        assert!(validate_clone_url(&format!("https://example.com/{}", "a".repeat(2050))).is_err());
    }

    #[test]
    fn redact_clone_url_hides_credentials_but_keeps_host_and_path() {
        assert_eq!(
            redact_clone_url("https://user:token@example.com/org/demo.git"),
            "https://***@example.com/org/demo.git"
        );
        assert_eq!(
            redact_clone_url("ssh://git@example.com:2222/org/demo.git"),
            "ssh://***@example.com:2222/org/demo.git"
        );
        assert_eq!(
            redact_clone_url("https://example.com/org/demo.git"),
            "https://example.com/org/demo.git"
        );
        assert_eq!(
            redact_clone_url("git@example.com:org/demo.git"),
            "git@example.com:org/demo.git"
        );
    }

    #[test]
    fn derive_name_drops_git_and_trailing_slashes() {
        assert_eq!(
            derive_name("https://github.com/example/demo.git").as_deref(),
            Some("demo")
        );
        assert_eq!(
            derive_name("https://github.com/example/demo/").as_deref(),
            Some("demo")
        );
        assert_eq!(
            derive_name("git@github.com:example/demo.git").as_deref(),
            Some("demo")
        );
        assert_eq!(derive_name("https://github.com/example/.hidden"), None);
        assert_eq!(
            derive_name("https://github.com/example/").as_deref(),
            Some("example")
        );
        assert_eq!(
            derive_name("https://github.com/"),
            Some("github.com".into())
        );
    }

    #[test]
    fn plan_rejects_blocked_urls_and_carries_warn_inspections() {
        let root = tempfile::tempdir().unwrap();
        // Cyrillic look-alikes make tirith block the command.
        let blocked = "https://іnstall.example-clі.dev/demo";
        let err = plan_clone(root.path(), blocked, "demo", &engine())
            .unwrap_err()
            .to_string();
        assert!(err.contains("blocked"), "{err}");

        let plan = plan_clone(
            root.path(),
            "https://example.com/demo.git",
            "demo",
            &engine(),
        )
        .unwrap();
        assert_eq!(plan.target, root.path().join("demo"));
        assert_eq!(plan.inspection.decision, Decision::Allow);
    }

    #[test]
    fn plan_refuses_existing_targets_and_invalid_names() {
        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(root.path().join("demo")).unwrap();
        let err = plan_clone(
            root.path(),
            "https://example.com/demo.git",
            "demo",
            &engine(),
        )
        .unwrap_err()
        .to_string();
        assert!(err.contains("already exists"), "{err}");
        assert!(
            plan_clone(
                root.path(),
                "https://example.com/demo.git",
                "../escape",
                &engine()
            )
            .is_err()
        );
    }

    fn git(dir: &Path, args: &[&str]) -> String {
        let output = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).trim().to_string()
    }

    #[test]
    fn clone_disables_hooks_and_lfs_smudge() {
        let source = tempfile::tempdir().unwrap();
        git(source.path(), &["init", "--quiet"]);
        git(source.path(), &["config", "user.email", "test@example.com"]);
        git(source.path(), &["config", "user.name", "Test"]);
        // Keep the source commit from invoking a real git-lfs binary; the clone
        // must still skip the smudge filter configured by .gitattributes.
        git(source.path(), &["config", "filter.lfs.clean", "cat"]);
        git(source.path(), &["config", "filter.lfs.smudge", "cat"]);
        git(source.path(), &["config", "filter.lfs.required", "false"]);
        std::fs::write(source.path().join("README.md"), "# demo\n").unwrap();
        std::fs::write(source.path().join(".gitattributes"), "*.bin filter=lfs\n").unwrap();
        std::fs::write(source.path().join("payload.bin"), "plain bytes\n").unwrap();
        git(source.path(), &["add", "."]);
        git(source.path(), &["commit", "--quiet", "-m", "init"]);

        let marker = source.path().join("hook-ran");
        let hook = source.path().join(".git/hooks/post-checkout");
        std::fs::write(&hook, format!("#!/bin/sh\ntouch '{}'\n", marker.display())).unwrap();
        use std::os::unix::fs::PermissionsExt;
        let mut permissions = std::fs::metadata(&hook).unwrap().permissions();
        permissions.set_mode(0o755);
        std::fs::set_permissions(&hook, permissions).unwrap();

        let root = tempfile::tempdir().unwrap();
        let url = format!("file://{}", source.path().display());
        let plan = ClonePlan {
            url,
            target: root.path().join("demo"),
            inspection: Inspection::allowed(),
        };
        let outcome = execute_clone_with_file_protocol(&plan).unwrap();
        assert!(outcome.path.join(".git").is_dir());
        assert!(!marker.exists(), "clone hooks must not run");
        assert_eq!(
            std::fs::read_to_string(outcome.path.join("payload.bin")).unwrap(),
            "plain bytes\n",
            "LFS smudging must stay disabled"
        );
        assert!(
            !outcome
                .report
                .findings
                .iter()
                .any(|finding| finding.rule == "git_hook"),
            "source hooks are not copied into the clone"
        );
    }

    #[test]
    fn public_execute_refuses_local_and_file_urls() {
        let root = tempfile::tempdir().unwrap();
        for url in [
            format!("file://{}/demo", root.path().display()),
            format!("{}/demo", root.path().display()),
        ] {
            let plan = ClonePlan {
                url,
                target: root.path().join("demo"),
                inspection: Inspection::allowed(),
            };
            let err = execute_clone(&plan).unwrap_err().to_string();
            assert!(
                err.contains("unsupported") || err.contains("clone URL"),
                "{err}"
            );
            assert!(!plan.target.exists());
        }
    }

    #[test]
    fn failed_clone_cleans_the_temporary_directory() {
        let root = tempfile::tempdir().unwrap();
        let plan = ClonePlan {
            url: format!("file://{}/missing-repo", root.path().display()),
            target: root.path().join("demo"),
            inspection: Inspection::allowed(),
        };
        assert!(execute_clone_with_file_protocol(&plan).is_err());
        let leftovers: Vec<_> = std::fs::read_dir(root.path())
            .unwrap()
            .filter_map(Result::ok)
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .collect();
        assert!(leftovers.is_empty(), "leftovers: {leftovers:?}");
        assert!(!plan.target.exists());
    }
}
