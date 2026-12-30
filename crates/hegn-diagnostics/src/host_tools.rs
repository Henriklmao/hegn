//! Read-only host tool version and package update inspection.
//!
//! Every probe is strictly local and unprivileged: tool versions come from
//! `<binary> --version`, package ownership from the detected distribution
//! package manager, and available updates only from that manager's local
//! upgrade listing. Nothing here syncs metadata, contacts the network or
//! installs packages.

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result};
use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};

use hegn_config::Config;

/// Current on-disk cache schema version.
pub const REPORT_VERSION: u32 = 1;

const CACHE_FILE: &str = "host-tools.json";
const MAX_CACHE_BYTES: u64 = 256 * 1024;

/// Distribution package manager used for ownership and upgrade queries.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PackageManager {
    Pacman,
    Apt,
    Dnf,
}

impl PackageManager {
    /// Stable lowercase display name.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Pacman => "pacman",
            Self::Apt => "apt",
            Self::Dnf => "dnf",
        }
    }
}

impl fmt::Display for PackageManager {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.label())
    }
}

/// Installed and available versions of one host tool.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct HostToolStatus {
    pub name: String,
    /// Version reported by `<binary> --version`, if it ran successfully.
    pub installed: Option<String>,
    /// Version offered by the local package manager upgrade list.
    pub available: Option<String>,
    /// Package that owns the binary, if the package manager reported one.
    pub package: Option<String>,
    /// Package manager that provided the package owner and upgrade list.
    pub manager: Option<PackageManager>,
}

/// Cached result of one host tool inspection.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct HostToolsReport {
    pub version: u32,
    pub checked_at: DateTime<Utc>,
    pub package_manager: Option<PackageManager>,
    pub tools: Vec<HostToolStatus>,
}

impl Default for HostToolsReport {
    fn default() -> Self {
        Self {
            version: REPORT_VERSION,
            checked_at: DateTime::<Utc>::UNIX_EPOCH,
            package_manager: None,
            tools: Vec::new(),
        }
    }
}

/// Location of the cached host tool report.
#[must_use]
pub fn cache_path(config: &Config) -> PathBuf {
    config.state_dir.join(CACHE_FILE)
}

/// Load the cached report, treating missing, corrupt, oversized or symlinked
/// files as absent.
#[must_use]
pub fn load_cached(config: &Config) -> Option<HostToolsReport> {
    let path = cache_path(config);
    let raw = hegn_shared::fs::read_regular_bounded(&path, MAX_CACHE_BYTES).ok()?;
    let text = std::str::from_utf8(&raw).ok()?;
    let report: HostToolsReport = serde_json::from_str(text).ok()?;
    (report.version == REPORT_VERSION).then_some(report)
}

/// Atomically write the report as a private `0600` file.
///
/// The write goes to a `O_NOFOLLOW` temporary file and is renamed into place,
/// so a symlink at the cache path cannot redirect it.
pub fn save_cache(config: &Config, report: &HostToolsReport) -> Result<()> {
    let path = cache_path(config);
    if let Some(parent) = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    {
        hegn_shared::fs::create_private_dir_if_missing(parent)
            .with_context(|| format!("failed to create {}", parent.display()))?;
    }
    let mut payload = serde_json::to_vec_pretty(report)?;
    payload.push(b'\n');
    hegn_shared::fs::write_private_atomic(&path, payload)
        .with_context(|| format!("failed to write {}", path.display()))
}

/// Inspect local host tools without failing or panicking.
///
/// Missing tools or package managers are recorded as `None`.
#[must_use]
pub fn collect(config: &Config) -> HostToolsReport {
    let manager = detect_package_manager(command_in_path);
    let upgrades = match manager {
        Some(manager) => read_upgrades(manager),
        None => Vec::new(),
    };
    let mut available_by_package = HashMap::new();
    for (package, version) in upgrades {
        available_by_package
            .entry(normalize_package_name(&package).to_string())
            .or_insert(version);
    }

    let candidates = [
        ("cloud-hypervisor", config.resolved_cloud_hypervisor()),
        ("virtiofsd", config.resolved_virtiofsd()),
        ("hegn", hegn_shared::process::current_exe().ok()),
    ];
    let tools = candidates
        .into_iter()
        .map(|(name, path)| collect_tool(name, path.as_deref(), manager, &available_by_package))
        .collect();

    HostToolsReport {
        version: REPORT_VERSION,
        checked_at: Utc::now(),
        package_manager: manager,
        tools,
    }
}

