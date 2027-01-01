//! Automatic host repairs that a first launch or the doctor modal can offer.

use serde::Serialize;

use hegn_config::Config;
use hegn_images as images;
use hegn_images::AssetStatus;

/// Host preparation that hegn can perform for the user.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize)]
pub struct SetupActions {
    /// Create missing state, projects, template and log directories.
    pub create_dirs: bool,
    /// Write `~/.config/hegn/config.toml` when it does not exist yet.
    pub init_config: bool,
    /// Write missing per-harness profile templates.
    pub init_profiles: bool,
    /// Download and hash-check missing kernel/rootfs images.
    pub download_images: bool,
    /// Create the control and (for guarded mode) data TAP pools plus the
    /// nftables rules (needs root). Every mode needs this setup.
    pub configure_network: bool,
    /// Hand root-owned or unreadable entries back to the invoking user.
    pub repair_permissions: bool,
    /// Install the systemd user unit that checkpoints VMs on host shutdown.
    pub install_shutdown_hook: bool,
}

impl SetupActions {
    pub fn any(self) -> bool {
        self.create_dirs
            || self.init_config
            || self.init_profiles
            || self.download_images
            || self.configure_network
            || self.repair_permissions
            || self.install_shutdown_hook
    }
}

/// What a first launch or the doctor modal can fix automatically.
pub fn setup_actions(config: &Config) -> SetupActions {
    let permissions = super::permissions::audit(config);
    let assets = images::status(config);
    setup_actions_with(
        config,
        &assets,
        hegn_network::guard_ready(config),
        permissions.ok(),
        super::shutdown_hook::installed(),
    )
}

pub(super) fn setup_actions_with(
    config: &Config,
    assets: &[AssetStatus],
    network_ready: bool,
    permissions_ok: bool,
    shutdown_hook_installed: bool,
) -> SetupActions {
    SetupActions {
        create_dirs: !config.projects_root.is_dir()
            || !config.state_dir.is_dir()
            || !config.snapshots_dir.is_dir()
            || !config.vms_dir.is_dir()
            || !config.templates_dir.is_dir()
            || !config.profiles_dir.is_dir()
            || !config.shell_dir.is_dir()
            || !config.logs_dir().is_dir(),
        init_config: !Config::config_path().exists(),
        init_profiles: hegn_agent::profile::ProfileStore::new(config).needs_templates(),
        download_images: assets.iter().any(AssetStatus::missing),
        // Every mode needs the one-time setup: `off` still gets control TAPs
        // for SSH, guarded additionally needs the data TAPs and egress rules.
        configure_network: !network_ready,
        repair_permissions: !permissions_ok,
        install_shutdown_hook: !shutdown_hook_installed,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_images_are_an_automatic_setup_action() {
        let dir = tempfile::tempdir().unwrap();
        let config = Config {
            state_dir: dir.path().join("state"),
            projects_root: dir.path().join("projects"),
            snapshots_dir: dir.path().join("snapshots"),
            vms_dir: dir.path().join("instances"),
            templates_dir: dir.path().join("templates"),
            kernel_image: dir.path().join("missing-kernel"),
            rootfs_image: dir.path().join("missing-rootfs"),
            ..Config::default()
        };
        let actions = setup_actions(&config);
        assert!(actions.create_dirs);
        assert!(actions.download_images);
        assert!(actions.any());
    }

    #[test]
    fn unreadable_state_is_a_permission_repair_action() {
        use std::fs;
        use std::os::unix::fs::PermissionsExt;

        if (unsafe { libc::geteuid() }) == 0 {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let config = Config {
            state_dir: dir.path().join("state"),
            projects_root: dir.path().join("projects"),
            snapshots_dir: dir.path().join("snapshots"),
            vms_dir: dir.path().join("vms"),
            templates_dir: dir.path().join("templates"),
            profiles_dir: dir.path().join("config/hegn/profiles"),
            kernel_image: dir.path().join("images/kernel"),
            rootfs_image: dir.path().join("images/rootfs"),
            ..Config::default()
        };
        let logs = config.state_dir.join("logs");
        fs::create_dir_all(&logs).unwrap();
        fs::set_permissions(&logs, fs::Permissions::from_mode(0o000)).unwrap();

        let actions = setup_actions(&config);
        assert!(actions.repair_permissions, "{actions:?}");
        assert!(actions.any());

        // Let `TempDir` remove the tree again.
        fs::set_permissions(&logs, fs::Permissions::from_mode(0o700)).unwrap();
    }

    #[test]
    fn network_setup_is_required_for_off_and_guarded() {
        let dir = tempfile::tempdir().unwrap();
        let mut config = Config {
            state_dir: dir.path().join("state"),
            projects_root: dir.path().join("projects"),
            snapshots_dir: dir.path().join("snapshots"),
            vms_dir: dir.path().join("instances"),
            templates_dir: dir.path().join("templates"),
            ..Config::default()
        };
        for mode in [
            hegn_config::NetworkMode::Off,
            hegn_config::NetworkMode::Guarded,
        ] {
            config.network = mode;
            assert!(
                setup_actions_with(&config, &[], false, true, true).configure_network,
                "{mode:?} needs network setup"
            );
            assert!(
                !setup_actions_with(&config, &[], true, true, true).configure_network,
                "{mode:?} is ready"
            );
        }
    }

    #[test]
    fn the_shutdown_hook_is_offered_until_its_unit_exists() {
        let dir = tempfile::tempdir().unwrap();
        let config = Config {
            state_dir: dir.path().join("state"),
            projects_root: dir.path().join("projects"),
            snapshots_dir: dir.path().join("snapshots"),
            vms_dir: dir.path().join("vms"),
            templates_dir: dir.path().join("templates"),
            profiles_dir: dir.path().join("config/hegn/profiles"),
            ..Config::default()
        };

        let missing = setup_actions_with(&config, &[], true, true, false);
        assert!(missing.install_shutdown_hook);
        assert!(missing.any());

        let installed = setup_actions_with(&config, &[], true, true, true);
        assert!(!installed.install_shutdown_hook);
    }
}
