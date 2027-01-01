//! Schema validation for [`Config`], plus the small validators shared with the
//! CLI and the interactive settings form.

use anyhow::{Result, bail};

use super::Config;
use super::types::{LocalEndpoint, NetworkMode};

impl Config {
    pub fn validate(&self) -> Result<()> {
        if self.vcpus == 0 || self.vcpus > 32 {
            bail!("vcpus must be between 1 and 32 (got {})", self.vcpus);
        }
        if self.memory_mib < 128 {
            bail!("memory_mib must be at least 128 (got {})", self.memory_mib);
        }
        if !(16..=1024).contains(&self.max_rootfs_gib) {
            bail!(
                "max_rootfs_gib must be between 16 and 1024 (got {})",
                self.max_rootfs_gib
            );
        }
        if self.disk_usage_warn_percent == 0 || self.disk_usage_warn_percent >= 100 {
            bail!(
                "disk_usage_warn_percent must be between 1 and 99 (got {})",
                self.disk_usage_warn_percent
            );
        }
        // A snapshot pauses the guest while memory is written, so an interval
        // below 30 seconds would spend most of the VM's life paused.
        if !(30..=86_400).contains(&self.snapshot_interval_secs) {
            bail!(
                "snapshot_interval_secs must be between 30 and 86400 (got {})",
                self.snapshot_interval_secs
            );
        }
        if self.snapshot_keep == 0 || self.snapshot_keep > 32 {
            bail!(
                "snapshot_keep must be between 1 and 32 (got {})",
                self.snapshot_keep
            );
        }
        // Suspending writes guest memory to a checkpoint, so a very short
        // timeout would thrash the VM; five minutes is the floor.
        if !(300..=86_400).contains(&self.idle_timeout_secs) {
            bail!(
                "idle_timeout_secs must be between 300 and 86400 (got {})",
                self.idle_timeout_secs
            );
        }
        if !(1..=99).contains(&self.idle_cpu_percent) {
            bail!(
                "idle_cpu_percent must be between 1 and 99 (got {})",
                self.idle_cpu_percent
            );
        }
        if !(1..=32).contains(&self.max_projects_per_vm) {
            bail!(
                "max_projects_per_vm must be between 1 and 32 (got {})",
                self.max_projects_per_vm
            );
        }
        // hegn creates and writes into all of these. A relative path would be
        // resolved against the process working directory, so `root.join(name)`
        // could point at an unrelated directory (or `/` when run elsewhere).
        for (name, path) in [
            ("projects_root", &self.projects_root),
            ("state_dir", &self.state_dir),
            ("snapshots_dir", &self.snapshots_dir),
            ("vms_dir", &self.vms_dir),
            ("templates_dir", &self.templates_dir),
            ("profiles_dir", &self.profiles_dir),
            ("shell_dir", &self.shell_dir),
        ] {
            if path.as_os_str().is_empty() || !path.is_absolute() {
                bail!("{name} must be an absolute path");
            }
        }
        if !crate::validate::safe_token(&self.share_tag_prefix) {
            bail!("share_tag_prefix may only contain ASCII letters, digits, '-', '_' and '.'");
        }
        if self.share_tag_prefix == crate::PROFILE_SHARE_TAG {
            bail!(
                "share_tag_prefix '{}' is reserved for the harness profile share",
                crate::PROFILE_SHARE_TAG
            );
        }
        // Every exported project gets `<prefix>-<index>`, and virtio-fs tags
        // are limited to 36 bytes including the terminator.
        let widest_index = self.max_projects_per_vm.saturating_sub(1);
        let required = self.share_tag_prefix.len() + 1 + widest_index.to_string().len();
        if required > 36 {
            bail!(
                "share_tag_prefix must leave room for '-<index>' within 36 bytes \
                 (got {} bytes and up to index {widest_index})",
                self.share_tag_prefix.len()
            );
        }
        if !crate::validate::safe_mount(&self.guest_projects_base) {
            bail!(
                "guest_projects_base must be an absolute path with simple components \
                 (letters, digits, '/', '-', '_' and '.')"
            );
        }
        if self.guest_projects_base == "/" {
            bail!("guest_projects_base must not be the filesystem root");
        }
        if !self.root_device.starts_with("/dev/")
            || !self.root_device.bytes().all(|byte| {
                byte.is_ascii_alphanumeric() || matches!(byte, b'/' | b'.' | b'_' | b'-')
            })
        {
            bail!("root_device must be a guest device path such as /dev/vda1");
        }
        validate_file_manager(&self.file_manager)?;
        // Cloud Hypervisor's CLI packs paths into comma-separated option
        // values. A comma in one of these paths would silently change the
        // device configuration, so refuse it up front.
        for (name, path) in [
            ("state_dir", &self.state_dir),
            ("snapshots_dir", &self.snapshots_dir),
            ("vms_dir", &self.vms_dir),
            ("kernel_image", &self.kernel_image),
            ("rootfs_image", &self.rootfs_image),
        ] {
            if path.to_string_lossy().contains(',') {
                bail!("{name} must not contain a comma");
            }
        }
        for (name, sha) in [
            ("kernel_sha256", &self.kernel_sha256),
            ("rootfs_sha256", &self.rootfs_sha256),
        ] {
            if !sha.trim().is_empty() && !crate::pins::is_sha256(sha.trim()) {
                bail!("{name} must be a 64 character SHA-256 hex digest");
            }
        }
        for (name, url) in [
            ("kernel_url", &self.kernel_url),
            ("rootfs_url", &self.rootfs_url),
        ] {
            if !url.trim().is_empty() && !url.starts_with("https://") {
                bail!("{name} must use https://");
            }
        }
        for package in &self.extra_packages {
            if !safe_package_name(package) {
                bail!("invalid package name in extra_packages: {package:?}");
            }
        }
        self.launch.validate()?;
        self.updates.validate()?;
        validate_local_endpoints(&self.local_endpoints)?;
        if !self.local_endpoints.is_empty() && self.network != NetworkMode::Guarded {
            bail!("local_endpoints need guarded networking; set network = \"guarded\"");
        }
        Ok(())
    }

