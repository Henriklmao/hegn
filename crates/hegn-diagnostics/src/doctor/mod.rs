//! Host prerequisite checks shared by `hegn doctor` and the TUI doctor modal.

use serde::Serialize;

use hegn_config::Config;
use hegn_images as images;
use hegn_images::AssetStatus;

mod checks;
mod permissions;
mod setup;
mod shutdown_hook;

pub use checks::Check;
pub use permissions::{RepairReport, repair as repair_permissions};
pub use setup::{SetupActions, setup_actions};
pub use shutdown_hook::{
    InstallReport as ShutdownHookReport, Status as ShutdownHookStatus,
    install as install_shutdown_hook, installed as shutdown_hook_installed,
    remove as remove_shutdown_hook, status as shutdown_hook_status,
};

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DoctorReport {
    pub ok: bool,
    pub checks: Vec<Check>,
    pub assets: Vec<AssetStatus>,
    /// Which automatic repairs are available.
    pub setup: SetupActions,
}

impl DoctorReport {
    /// Checks that block starting a VM.
    pub fn failures(&self) -> impl Iterator<Item = &Check> {
        self.checks
            .iter()
            .filter(|check| check.required && !check.ok)
    }

    pub fn missing_assets(&self) -> impl Iterator<Item = &AssetStatus> {
        self.assets.iter().filter(|asset| asset.missing())
    }

    pub fn can_download(&self) -> bool {
        self.missing_assets().next().is_some()
    }

    pub fn can_setup(&self) -> bool {
        self.setup.any()
    }
}

/// Run every host check. This is blocking (process and filesystem probes) and
/// belongs off the UI thread only when it becomes expensive; today it is a
/// handful of version commands.
pub fn run(config: &Config) -> DoctorReport {
    run_with_status(config, &shutdown_hook::status())
}

/// Build the report from an already-probed shutdown-hook status, so tests can
/// exercise the report without starting `systemctl`.
fn run_with_status(config: &Config, hook: &shutdown_hook::Status) -> DoctorReport {
    let permissions = permissions::audit(config);
    let assets = images::status(config);
    let guard_ready = hegn_network::guard_ready(config);
    let checks = checks::host_checks(
        config,
        &permissions,
        guard_ready,
        hook.installed,
        hook.linger,
    );

    let ok = checks.iter().all(|check| !check.required || check.ok);
    DoctorReport {
        ok,
        checks,
        setup: setup::setup_actions_with(
            config,
            &assets,
            guard_ready,
            permissions.ok(),
            hook.installed,
        ),
        assets,
    }
}

#[cfg(test)]
#[allow(clippy::field_reassign_with_default)]
mod tests {
    use super::*;

    #[test]
    fn missing_assets_and_tools_make_the_report_fail() {
        let dir = tempfile::tempdir().unwrap();
        let mut config = Config::default();
        config.state_dir = dir.path().join("state");
        config.projects_root = dir.path().join("projects");
        config.snapshots_dir = dir.path().join("snapshots");
        config.vms_dir = dir.path().join("vms");
        config.templates_dir = dir.path().join("templates");
        config.kernel_image = dir.path().join("missing-kernel");
        config.rootfs_image = dir.path().join("missing-rootfs");
        config.cloud_hypervisor_bin = dir.path().join("missing-cloud-hypervisor");
        config.virtiofsd_bin = dir.path().join("missing-virtiofsd");
        let hook = shutdown_hook::status_from(
            dir.path().join(shutdown_hook::UNIT_NAME),
            false,
            false,
            false,
        );
        let report = run_with_status(&config, &hook);
        assert!(!report.ok);
        assert!(report.failures().any(|check| check.name == "kernel image"));
        assert!(
            report
                .failures()
                .any(|check| check.name == "cloud-hypervisor")
        );
        assert!(report.failures().any(|check| check.name == "rootfs image"));
        assert!(
            report.failures().any(
                |check| check.name == "virtiofsd" && check.detail.contains("not found on PATH")
            )
        );
        assert!(report.missing_assets().count() >= 2);
        assert!(report.can_download());
    }

    #[test]
    fn missing_editor_is_optional() {
        let report = DoctorReport {
            ok: true,
            checks: vec![Check::new("editor", false, false, "unset")],
            assets: Vec::new(),
            setup: SetupActions::default(),
        };
        assert!(report.ok);
        assert_eq!(report.failures().count(), 0);
        assert!(!report.can_setup());
    }
}