/// Collect and cache the host tool report.
pub fn refresh(config: &Config) -> Result<HostToolsReport> {
    let report = collect(config);
    save_cache(config, &report)?;
    Ok(report)
}

/// Whether the report is no older than `max_age_hours`.
#[must_use]
pub fn is_fresh(report: &HostToolsReport, max_age_hours: i64) -> bool {
    if max_age_hours <= 0 {
        return false;
    }
    let max_age_seconds = max_age_hours.saturating_mul(3600);
    let age = Utc::now().signed_duration_since(report.checked_at);
    age >= Duration::zero() && age.num_seconds() <= max_age_seconds
}

/// Detect the local package manager using a command-presence predicate.
pub fn detect_package_manager(has_command: impl Fn(&str) -> bool) -> Option<PackageManager> {
    if has_command("pacman") {
        Some(PackageManager::Pacman)
    } else if has_command("dpkg-query") || has_command("apt-get") {
        Some(PackageManager::Apt)
    } else if has_command("dnf") || has_command("rpm") {
        Some(PackageManager::Dnf)
    } else {
        None
    }
}

fn command_in_path(name: &str) -> bool {
    std::env::var_os("PATH").is_some_and(|paths| {
        std::env::split_paths(&paths)
            .any(|dir| std::fs::metadata(dir.join(name)).is_ok_and(|meta| meta.is_file()))
    })
}

fn collect_tool(
    name: &str,
    path: Option<&Path>,
    manager: Option<PackageManager>,
    available_by_package: &HashMap<String, String>,
) -> HostToolStatus {
    let Some(path) = path else {
        return HostToolStatus {
            name: name.to_string(),
            manager,
            ..HostToolStatus::default()
        };
    };
    let installed = tool_version(path);
    let package = manager.and_then(|manager| package_owner(manager, path));
    let available = package
        .as_deref()
        .and_then(|package| available_by_package.get(normalize_package_name(package)))
        .cloned();
    HostToolStatus {
        name: name.to_string(),
        installed,
        available,
        package,
        manager,
    }
}