    /// Deduplicated, sorted ports of the configured local endpoints.
    pub fn endpoint_ports(&self) -> Vec<u16> {
        let mut ports: Vec<u16> = self
            .local_endpoints
            .iter()
            .map(|endpoint| endpoint.port)
            .collect();
        ports.sort_unstable();
        ports.dedup();
        ports
    }

    /// Rootfs growth ceiling in bytes.
    pub fn max_rootfs_bytes(&self) -> u64 {
        u64::from(self.max_rootfs_gib) * 1024 * 1024 * 1024
    }
}

/// Maximum length of the `file_manager` command line in bytes.
const MAX_FILE_MANAGER_LEN: usize = 512;

/// Validate the configured file manager command.
///
/// The command is later split on ASCII whitespace and executed without a
/// shell, so shell metacharacters are inert. Control characters (including
/// newlines), empty values and overlong values are rejected up front.
pub fn validate_file_manager(value: &str) -> Result<()> {
    if value.trim().is_empty() {
        bail!("file_manager must not be empty");
    }
    if value.len() > MAX_FILE_MANAGER_LEN {
        bail!("file_manager must be at most {MAX_FILE_MANAGER_LEN} bytes");
    }
    if value.chars().any(char::is_control) {
        bail!("file_manager must not contain control characters or newlines");
    }
    Ok(())
}

/// Why a [`LocalEndpoint`] is invalid.
pub fn validate_local_endpoints(endpoints: &[LocalEndpoint]) -> Result<()> {
    let mut seen = Vec::new();
    for endpoint in endpoints {
        if !crate::validate::safe_token(&endpoint.name) || endpoint.name.len() > 32 {
            bail!(
                "invalid local endpoint name {:?}: use up to 32 ASCII letters, digits, '-', '_' or '.'",
                endpoint.name
            );
        }
        // Ports below 1024 are reserved for privileged host services (SSH,
        // DNS, …). Exposing those to a VM is never an LLM passthrough.
        if endpoint.port < 1024 {
            bail!(
                "local endpoint '{}' uses port {}; ports below 1024 are not exposed",
                endpoint.name,
                endpoint.port
            );
        }
        let key = endpoint.name.to_ascii_lowercase();
        if seen.contains(&key) {
            bail!("duplicate local endpoint name '{}'", endpoint.name);
        }
        seen.push(key);
    }
    Ok(())
}

