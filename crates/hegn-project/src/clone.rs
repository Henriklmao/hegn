//! Safe `git clone` into the projects root.
//!
//! The clone runs with repository hooks, fsmonitor, LFS smudging and local
//! protocol access disabled, into an unpredictably named private temporary
//! sibling directory that is only renamed into place after git succeeds. The
//! repository is scanned afterwards; nothing from the cloned repository is
//! executed on the host.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, bail};

use hegn_security::{Decision, Inspection, SecurityEngine};

use super::scan::{RepoReport, scan_repo};
use hegn_config::validate::validate_project_name;

/// Everything needed to run one clone. The inspection is kept so the caller can
/// show tirith findings before executing.
#[derive(Clone)]
pub struct ClonePlan {
    pub url: String,
    pub target: PathBuf,
    pub inspection: Inspection,
}

impl std::fmt::Debug for ClonePlan {
    /// Never render credentials, even if a caller logs the plan.
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ClonePlan")
            .field("url", &redact_clone_url(&self.url))
            .field("target", &self.target)
            .field("inspection", &self.inspection)
            .finish()
    }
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
        let (user, host_port) = match authority.rsplit_once('@') {
            Some((user, host_port)) => (Some(user), host_port),
            None => (None, authority),
        };
        if user.is_some_and(|u| u.starts_with('-')) {
            bail!("ssh clone URL user must not start with '-'");
        }
        let host = host_port.split(':').next().unwrap_or_default();
        if host.is_empty() {
            bail!("ssh clone URL has no host");
        }
        if host.starts_with('-') {
            bail!("ssh clone URL host must not start with '-'");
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
    if user.starts_with('-') || host.starts_with('-') {
        bail!("scp clone URL user and host must not start with '-'");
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
/// Tokens are commonly embedded as `https://user:token@host/repo`, but they
/// also travel in a query or fragment (`…/repo?token=…`). The full URL is still
/// handed to git, but every display, error and inspection string uses this
/// redacted form: the userinfo is replaced by `***` and everything from the
/// first `?` or `#` onward by `<delimiter>redacted`, keeping the host and path
/// visible.
pub fn redact_clone_url(url: &str) -> String {
    let (base, secret_tail) = match url.find(['?', '#']) {
        Some(index) => (&url[..index], Some(&url[index..])),
        None => (url, None),
    };
    let base = redact_userinfo(base).unwrap_or_else(|| base.to_string());
    match secret_tail {
        Some(tail) => format!("{base}{}redacted", &tail[..1]),
        None => base,
    }
}

/// Mask a `user:password@` authority, keeping scheme, host and path.
///
/// Returns `None` when there is no userinfo to mask.
fn redact_userinfo(url: &str) -> Option<String> {
    let scheme_end = url.find("://")?;
    let authority_start = scheme_end + 3;
    let rest = &url[authority_start..];
    let authority_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let authority = &rest[..authority_end];
    let at = authority.rfind('@')?;
    Some(format!(
        "{}***@{}{}",
        &url[..authority_start],
        &authority[at + 1..],
        &rest[authority_end..]
    ))
}

/// Build the command string handed to the security engine.
///
/// The engine inspects the *original* URL: a credential must never be able to
/// hide a dangerous URL from inspection. The findings are redacted afterwards,
/// before anything is printed or stored.
fn inspect_command(url: &str, target: &Path) -> String {
    format!("git clone -- {url} {}", target.display())
}

/// Credential strings embedded in a clone URL that must be scrubbed from any
/// text derived from it.
///
/// This covers a `user:token` authority pair, the whole query/fragment tail
/// (it routinely carries `?token=…`) and each `key=value` pair inside that
/// tail, so an error that echoes only the token is still redacted. A bare user
/// name (scp-style `git@host:path`) is not a secret.
fn url_credentials(url: &str) -> Vec<&str> {
    let mut credentials = Vec::new();
    if let Some(userinfo) = userinfo_credentials(url) {
        credentials.push(userinfo);
        if let Some((_, password)) = userinfo.split_once(':')
            && !password.is_empty()
        {
            credentials.push(password);
        }
    }
    let Some(index) = url.find(['?', '#']) else {
        return credentials;
    };
    let tail = &url[index..];
    credentials.push(tail);
    for pair in tail[1..].split('&') {
        if let Some((key, value)) = pair.split_once('=')
            && !key.is_empty()
            && !value.is_empty()
        {
            credentials.push(pair);
        }
    }
    credentials
}

/// Credential userinfo in a URL authority, if any.
///
/// For `http://` and `https://`, any non-empty userinfo (including a bare PAT
/// like `https://ghp_xxx@github.com/org/repo.git`) is treated as a secret.
/// For other schemes (`ssh://`), only a `user:password` pair is secret.
fn userinfo_credentials(url: &str) -> Option<&str> {
    let scheme_end = url.find("://")?;
    let scheme = &url[..scheme_end];
    let rest = &url[scheme_end + 3..];
    let authority_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let authority = &rest[..authority_end];
    let (userinfo, _host) = authority.rsplit_once('@')?;
    if userinfo.is_empty() {
        return None;
    }
    let is_http = scheme.eq_ignore_ascii_case("https") || scheme.eq_ignore_ascii_case("http");
    (is_http || userinfo.contains(':')).then_some(userinfo)
}

fn redact_text(text: &str, url: &str, redacted: &str, credentials: &[&str]) -> String {
    let text = text.replace(url, redacted);
    credentials
        .iter()
        .fold(text, |text, credential| text.replace(credential, "***"))
}

/// Strip credentials from inspection findings before they are shown or stored.
///
/// The engine saw the real URL, so a finding may quote it (or just its
/// userinfo, or just a query token). Every form is replaced with the redacted
/// URL or `***`.
fn redact_inspection(inspection: &mut Inspection, url: &str) {
    let redacted = redact_clone_url(url);
    let credentials = url_credentials(url);
    for finding in &mut inspection.findings {
        finding.title = redact_text(&finding.title, url, &redacted, &credentials);
        finding.description = redact_text(&finding.description, url, &redacted, &credentials);
    }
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

    let mut inspection = engine.inspect(&inspect_command(url, &target), Some(root));
    redact_inspection(&mut inspection, url);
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

    let temp = create_clone_temp_dir(root, &name)?;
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

/// Create the private temporary sibling a clone is written into.
///
/// The name carries an unpredictable suffix and the directory is created with
/// `0700` and `create` semantics, which fail on any pre-existing entry
/// (including a symlink). Another local process therefore cannot pre-create the
/// path, plant a link there, or make the clone write through one.
fn create_clone_temp_dir(root: &Path, name: &str) -> Result<PathBuf> {
    use std::os::unix::fs::DirBuilderExt;

    for _ in 0..16 {
        let candidate = root.join(format!(".clone-{name}-{}", random_suffix()?));
        match fs::DirBuilder::new().mode(0o700).create(&candidate) {
            Ok(()) => return Ok(candidate),
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(err) => {
                return Err(err).with_context(|| {
                    format!(
                        "failed to create a temporary clone directory in {}",
                        root.display()
                    )
                });
            }
        }
    }
    bail!(
        "failed to allocate a temporary clone directory in {}; remove stale .clone-* entries \
         and retry",
        root.display()
    )
}

/// Sixteen hex characters from the kernel CSPRNG.
///
/// A guessable fallback name would let a local process pre-create the directory
/// or plant a symlink in it, so an unavailable CSPRNG is a hard error instead of
/// a weaker name; `create` still refuses any existing path.
fn random_suffix() -> Result<String> {
    let mut bytes = [0u8; 8];
    // Safety: `bytes` is valid for `len` bytes and `getrandom` never writes
    // past the provided length.
    let filled = unsafe { libc::getrandom(bytes.as_mut_ptr().cast(), bytes.len(), 0) };
    random_suffix_from(&bytes, filled)
}

/// Turn a `getrandom` result into a suffix, or fail closed.
fn random_suffix_from(bytes: &[u8], filled: isize) -> Result<String> {
    if filled == bytes.len() as isize {
        return Ok(hex::encode(bytes));
    }
    bail!(
        "cannot create the clone temporary directory securely: the kernel random source is \
         unavailable"
    )
}

fn clone_into(plan: &ClonePlan, temp: &Path, allow_file_protocol: bool) -> Result<()> {
    let mut command = Command::new("git");
    command.args([
        "-c",
        "core.hooksPath=/dev/null",
        "-c",
        "core.fsmonitor=false",
        "-c",
        "core.attributesFile=/dev/null",
        "-c",
        "filter.lfs.smudge=",
        "-c",
        "filter.lfs.process=",
        "-c",
        "filter.lfs.required=false",
        "-c",
        "protocol.allow=never",
        "-c",
        "protocol.https.allow=always",
        "-c",
        "protocol.ssh.allow=always",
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
    let credentials = url_credentials(&plan.url);
    let stderr = redact_text(stderr, &plan.url, &redacted, &credentials);
    bail!("git clone failed: {stderr}{hint}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use hegn_config::SecurityMode;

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
    fn redact_clone_url_hides_query_and_fragment_secrets() {
        assert_eq!(
            redact_clone_url("https://example.com/org/demo.git?token=ghp_abc123"),
            "https://example.com/org/demo.git?redacted"
        );
        assert_eq!(
            redact_clone_url("https://example.com/org/demo.git#access_token=ghp_abc123"),
            "https://example.com/org/demo.git#redacted"
        );
        assert_eq!(
            redact_clone_url("https://user:sup3r-s3cret@example.com/org/demo.git?token=ghp_abc123"),
            "https://***@example.com/org/demo.git?redacted"
        );
        // A URL without credentials is returned unchanged, path and all.
        assert_eq!(
            redact_clone_url("https://example.com/org/demo.git"),
            "https://example.com/org/demo.git"
        );
    }

    #[test]
    fn failed_clone_stderr_is_redacted_in_both_credential_forms() {
        let url = "https://user:sup3r-s3cret@example.com/org/demo.git?token=ghp_abc123";
        let stderr = format!(
            "fatal: could not read from '{}'\nremote: rejected user:sup3r-s3cret and token=ghp_abc123",
            url
        );
        let redacted = redact_text(&stderr, url, &redact_clone_url(url), &url_credentials(url));
        assert!(!redacted.contains("sup3r-s3cret"), "{redacted}");
        assert!(!redacted.contains("ghp_abc123"), "{redacted}");
        assert!(
            redacted.contains("https://***@example.com/org/demo.git?redacted"),
            "{redacted}"
        );
    }

    #[test]
    fn an_unavailable_random_source_fails_the_temp_name_closed() {
        let err = random_suffix_from(&[0u8; 8], -1).unwrap_err().to_string();
        assert!(err.contains("securely"), "{err}");
        assert!(err.contains("random source"), "{err}");
        assert_eq!(
            random_suffix_from(&[0xab; 8], 8).unwrap(),
            "abababababababab"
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

    fn source_repo() -> tempfile::TempDir {
        let source = tempfile::tempdir().unwrap();
        git(source.path(), &["init", "--quiet"]);
        git(source.path(), &["config", "user.email", "test@example.com"]);
        git(source.path(), &["config", "user.name", "Test"]);
        std::fs::write(source.path().join("README.md"), "# demo\n").unwrap();
        git(source.path(), &["add", "."]);
        git(source.path(), &["commit", "--quiet", "-m", "init"]);
        source
    }

    #[test]
    fn clone_disables_hooks_and_lfs_smudge() {
        let source = tempfile::tempdir().unwrap();
        git(source.path(), &["init", "--quiet"]);
        git(source.path(), &["config", "user.email", "test@example.com"]);
        git(source.path(), &["config", "user.name", "Test"]);
        // Keep the source commit from invoking a real git-lfs binary; the clone
        // must still skip the smudge filter configured by .gitattributes.
        // A host-wide `filter.lfs.process` would bypass clean/smudge, so
        // neutralize all three stages to keep the fixture deterministic.
        git(source.path(), &["config", "filter.lfs.clean", "cat"]);
        git(source.path(), &["config", "filter.lfs.smudge", "cat"]);
        git(source.path(), &["config", "filter.lfs.process", ""]);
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

    #[test]
    fn a_pre_created_predictable_temp_directory_cannot_capture_the_clone() {
        let source = source_repo();
        let root = tempfile::tempdir().unwrap();
        // The old naming scheme was `.clone-<name>-<pid>`; a local process could
        // pre-create or symlink it. It must now be neither used nor touched.
        let predictable = root
            .path()
            .join(format!(".clone-demo-{}", std::process::id()));
        std::fs::create_dir(&predictable).unwrap();
        let marker = predictable.join("marker");
        std::fs::write(&marker, "keep me\n").unwrap();

        let plan = ClonePlan {
            url: format!("file://{}", source.path().display()),
            target: root.path().join("demo"),
            inspection: Inspection::allowed(),
        };
        let outcome = execute_clone_with_file_protocol(&plan).unwrap();
        assert_eq!(
            std::fs::read_to_string(outcome.path.join("README.md")).unwrap(),
            "# demo\n"
        );
        assert_eq!(
            std::fs::read_to_string(&marker).unwrap(),
            "keep me\n",
            "the predictable directory must stay untouched"
        );
    }

    #[test]
    fn temporary_clone_directories_are_private_and_not_pid_named() {
        use std::os::unix::fs::PermissionsExt;

        let root = tempfile::tempdir().unwrap();
        let first = create_clone_temp_dir(root.path(), "demo").unwrap();
        let second = create_clone_temp_dir(root.path(), "demo").unwrap();
        assert_ne!(first, second, "every attempt gets a fresh name");
        for path in [&first, &second] {
            let name = path.file_name().unwrap().to_string_lossy().into_owned();
            assert!(name.starts_with(".clone-demo-"), "{name}");
            assert_ne!(name, format!(".clone-demo-{}", std::process::id()));
            assert_eq!(
                std::fs::metadata(path).unwrap().permissions().mode() & 0o777,
                0o700,
                "{name} must be private"
            );
        }
    }

    #[test]
    fn the_security_engine_sees_the_original_url_and_the_report_is_redacted() {
        let root = tempfile::tempdir().unwrap();
        let url = "https://user:sup3r-s3cret@example.com/demo.git";
        let command = inspect_command(url, &root.path().join("demo"));
        assert!(
            command.contains(url),
            "tirith must inspect the unredacted URL: {command}"
        );
        assert!(!command.contains("***"), "{command}");

        // A finding that quotes the URL (or just its credentials) must never
        // carry the secret into the printed report or the stored plan.
        let mut inspection = Inspection {
            decision: Decision::Warn,
            findings: vec![hegn_security::Finding {
                rule: "redaction_test".into(),
                severity: hegn_security::Severity::Medium,
                title: format!("clone {url}"),
                description: "sends user:sup3r-s3cret to the remote".into(),
            }],
            destructive: false,
            suggest_checkpoint: false,
        };
        redact_inspection(&mut inspection, url);
        let printed = format!("{inspection:?}\n{}", inspection.explanation());
        assert!(!printed.contains("sup3r-s3cret"), "{printed}");
        assert!(
            printed.contains("https://***@example.com/demo.git"),
            "{printed}"
        );

        let plan = plan_clone(root.path(), url, "demo", &engine()).unwrap();
        assert!(
            !format!("{:?}", plan.inspection).contains("sup3r-s3cret"),
            "the plan must not persist credentials"
        );
        assert!(
            !format!("{plan:?}").contains("sup3r-s3cret"),
            "logging the plan must not leak credentials"
        );
        assert_eq!(
            redact_clone_url(&plan.url),
            "https://***@example.com/demo.git"
        );
    }
}