fn tool_version(path: &Path) -> Option<String> {
    let output = Command::new(path).arg("--version").output().ok()?;
    if !output.status.success() {
        return None;
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    parse_version_output(&stdout).or_else(|| {
        let stderr = String::from_utf8_lossy(&output.stderr);
        parse_version_output(&stderr)
    })
}

fn package_owner_args(
    manager: PackageManager,
    path: &Path,
) -> (&'static str, Vec<std::ffi::OsString>) {
    let (program, flag) = match manager {
        PackageManager::Pacman => ("pacman", "-Qo"),
        PackageManager::Apt => ("dpkg", "-S"),
        PackageManager::Dnf => ("rpm", "-qf"),
    };
    (
        program,
        vec![
            std::ffi::OsString::from(flag),
            std::ffi::OsString::from("--"),
            path.as_os_str().to_os_string(),
        ],
    )
}

fn package_owner(manager: PackageManager, path: &Path) -> Option<String> {
    let (program, args) = package_owner_args(manager, path);
    let output = Command::new(program)
        .args(&args)
        .env("LC_ALL", "C")
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    match manager {
        PackageManager::Pacman => parse_pacman_qo(&stdout).map(|(package, _)| package),
        PackageManager::Apt => parse_apt_owner(&stdout),
        PackageManager::Dnf => parse_rpm_owner(&stdout),
    }
}

fn read_upgrades(manager: PackageManager) -> Vec<(String, String)> {
    match manager {
        PackageManager::Pacman => {
            let Ok(output) = Command::new("pacman")
                .arg("-Qu")
                .env("LC_ALL", "C")
                .output()
            else {
                return Vec::new();
            };
            if !output.status.success() {
                return Vec::new();
            }
            parse_pacman_upgrades(&String::from_utf8_lossy(&output.stdout))
        }
        PackageManager::Apt => read_apt_upgrades(),
        PackageManager::Dnf => {
            let Ok(output) = Command::new("dnf")
                .args(["check-update", "-q", "--cacheonly"])
                .env("LC_ALL", "C")
                .output()
            else {
                return Vec::new();
            };
            match output.status.code() {
                Some(100) => parse_dnf_upgrades(&String::from_utf8_lossy(&output.stdout)),
                _ => Vec::new(),
            }
        }
    }
}

fn read_apt_upgrades() -> Vec<(String, String)> {
    let simulated = Command::new("apt-get")
        .args(["-s", "-o", "Debug::NoLocking=true", "upgrade"])
        .env("LC_ALL", "C")
        .output();
    if let Ok(output) = simulated
        && output.status.success()
    {
        return parse_apt_upgrades(&String::from_utf8_lossy(&output.stdout));
    }
    let Ok(output) = Command::new("apt")
        .args(["list", "--upgradable"])
        .env("LC_ALL", "C")
        .output()
    else {
        return Vec::new();
    };
    if !output.status.success() {
        return Vec::new();
    }
    parse_apt_upgrades(&String::from_utf8_lossy(&output.stdout))
}

fn normalize_package_name(name: &str) -> &str {
    name.trim().split(':').next().unwrap_or(name)
}

/// Parse `pacman -Qo` output into `(package, version)`.
#[must_use]
pub fn parse_pacman_qo(output: &str) -> Option<(String, String)> {
    const OWNED_BY: &str = " is owned by ";
    for line in output.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        if let Some((_, rest)) = line.split_once(OWNED_BY) {
            let mut parts = rest.split_whitespace();
            let (Some(package), Some(version)) = (parts.next(), parts.next()) else {
                continue;
            };
            if parts.next().is_some() {
                continue;
            }
            return Some((package.to_string(), version.to_string()));
        }
    }
    for line in output.lines() {
        let line = line.trim();
        if line.is_empty()
            || line.starts_with("error:")
            || line.starts_with("warning:")
            || line.contains("no package owns")
        {
            continue;
        }
        let mut parts = line.split_whitespace();
        let (Some(package), Some(version)) = (parts.next(), parts.next()) else {
            continue;
        };
        if parts.next().is_some() {
            continue;
        }
        if !version.chars().next().is_some_and(|c| c.is_ascii_digit()) {
            continue;
        }
        return Some((package.to_string(), version.to_string()));
    }
    None
}

/// Parse `dpkg -S` output into the owning package name.
#[must_use]
pub fn parse_apt_owner(output: &str) -> Option<String> {
    for line in output.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let Some((owner, path)) = line.split_once(": ") else {
            continue;
        };
        if !path.trim_start().starts_with('/') {
            continue;
        }
        let package = owner.split(':').next().unwrap_or(owner).trim();
        if package.is_empty() || package.contains(char::is_whitespace) {
            continue;
        }
        return Some(package.to_string());
    }
    None
}

/// Parse `rpm -qf` output (`name-version-release.arch`) into the package name.
#[must_use]
pub fn parse_rpm_owner(output: &str) -> Option<String> {
    for line in output.lines() {
        let line = line.trim();
        if line.is_empty() || line.contains(char::is_whitespace) {
            continue;
        }
        let without_arch = match line.rsplit_once('.') {
            Some((rest, arch))
                if !arch.is_empty()
                    && arch
                        .chars()
                        .all(|character| character.is_ascii_alphanumeric() || character == '_') =>
            {
                rest
            }
            _ => line,
        };
        let Some((rest, release)) = without_arch.rsplit_once('-') else {
            continue;
        };
        if release.is_empty() {
            continue;
        }
        let Some((package, version)) = rest.rsplit_once('-') else {
            continue;
        };
        if package.is_empty() || version.is_empty() {
            continue;
        }
        return Some(package.to_string());
    }
    None
}