/// Validate a Debian package name before it reaches a root shell or YAML file.
pub fn safe_package_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '.' | '_' | '-'))
        && !name.starts_with('-')
}

/// Validate a named toolchain config slug.
///
/// Slugs become file names below `profiles_dir/configs`, so only lowercase
/// letters, digits and inner dashes are accepted.
pub fn safe_profile_name(name: &str) -> bool {
    let bytes = name.as_bytes();
    if bytes.is_empty() || bytes.len() > 32 {
        return false;
    }
    let first = bytes[0];
    if !(first.is_ascii_lowercase() || first.is_ascii_digit()) {
        return false;
    }
    bytes
        .iter()
        .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || *byte == b'-')
}

/// Reject values that could break out of the cloud-init shell command.
pub fn safe_token(value: &str) -> bool {
    !value.is_empty()
        && value
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
}

pub fn safe_mount(value: &str) -> bool {
    value.starts_with('/')
        && value.len() > 1
        && !value.ends_with('/')
        && !value.contains("//")
        && value
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '/' | '-' | '_' | '.'))
        && value
            .split('/')
            .skip(1)
            .all(|segment| !segment.is_empty() && segment != "." && segment != "..")
}

/// Validated project name (prevents path escapes in the create flow).
pub fn validate_project_name(name: &str) -> Result<&str> {
    let name = name.trim();
    if name.is_empty() {
        bail!("project name cannot be empty");
    }
    if name.len() > 80 {
        bail!("project name is too long");
    }
    if name.starts_with('.') || name.contains('/') || name.contains('\\') {
        bail!("project name must not contain path separators or start with '.'");
    }
    if !name
        .chars()
        .all(|c| c.is_alphanumeric() || matches!(c, '-' | '_' | '.' | ' '))
    {
        bail!("project name may only contain letters, digits, '-', '_', '.' and spaces");
    }
    Ok(name)
}

