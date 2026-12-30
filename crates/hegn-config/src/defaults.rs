//! Default values for [`Config`] and the project template seeded into new
//! workspaces.

use std::path::PathBuf;

use crate::launch::LaunchConfig;
use crate::updates::UpdateConfig;

use super::Config;
use super::types::{
    BackendKind, FileManagerMode, NetworkMode, QuitAction, SecurityMode, Shell, VirtiofsSandbox,
};

impl Default for Config {
    fn default() -> Self {
        let home = dirs::home_dir().unwrap_or_else(|| PathBuf::from("."));
        let config_dir = dirs::config_dir().unwrap_or_else(|| home.join(".config"));
        let state_dir = dirs::state_dir().unwrap_or_else(|| home.join(".local/state"));
        let data_dir = dirs::data_dir().unwrap_or_else(|| home.join(".local/share"));

        Self {
            projects_root: home.join("Projects/hegn"),
            state_dir: state_dir.join("hegn"),
            snapshots_dir: data_dir.join("hegn/snapshots"),
            vms_dir: data_dir.join("hegn/vms"),
            templates_dir: config_dir.join("hegn/templates"),
            profiles_dir: config_dir.join("hegn/profiles"),
            shell_dir: config_dir.join("hegn/shell"),
            cloud_hypervisor_bin: PathBuf::from("cloud-hypervisor"),
            virtiofsd_bin: PathBuf::from("virtiofsd"),
            kernel_image: data_dir
                .join("hegn/images")
                .join(crate::pins::KERNEL_ARTIFACT),
            rootfs_image: data_dir
                .join("hegn/images")
                .join(crate::pins::ROOTFS_ARTIFACT),
            rootfs_format: crate::pins::ROOTFS_FORMAT,
            root_device: "/dev/vda1".to_string(),
            cloud_init: true,
            guest_credential_hardening: false,
            kernel_url: crate::pins::KERNEL_URL.to_string(),
            kernel_sha256: crate::pins::KERNEL_SHA256.to_string(),
            rootfs_url: crate::pins::ROOTFS_URL.to_string(),
            rootfs_sha256: crate::pins::ROOTFS_SHA256.to_string(),
            vcpus: 2,
            memory_mib: 2048,
            max_rootfs_gib: 64,
            disk_usage_warn_percent: 80,
            share_tag_prefix: "hegn-prj".to_string(),
            guest_projects_base: "/projects".to_string(),
            max_projects_per_vm: 16,
            virtiofs_sandbox: VirtiofsSandbox::Namespace,
            backend: BackendKind::Auto,
            harness: None,
            shell: Shell::Bash,
            file_manager: "auto".to_string(),
            file_manager_mode: FileManagerMode::Auto,
            launch: LaunchConfig::default(),
            network: NetworkMode::Guarded,
            local_endpoints: Vec::new(),
            extra_packages: Vec::new(),
            auto_branch: false,
            periodic_snapshots: true,
            snapshot_interval_secs: 300,
            snapshot_keep: 2,
            auto_resume: true,
            suspend_on_idle: false,
            idle_timeout_secs: 900,
            idle_cpu_percent: 5,
            quit_action: QuitAction::Ask,
            security: SecurityMode::Enforce,
            updates: UpdateConfig::default(),
        }
    }
}

/// `AGENTS.md` seeded into new projects from `templates_dir`.
pub const DEFAULT_AGENTS_MD: &str = r#"# Agent instructions

This project runs inside a hegn VM.

## Rules

- Keep changes inside this project's mount. Each project is mounted below
  `/projects/<name>`, and that directory is the only writable path for this project.
- Run the test suite before declaring a task complete.
- Do not print, copy, or transmit secrets (`.env`, SSH keys, tokens).
- Prefer small, reviewable commits. hegn may create a safety checkpoint branch.
- Ask before destructive operations (`rm -rf`, `git clean -fdx`, history rewrites).

## Layout

- Project: `/projects/<name>`
- Source and tests live under the project root.
"#;

#[cfg(test)]
#[allow(clippy::field_reassign_with_default)]
mod tests {
    use super::*;
    use crate::types::RootfsFormat;

    #[test]
    fn defaults_are_valid() {
        let config = Config::default();
        config.validate().unwrap();
        assert_eq!(config.guest_projects_base, "/projects");
        assert_eq!(config.share_tag_prefix, "hegn-prj");
        assert_eq!(config.max_projects_per_vm, 16);
        assert_eq!(config.security, SecurityMode::Enforce);
        assert!(
            !config.auto_branch,
            "session branches are opt-in so agents work on the checked-out branch"
        );
        assert!(
            config.projects_root.ends_with("Projects/hegn"),
            "new projects belong in Projects/hegn: {}",
            config.projects_root.display()
        );
        assert!(crate::pins::is_sha256(&config.kernel_sha256));
        assert!(crate::pins::is_sha256(&config.rootfs_sha256));
        assert!(config.kernel_url.starts_with("https://"));
        assert!(config.rootfs_url.starts_with("https://"));
        assert_eq!(config.root_device, "/dev/vda1");
        assert_eq!(config.rootfs_format, RootfsFormat::Qcow2);
        assert!(
            !config.suspend_on_idle,
            "idle suspension is opt-in so existing VMs keep running"
        );
        assert_eq!(config.idle_timeout_secs, 900);
        assert_eq!(config.idle_cpu_percent, 5);
        assert_eq!(config.quit_action, QuitAction::Ask);
        assert_eq!(config.file_manager, "auto");
        assert_eq!(config.file_manager_mode, FileManagerMode::Auto);
        assert_eq!(config.harness, None);
        assert_eq!(config.shell, Shell::Bash);
        assert!(
            config.shell_dir.ends_with("hegn/shell"),
            "shell dotfiles live in ~/.config/hegn/shell: {}",
            config.shell_dir.display()
        );
    }
}