/// Parse `pacman -Qu` output into `(name, new_version)`.
#[must_use]
pub fn parse_pacman_upgrades(output: &str) -> Vec<(String, String)> {
    let mut upgrades = Vec::new();
    let mut seen = HashSet::new();
    for line in output.lines() {
        let line = line.trim();
        if line.is_empty() || line.contains("[ignored]") {
            continue;
        }
        let Some((left, new)) = line.split_once(" -> ") else {
            continue;
        };
        let new = new.trim();
        let mut parts = left.split_whitespace();
        let (Some(name), Some(_old)) = (parts.next(), parts.next()) else {
            continue;
        };
        if parts.next().is_some() || new.is_empty() || new.contains(char::is_whitespace) {
            continue;
        }
        if seen.insert(name.to_string()) {
            upgrades.push((name.to_string(), new.to_string()));
        }
    }
    upgrades
}

/// Parse `apt-get -s upgrade` and `apt list --upgradable` output into
/// `(name, new_version)` with architecture suffixes stripped.
#[must_use]
pub fn parse_apt_upgrades(output: &str) -> Vec<(String, String)> {
    let mut upgrades = Vec::new();
    let mut seen = HashSet::new();
    for line in output.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let parsed = match line.strip_prefix("Inst ") {
            Some(rest) => parse_apt_inst_line(rest),
            None => parse_apt_list_line(line),
        };
        let Some((name, version)) = parsed else {
            continue;
        };
        let normalized = normalize_package_name(&name).to_string();
        if !normalized.is_empty() && seen.insert(normalized.clone()) {
            upgrades.push((normalized, version));
        }
    }
    upgrades
}

fn parse_apt_inst_line(rest: &str) -> Option<(String, String)> {
    let package = rest.split_whitespace().next()?;
    let open_old = rest.find('[')?;
    let close_old = rest[open_old + 1..].find(']')? + open_old + 1;
    let after_old = &rest[close_old + 1..];
    let open_new = after_old.find('(')?;
    let close_new = after_old[open_new + 1..].find(')')? + open_new + 1;
    let version = after_old[open_new + 1..close_new]
        .split_whitespace()
        .next()?;
    if package.is_empty() || version.is_empty() {
        return None;
    }
    Some((package.to_string(), version.to_string()))
}

fn parse_apt_list_line(line: &str) -> Option<(String, String)> {
    if !line.contains("upgradable from:") {
        return None;
    }
    let (package, rest) = line.split_once('/')?;
    let package = package.trim();
    if package.is_empty() || package.contains(char::is_whitespace) {
        return None;
    }
    let mut parts = rest.split_whitespace();
    let _suite = parts.next()?;
    let version = parts.next()?;
    let _arch = parts.next()?;
    if !version.chars().any(|character| character.is_ascii_digit()) {
        return None;
    }
    Some((package.to_string(), version.to_string()))
}

/// Parse `dnf check-update -q --cacheonly` output into `(name, new_version)`
/// with architecture suffixes stripped.
#[must_use]
pub fn parse_dnf_upgrades(output: &str) -> Vec<(String, String)> {
    let mut upgrades = Vec::new();
    let mut seen = HashSet::new();
    for raw in output.lines() {
        if raw.starts_with(char::is_whitespace) {
            continue;
        }
        let line = raw.trim();
        if line.is_empty() {
            continue;
        }
        let mut parts = line.split_whitespace();
        let (Some(spec), Some(version), Some(_repo)) = (parts.next(), parts.next(), parts.next())
        else {
            continue;
        };
        let Some((name, arch)) = spec.rsplit_once('.') else {
            continue;
        };
        if name.is_empty()
            || arch.is_empty()
            || !arch
                .chars()
                .all(|character| character.is_ascii_alphanumeric() || character == '_')
        {
            continue;
        }
        if !version
            .chars()
            .next()
            .is_some_and(|character| character.is_ascii_digit())
        {
            continue;
        }
        if seen.insert(name.to_string()) {
            upgrades.push((name.to_string(), version.to_string()));
        }
    }
    upgrades
}