#[cfg(test)]
#[allow(clippy::field_reassign_with_default)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn rejects_invalid_image_pins() {
        let mut config = Config::default();
        config.kernel_sha256 = "not-a-digest".into();
        assert!(config.validate().is_err());
        config.kernel_sha256 = crate::pins::KERNEL_SHA256.into();
        config.rootfs_url = "http://example.com/rootfs".into();
        assert!(config.validate().is_err());
    }

    #[test]
    fn rejects_invalid_values() {
        let mut config = Config::default();
        config.vcpus = 0;
        assert!(config.validate().is_err());
        config.vcpus = 2;
        config.memory_mib = 12;
        assert!(config.validate().is_err());
        config.memory_mib = 1024;
        config.guest_projects_base = "workspace".into();
        assert!(config.validate().is_err());
        config.guest_projects_base = "/projects".into();
        config.root_device = "vda1".into();
        assert!(config.validate().is_err());
        config.root_device = "/dev/vda1".into();
        config.share_tag_prefix = "x".repeat(37);
        assert!(config.validate().is_err());
        config.share_tag_prefix = "work space".into();
        assert!(config.validate().is_err());
        config.share_tag_prefix = "workspace".into();
        config.guest_projects_base = "/work space".into();
        assert!(config.validate().is_err());
        config.guest_projects_base = "/projects".into();
        config.kernel_image = PathBuf::from("/images/vmlinux,broken");
        assert!(config.validate().is_err());
        config.kernel_image = PathBuf::from("/images/vmlinux");
        config.share_tag_prefix = crate::PROFILE_SHARE_TAG.into();
        assert!(
            config.validate().is_err(),
            "the profile share tag is reserved"
        );
        config.share_tag_prefix = "workspace".into();
        config.snapshot_interval_secs = 29;
        assert!(config.validate().is_err());
        config.snapshot_interval_secs = 300;
        config.snapshot_keep = 0;
        assert!(config.validate().is_err());
        config.snapshot_keep = 2;
        assert!(config.validate().is_ok());
    }

    #[test]
    fn file_manager_commands_are_bounded_and_reject_control_characters() {
        let mut config = Config::default();
        assert!(config.validate().is_ok());
        for good in [
            "auto",
            "nautilus",
            "dolphin --new-window",
            "/usr/bin/yazi --hidden",
            &"a".repeat(512),
        ] {
            config.file_manager = good.into();
            assert!(config.validate().is_ok(), "{good:?} must be valid");
        }
        for bad in [
            "",
            "   ",
            "yazi\nrm -rf /",
            "yazi\r",
            "yazi\t--hidden",
            "yazi\0",
            "yazi\u{1b}[2J",
            &"a".repeat(513),
        ] {
            config.file_manager = bad.into();
            assert!(config.validate().is_err(), "{bad:?} must be rejected");
        }
    }

    #[test]
    fn idle_suspension_limits_are_enforced() {
        let mut config = Config::default();
        config.idle_timeout_secs = 299;
        let err = config.validate().unwrap_err().to_string();
        assert_eq!(
            err,
            "idle_timeout_secs must be between 300 and 86400 (got 299)"
        );
        config.idle_timeout_secs = 86_401;
        assert!(config.validate().is_err());
        config.idle_timeout_secs = 300;
        assert!(config.validate().is_ok());
        config.idle_timeout_secs = 86_400;
        assert!(config.validate().is_ok());

        config.idle_timeout_secs = 900;
        config.idle_cpu_percent = 0;
        let err = config.validate().unwrap_err().to_string();
        assert_eq!(err, "idle_cpu_percent must be between 1 and 99 (got 0)");
        config.idle_cpu_percent = 100;
        assert!(config.validate().is_err());
        config.idle_cpu_percent = 1;
        assert!(config.validate().is_ok());
        config.idle_cpu_percent = 99;
        assert!(config.validate().is_ok());
    }

    #[test]
    fn guest_projects_base_accepts_ordinary_guest_paths() {
        let mut config = Config::default();
        // `/workspace` carries no special meaning anymore; a base that still
        // names it is just an unusual value and must keep working.
        for base in ["/workspace", "/workspace/foo", "/workspace/foo/bar"] {
            config.guest_projects_base = base.into();
            assert!(config.validate().is_ok(), "{base} must remain valid");
        }
        // safe_mount rejects a trailing slash.
        config.guest_projects_base = "/workspace/".into();
        assert!(config.validate().is_err());

        for base in ["/projects", "/work", "/workspace2", "/projectsworkspace"] {
            config.guest_projects_base = base.into();
            assert!(config.validate().is_ok(), "{base} must remain valid");
        }
    }

    #[test]
    fn local_endpoints_are_validated() {
        let mut config = Config::default();
        assert!(config.validate().is_ok());

        config.local_endpoints = vec![LocalEndpoint {
            name: "ollama".into(),
            port: 11434,
        }];
        assert!(config.validate().is_ok());
        assert_eq!(config.endpoint_ports(), vec![11434]);

        config.local_endpoints = vec![LocalEndpoint {
            name: "bad name".into(),
            port: 11434,
        }];
        assert!(config.validate().is_err(), "unsafe names are rejected");

        config.local_endpoints = vec![LocalEndpoint {
            name: "ssh".into(),
            port: 22,
        }];
        assert!(config.validate().is_err(), "privileged ports are rejected");

        config.local_endpoints = vec![
            LocalEndpoint {
                name: "ollama".into(),
                port: 11434,
            },
            LocalEndpoint {
                name: "OLLAMA".into(),
                port: 1234,
            },
        ];
        assert!(config.validate().is_err(), "names are unique");

        config.local_endpoints = vec![LocalEndpoint {
            name: "ollama".into(),
            port: 11434,
        }];
        config.network = NetworkMode::Off;
        assert!(config.validate().is_err(), "endpoints need a network");
    }

    fn endpoint(name: &str, port: u16) -> LocalEndpoint {
        LocalEndpoint {
            name: name.into(),
            port,
        }
    }

    #[test]
    fn endpoint_ports_must_be_unprivileged() {
        assert!(validate_local_endpoints(&[endpoint("lowest", 1024)]).is_ok());
        assert!(validate_local_endpoints(&[endpoint("highest", 65535)]).is_ok());
        assert!(validate_local_endpoints(&[endpoint("zero", 0)]).is_err());
        assert!(validate_local_endpoints(&[endpoint("reserved", 1023)]).is_err());
    }

    #[test]
    fn endpoint_names_are_bounded_and_case_insensitively_unique() {
        let longest = "a".repeat(32);
        assert!(validate_local_endpoints(&[endpoint(&longest, 11434)]).is_ok());
        assert!(validate_local_endpoints(&[endpoint(&"a".repeat(33), 11434)]).is_err());
        assert!(validate_local_endpoints(&[endpoint("", 11434)]).is_err());
        assert!(validate_local_endpoints(&[endpoint("bad name", 11434)]).is_err());
        assert!(
            validate_local_endpoints(&[endpoint("ollama", 11434), endpoint("OLLAMA", 8080)])
                .is_err()
        );
    }

    #[test]
    fn endpoint_ports_are_sorted_and_deduplicated() {
        let mut config = Config::default();
        config.local_endpoints = vec![
            endpoint("beta", 11434),
            endpoint("alpha", 8080),
            endpoint("gamma", 11434),
        ];
        assert!(config.validate().is_ok(), "distinct names may share a port");
        assert_eq!(config.endpoint_ports(), vec![8080, 11434]);
    }

    #[test]
    fn profile_names_are_short_lowercase_and_path_safe() {
        for name in ["rust", "rust-2024", "9zip", "a", &"a".repeat(32)] {
            assert!(safe_profile_name(name), "{name:?} must be valid");
        }
        for name in [
            "",
            "Rust",
            "-rust",
            "rust_1",
            "rust.toml",
            "rust/path",
            "a b",
            &"a".repeat(33),
        ] {
            assert!(!safe_profile_name(name), "{name:?} must be rejected");
        }
    }

    #[test]
    fn package_names_reject_shell_and_empty_values() {
        let longest = "x".repeat(64);
        for name in [
            "ripgrep",
            "fd-find",
            "g++",
            "python3.12",
            "libfoo_bar",
            longest.as_str(),
        ] {
            assert!(safe_package_name(name), "{name:?} must be valid");
        }
        let too_long = "x".repeat(65);
        for name in ["", "-rm", "a b", "pkg\nname", "ümlaut", too_long.as_str()] {
            assert!(!safe_package_name(name), "{name:?} must be rejected");
        }
    }

    #[test]
    fn resource_and_guest_path_boundaries_are_enforced() {
        let mut config = Config::default();
        config.vcpus = 32;
        config.memory_mib = 128;
        // With the default 16 projects the widest index is 15, so a prefix may
        // use 33 of the 36 virtio-fs tag bytes.
        config.share_tag_prefix = "a".repeat(33);
        config.guest_projects_base = "/w".into();
        config.root_device = "/dev/vda".into();
        assert!(config.validate().is_ok());

        config.vcpus = 33;
        assert!(config.validate().is_err(), "vcpus above 32 are rejected");
        config.vcpus = 2;
        config.memory_mib = 127;
        assert!(
            config.validate().is_err(),
            "memory below 128 MiB is rejected"
        );
        config.memory_mib = 2048;
        config.share_tag_prefix = "a".repeat(34);
        assert!(
            config.validate().is_err(),
            "a prefix must leave room for '-<index>' within 36 bytes"
        );
        config.share_tag_prefix = "workspace".into();
        config.guest_projects_base = "/".into();
        assert!(
            config.validate().is_err(),
            "the filesystem root is rejected"
        );
    }

    #[test]
    fn resource_caps_are_bounded() {
        let mut config = Config::default();
        assert!(config.validate().is_ok());
        assert_eq!(config.max_rootfs_bytes(), 64 * 1024 * 1024 * 1024);

        config.max_rootfs_gib = 15;
        assert!(config.validate().is_err(), "below the 16 GiB floor");
        config.max_rootfs_gib = 1025;
        assert!(config.validate().is_err(), "unreasonably large ceiling");

        config.max_rootfs_gib = 64;
        config.disk_usage_warn_percent = 0;
        assert!(config.validate().is_err());
        config.disk_usage_warn_percent = 100;
        assert!(config.validate().is_err());
        config.disk_usage_warn_percent = 80;
        assert!(config.validate().is_ok());
    }

    #[test]
    fn v2_directory_and_project_boundaries_are_enforced() {
        let mut config = Config::default();
        config.max_projects_per_vm = 1;
        assert!(config.validate().is_ok(), "a single-project VM is valid");
        config.max_projects_per_vm = 32;
        assert!(config.validate().is_ok());
        config.max_projects_per_vm = 0;
        assert!(config.validate().is_err());
        config.max_projects_per_vm = 33;
        assert!(config.validate().is_err());

        config.max_projects_per_vm = 16;
        config.vms_dir = PathBuf::from("relative/vms");
        assert!(config.validate().is_err(), "vms_dir must be absolute");
        config.vms_dir = PathBuf::from("/data/vms");
        assert!(config.validate().is_ok());
    }

    #[test]
    fn relative_directory_settings_are_rejected() {
        type Set = fn(&mut Config, PathBuf);
        let cases: [(&str, Set); 7] = [
            ("projects_root", |config, path| config.projects_root = path),
            ("state_dir", |config, path| config.state_dir = path),
            ("snapshots_dir", |config, path| config.snapshots_dir = path),
            ("vms_dir", |config, path| config.vms_dir = path),
            ("templates_dir", |config, path| config.templates_dir = path),
            ("profiles_dir", |config, path| config.profiles_dir = path),
            ("shell_dir", |config, path| config.shell_dir = path),
        ];
        for (name, set) in cases {
            let mut config = Config::default();
            set(&mut config, PathBuf::from("relative/dir"));
            let err = config.validate().unwrap_err().to_string();
            assert_eq!(err, format!("{name} must be an absolute path"));
        }

        // A sibling-relative path and a raw `~` are relative as well. The
        // loader expands the tilde before validating, so only a hand-built
        // Config reaches this branch with the shorthand intact.
        for shorthand in ["./projects", "~/Projects/hegn"] {
            let mut config = Config::default();
            config.projects_root = PathBuf::from(shorthand);
            let err = config.validate().unwrap_err().to_string();
            assert_eq!(err, "projects_root must be an absolute path");
        }

        // An empty path is a specific kind of relative path.
        let mut config = Config::default();
        config.state_dir = PathBuf::new();
        let err = config.validate().unwrap_err().to_string();
        assert_eq!(err, "state_dir must be an absolute path");

        // shell_dir accepts an explicitly configured absolute directory.
        let mut config = Config::default();
        config.shell_dir = PathBuf::from("/data/hegn/shell");
        assert!(config.validate().is_ok());
    }

    #[test]
    fn comma_paths_and_insecure_image_sources_are_rejected() {
        let base = Config::default();

        let mut config = base.clone();
        config.state_dir = base.state_dir.join("a,b");
        assert!(config.validate().is_err(), "state_dir commas are rejected");

        let mut config = base.clone();
        config.snapshots_dir = base.snapshots_dir.join("a,b");
        assert!(
            config.validate().is_err(),
            "snapshots_dir commas are rejected"
        );

        let mut config = base.clone();
        config.vms_dir = base.vms_dir.join("a,b");
        assert!(config.validate().is_err(), "vms_dir commas are rejected");

        let mut config = base.clone();
        config.rootfs_image = base.rootfs_image.join("a,b");
        assert!(
            config.validate().is_err(),
            "rootfs_image commas are rejected"
        );

        let mut config = base.clone();
        config.rootfs_sha256 = "not-a-digest".into();
        assert!(config.validate().is_err(), "invalid rootfs digests fail");

        let mut config = base.clone();
        config.rootfs_url = "http://example.test/rootfs".into();
        assert!(config.validate().is_err(), "rootfs URLs must use https");

        let mut config = base.clone();
        config.root_device = "/dev/vda,readonly".into();
        assert!(
            config.validate().is_err(),
            "root_device commas are rejected"
        );

        // Whitespace and shell/kernel metacharacters would append arguments to
        // the guest kernel command line.
        for injected in [
            "/dev/vda1 init=/bin/sh",
            "/dev/vda1\tro",
            "/dev/vda1;reboot",
            "/dev/vda1=",
            "/dev/vda1\"",
            "vda1",
        ] {
            let mut config = base.clone();
            config.root_device = injected.into();
            assert!(
                config.validate().is_err(),
                "root_device {injected:?} must be rejected"
            );
        }
        let mut config = base;
        config.root_device = "/dev/disk/by-label/hegn_root".into();
        assert!(
            config.validate().is_ok(),
            "dots, dashes, underscores and slashes stay valid"
        );
    }

    #[test]
    fn validates_names() {
        assert!(validate_project_name("my-project").is_ok());
        assert!(validate_project_name("../escape").is_err());
        assert!(validate_project_name(".hidden").is_err());
        assert!(validate_project_name("").is_err());
        assert!(validate_project_name("bad;rm").is_err());
    }

    #[test]
    fn validate_project_name_accepts_only_safe_components() {
        assert_eq!(validate_project_name("  demo  ").unwrap(), "demo");
        assert_eq!(
            validate_project_name("UPPER_case.v2").unwrap(),
            "UPPER_case.v2"
        );
        assert_eq!(validate_project_name("with space").unwrap(), "with space");
        assert!(validate_project_name("a..b").is_ok());
        assert!(validate_project_name(&"a".repeat(80)).is_ok());

        let mut bad = vec![
            "".to_string(),
            "   ".to_string(),
            ".".to_string(),
            "..".to_string(),
            "../escape".to_string(),
            "a/b".to_string(),
            "a\\b".to_string(),
            ".hidden".to_string(),
            "bad;name".to_string(),
            "nul\0byte".to_string(),
        ];
        bad.push("a".repeat(81));
        for name in &bad {
            assert!(validate_project_name(name).is_err(), "{name:?}");
        }
    }

    #[test]
    fn safe_tokens_reject_shell_and_yaml_metacharacters() {
        for bad in [
            "",
            "line\nbreak",
            "carriage\rreturn",
            "tab\there",
            "single'quote",
            "double\"quote",
            "comma,separated",
            "space separated",
            "semi;colon",
            "pipe|operator",
            "amp&background",
            "redirect>file",
            "redirect<file",
            "dollar$(id)",
            "back`tick`",
            "back\\slash",
            "paren(thesis)",
            "colon:name",
        ] {
            assert!(!safe_token(bad), "{bad:?} must not be a safe token");
        }
        for good in ["workspace", "hegn-demo_1.2", "A1", "hegn-profile"] {
            assert!(safe_token(good), "{good:?} must be a safe token");
        }
    }

    #[test]
    fn safe_mounts_reject_metacharacters_and_relative_paths() {
        for good in ["/data", "/home/user/.config", "/a", "/opt/x-y_z"] {
            assert!(safe_mount(good), "{good:?} must be a safe mount");
        }
        for bad in [
            "",
            "/",
            "/..",
            "/.",
            "/data/",
            "/data//etc",
            "/data/..",
            "/data/../etc",
            "/data/.",
            "relative/path",
            "~/.config",
            "/work space",
            "/work\nspace",
            "/work'space",
            "/work\"space",
            "/work,space",
            "/work;space",
            "/work$(id)",
            "/work`id`",
            "/work|space",
            "/work&space",
        ] {
            assert!(!safe_mount(bad), "{bad:?} must not be a safe mount");
        }
    }
}