/// Extract the first version token (digits and dots) from version output.
///
/// A leading `v` is stripped so all tools report versions consistently.
#[must_use]
pub fn parse_version_output(output: &str) -> Option<String> {
    for line in output.lines() {
        let bytes = line.as_bytes();
        let mut index = 0;
        while index < bytes.len() {
            let (numeric_start, token_start) = if bytes[index] == b'v' || bytes[index] == b'V' {
                if index + 1 >= bytes.len() || !bytes[index + 1].is_ascii_digit() {
                    index += 1;
                    continue;
                }
                if index > 0 && is_version_word_byte(bytes[index - 1]) {
                    index += 1;
                    continue;
                }
                (index + 1, index)
            } else if bytes[index].is_ascii_digit() {
                if index > 0 && is_version_word_byte(bytes[index - 1]) {
                    index += 1;
                    continue;
                }
                (index, index)
            } else {
                index += 1;
                continue;
            };

            let mut end = numeric_start;
            while end < bytes.len() && (bytes[end].is_ascii_digit() || bytes[end] == b'.') {
                end += 1;
            }
            if end < bytes.len() && is_version_word_byte(bytes[end]) {
                index = end;
                continue;
            }
            let mut token = &line[numeric_start..end];
            while token.ends_with('.') {
                token = &token[..token.len() - 1];
            }
            if token.contains('.') {
                return Some(token.to_string());
            }
            index = end.max(token_start + 1);
        }
    }
    None
}

fn is_version_word_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'.'
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn isolated_config(dir: &Path) -> Config {
        Config {
            state_dir: dir.join("state"),
            ..Config::default()
        }
    }

    #[test]
    fn package_owner_passes_a_double_dash_before_the_path() {
        let path = Path::new("-weird/path");
        for manager in [
            PackageManager::Pacman,
            PackageManager::Apt,
            PackageManager::Dnf,
        ] {
            let (_, args) = package_owner_args(manager, path);
            assert_eq!(args.len(), 3);
            assert_eq!(args[1], std::ffi::OsString::from("--"));
            assert_eq!(args[2], path.as_os_str());
        }
    }

    #[test]
    fn pacman_qo_parses_owned_and_plain_output() {
        assert_eq!(
            parse_pacman_qo("/usr/bin/cloud-hypervisor is owned by cloud-hypervisor 48.0.0-1\n"),
            Some(("cloud-hypervisor".into(), "48.0.0-1".into()))
        );
        assert_eq!(
            parse_pacman_qo("virtiofsd 1.13.0-1\n"),
            Some(("virtiofsd".into(), "1.13.0-1".into()))
        );
        assert_eq!(
            parse_pacman_qo("warning: x\nerror: No package owns /usr/bin/foo\n"),
            None
        );
    }

    #[test]
    fn apt_owner_parses_arch_and_plain_output() {
        assert_eq!(
            parse_apt_owner("libc6:amd64: /usr/lib/x86_64-linux-gnu/libc.so.6\n"),
            Some("libc6".into())
        );
        assert_eq!(
            parse_apt_owner("virtiofsd: /usr/libexec/virtiofsd\n"),
            Some("virtiofsd".into())
        );
        assert_eq!(
            parse_apt_owner("dpkg-query: no path found matching pattern /missing\n"),
            None
        );
    }

    #[test]
    fn rpm_owner_parses_nevra() {
        assert_eq!(
            parse_rpm_owner("cloud-hypervisor-48.0-1.fc41.x86_64\n"),
            Some("cloud-hypervisor".into())
        );
        assert_eq!(parse_rpm_owner("pkg-1.0-1.arch\n"), Some("pkg".into()));
        assert_eq!(
            parse_rpm_owner("file /missing is not owned by any package\n"),
            None
        );
    }

    #[test]
    fn pacman_upgrades_skip_ignored_lines() {
        let output = "curl 8.7.0-1 -> 8.7.1-1\n[ignored] linux 6.9.1-1 -> 6.9.2-1\nhegn 0.1.0-1 -> 0.2.0-1\n";
        assert_eq!(
            parse_pacman_upgrades(output),
            vec![
                ("curl".into(), "8.7.1-1".into()),
                ("hegn".into(), "0.2.0-1".into()),
            ]
        );
    }

    #[test]
    fn apt_upgrades_parse_simulation_and_listing() {
        let simulated = "\
Reading package lists...
The following packages will be upgraded:
  curl libc6
Inst curl [8.5.0-2ubuntu10.5] (8.5.0-2ubuntu10.6 Ubuntu:24.04/noble-updates [amd64])
Inst libc6:amd64 [2.39-0ubuntu8.3] (2.39-0ubuntu8.4 Ubuntu:24.04/noble-updates [amd64])
Conf curl (8.5.0-2ubuntu10.6 Ubuntu:24.04/noble-updates [amd64])
";
        assert_eq!(
            parse_apt_upgrades(simulated),
            vec![
                ("curl".into(), "8.5.0-2ubuntu10.6".into()),
                ("libc6".into(), "2.39-0ubuntu8.4".into()),
            ]
        );

        let listing = "\
Listing...
curl/noble-updates 8.5.0-2ubuntu10.6 amd64 [upgradable from: 8.5.0-2ubuntu10.5]
libc6:amd64/noble-updates 2.39-0ubuntu8.4 amd64 [upgradable from: 2.39-0ubuntu8.3]
";
        assert_eq!(
            parse_apt_upgrades(listing),
            vec![
                ("curl".into(), "8.5.0-2ubuntu10.6".into()),
                ("libc6".into(), "2.39-0ubuntu8.4".into()),
            ]
        );

        // Duplicate entries across formats keep the first version per package.
        let mixed =
            "Inst curl [1.0] (2.0 suite [amd64])\ncurl/suite 3.0 amd64 [upgradable from: 2.0]\n";
        assert_eq!(
            parse_apt_upgrades(mixed),
            vec![("curl".into(), "2.0".into())]
        );
    }

    #[test]
    fn dnf_upgrades_ignore_headers_metadata_and_blank_lines() {
        let output = "\
Last metadata expiration check: 0:12:34 ago on Tue Dec 29 2026.

Obsoleting Packages
  oldpkg.x86_64 1.0-1 repo
curl.x86_64                  8.7.1-1.fc41            updates
kernel.x86_64                6.12.1-200.fc41         updates
";
        assert_eq!(
            parse_dnf_upgrades(output),
            vec![
                ("curl".into(), "8.7.1-1.fc41".into()),
                ("kernel".into(), "6.12.1-200.fc41".into()),
            ]
        );
    }

    #[test]
    fn version_output_extracts_first_version_token() {
        assert_eq!(
            parse_version_output("cloud-hypervisor v48.0.0\n"),
            Some("48.0.0".into())
        );
        assert_eq!(
            parse_version_output("virtiofsd 1.13.0\n"),
            Some("1.13.0".into())
        );
        assert_eq!(
            parse_version_output("some header\nhegn v0.1.2\n"),
            Some("0.1.2".into())
        );
        assert_eq!(
            parse_version_output("cloud-hypervisor 48.0.0\n"),
            Some("48.0.0".into())
        );
        assert_eq!(parse_version_output("no version here\n"), None);
        assert_eq!(
            parse_version_output("rev1.2 build 7.8\n"),
            Some("7.8".into())
        );
    }

    #[test]
    fn detect_package_manager_prefers_pacman_then_apt_then_dnf() {
        assert_eq!(
            detect_package_manager(|name| matches!(name, "pacman" | "apt-get")),
            Some(PackageManager::Pacman)
        );
        assert_eq!(
            detect_package_manager(|name| matches!(name, "dpkg-query" | "dnf")),
            Some(PackageManager::Apt)
        );
        assert_eq!(
            detect_package_manager(|name| matches!(name, "rpm")),
            Some(PackageManager::Dnf)
        );
        assert_eq!(detect_package_manager(|_| false), None);
        assert_eq!(PackageManager::Apt.to_string(), "apt");
    }

    #[test]
    fn cache_roundtrip_is_private_and_atomic() {
        let dir = tempfile::tempdir().unwrap();
        let config = isolated_config(dir.path());
        assert_eq!(
            cache_path(&config),
            config.state_dir.join("host-tools.json")
        );
        assert!(load_cached(&config).is_none());

        let report = HostToolsReport {
            version: REPORT_VERSION,
            checked_at: Utc::now(),
            package_manager: Some(PackageManager::Pacman),
            tools: vec![HostToolStatus {
                name: "hegn".into(),
                installed: Some("0.1.0".into()),
                available: Some("0.2.0".into()),
                package: Some("hegn".into()),
                manager: Some(PackageManager::Pacman),
            }],
        };
        save_cache(&config, &report).unwrap();
        assert_eq!(load_cached(&config), Some(report.clone()));

        let mode = std::fs::metadata(cache_path(&config))
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600);
        assert!(is_fresh(&report, 24));
        assert!(is_fresh(&report, i64::MAX));
        assert!(!is_fresh(&report, 0));
        assert!(!is_fresh(&report, -1));
    }

    #[test]
    fn corrupt_or_symlinked_cache_is_ignored() {
        let dir = tempfile::tempdir().unwrap();
        let config = isolated_config(dir.path());
        std::fs::create_dir_all(&config.state_dir).unwrap();
        std::fs::write(cache_path(&config), b"{not json").unwrap();
        assert!(load_cached(&config).is_none());
        std::fs::write(cache_path(&config), b"not json at all").unwrap();
        assert!(load_cached(&config).is_none());

        let target = dir.path().join("target.json");
        let report = HostToolsReport {
            checked_at: Utc::now(),
            ..HostToolsReport::default()
        };
        std::fs::write(&target, serde_json::to_vec(&report).unwrap()).unwrap();
        std::fs::remove_file(cache_path(&config)).unwrap();
        std::os::unix::fs::symlink(&target, cache_path(&config)).unwrap();
        assert!(
            load_cached(&config).is_none(),
            "a symlinked cache is ignored"
        );

        // Saving over the symlink replaces the link instead of writing through it.
        let replacement = HostToolsReport {
            package_manager: Some(PackageManager::Apt),
            ..report
        };
        save_cache(&config, &replacement).unwrap();
        assert!(
            !std::fs::symlink_metadata(cache_path(&config))
                .unwrap()
                .file_type()
                .is_symlink()
        );
        let target_still_old = std::fs::read(&target).unwrap();
        let old: HostToolsReport = serde_json::from_slice(&target_still_old).unwrap();
        assert_eq!(old.package_manager, None);
        assert_eq!(load_cached(&config), Some(replacement));
    }

    #[test]
    fn unknown_report_version_is_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let config = isolated_config(dir.path());
        let report = HostToolsReport {
            version: 99,
            ..HostToolsReport::default()
        };
        save_cache(&config, &report).unwrap();
        assert!(load_cached(&config).is_none());
    }

    #[test]
    fn collect_with_missing_tools_never_panics() {
        let dir = tempfile::tempdir().unwrap();
        let config = Config {
            cloud_hypervisor_bin: dir.path().join("missing-cloud-hypervisor"),
            virtiofsd_bin: dir.path().join("missing-virtiofsd"),
            state_dir: dir.path().join("state"),
            ..Config::default()
        };
        let report = collect(&config);
        assert_eq!(report.version, REPORT_VERSION);
        assert_eq!(report.tools.len(), 3);
        assert_eq!(report.tools[0].name, "cloud-hypervisor");
        assert!(report.tools[0].installed.is_none());
        assert_eq!(report.tools[1].name, "virtiofsd");
        assert!(report.tools[1].installed.is_none());
        assert_eq!(report.tools[2].name, "hegn");
    }
}
