//! Persisting the modal's working copy to disk.

use anyhow::Context;

use hegn_config::Config;
use hegn_config::vm::VmStore;

use super::state::{ConfigForm, Draft};

/// A successfully persisted draft.
#[derive(Debug, Clone)]
pub enum Applied {
    Global(Box<Config>),
    Vm,
}

impl ConfigForm {
    /// Persist the working copy. On failure the modal stays open with `error`
    /// set and the draft untouched.
    pub fn save(&mut self) -> Option<Applied> {
        if self.edit.is_some() && !self.commit_edit() {
            return None;
        }
        let result = match &self.draft {
            Draft::Global(config) => config
                .save_to(&self.path)
                .with_context(|| format!("failed to save {}", self.path.display()))
                .map(|()| Applied::Global(config.clone())),
            Draft::Vm(vm) => VmStore::new(&self.base).save(vm).map(|()| Applied::Vm),
        };
        match result {
            Ok(applied) => {
                self.original = self.draft.clone();
                self.error = None;
                self.status = Some("saved".into());
                self.discard_armed = false;
                Some(applied)
            }
            Err(err) => {
                self.error = Some(format!("{err:#}"));
                self.status = None;
                None
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::form::ConfigForm;
    use crate::form::test_support::{global_config, select, select_on_page};
    use crate::form::{ConfigField, ConfigKind, ConfigPage};
    use hegn_config::vm::{VmConfig, VmStore};
    use hegn_config::{
        BackupMode, Config, FileManagerMode, Harness, UpdateConfig, UpdateMode, VmUpdates,
    };

    #[test]
    fn saving_writes_the_global_config_and_clears_dirty() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let mut form = ConfigForm::global(global_config(dir.path()), path.clone());
        form.adjust(1);
        assert!(form.dirty());
        let applied = form.save().expect("save succeeds");
        match applied {
            Applied::Global(config) => assert_eq!(config.harness, Some(Harness::Opencode)),
            Applied::Vm => panic!("expected a global config"),
        }
        assert!(!form.dirty());
        assert_eq!(
            Config::load_from(&path).unwrap().harness,
            Some(Harness::Opencode)
        );
    }

    #[test]
    fn saving_persists_shell_and_shell_dir() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let mut form = ConfigForm::global(global_config(dir.path()), path.clone());
        assert_eq!(form.value(ConfigField::Shell), "Bash");
        assert_eq!(
            form.value(ConfigField::ShellDir),
            dir.path().join("shell").display().to_string()
        );

        select(&mut form, ConfigField::Shell);
        form.adjust(1);
        assert_eq!(form.value(ConfigField::Shell), "Zsh");

        select(&mut form, ConfigField::ShellDir);
        form.activate();
        if let Some(edit) = form.edit.as_mut() {
            edit.buffer = "/data/hegn/shell".into();
        }
        assert!(form.commit_edit());
        assert_eq!(form.value(ConfigField::ShellDir), "/data/hegn/shell");
        assert!(form.save().is_some());

        let saved = Config::load_from(&path).unwrap();
        assert_eq!(saved.shell, hegn_config::Shell::Zsh);
        assert_eq!(
            saved.shell_dir,
            std::path::PathBuf::from("/data/hegn/shell")
        );
        let raw = std::fs::read_to_string(&path).unwrap();
        assert!(raw.contains("shell = \"zsh\""), "{raw}");
        assert!(raw.contains("shell_dir = \"/data/hegn/shell\""), "{raw}");
    }

    #[test]
    fn saving_rejects_a_relative_shell_dir() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let mut form = ConfigForm::global(global_config(dir.path()), path.clone());
        select(&mut form, ConfigField::ShellDir);
        form.activate();
        if let Some(edit) = form.edit.as_mut() {
            edit.buffer = "relative/shell".into();
        }
        assert!(form.commit_edit());
        assert!(form.save().is_none());
        assert!(
            form.error
                .as_ref()
                .is_some_and(|error| error.contains("shell_dir")),
            "{:?}",
            form.error
        );
        assert!(!path.exists(), "an invalid shell_dir must not be written");
    }

    #[test]
    fn saving_persists_idle_and_quit_settings() {
        use hegn_config::QuitAction;

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let mut form = ConfigForm::global(global_config(dir.path()), path.clone());
        select(&mut form, ConfigField::SuspendOnIdle);
        form.activate();
        select(&mut form, ConfigField::IdleTimeout);
        form.adjust(1);
        select(&mut form, ConfigField::QuitAction);
        form.adjust(1);
        assert!(form.save().is_some());

        let saved = Config::load_from(&path).unwrap();
        assert!(saved.suspend_on_idle);
        assert_eq!(saved.idle_timeout_secs, 960);
        assert_eq!(saved.quit_action, QuitAction::Leave);
        let raw = std::fs::read_to_string(&path).unwrap();
        assert!(raw.contains("suspend_on_idle = true"), "{raw}");
        assert!(raw.contains("idle_timeout_secs = 960"), "{raw}");
        assert!(raw.contains("quit_action = \"leave\""), "{raw}");
    }

    #[test]
    fn saving_persists_file_manager_and_herdr_bridge_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let mut form = ConfigForm::global(global_config(dir.path()), path.clone());

        select(&mut form, ConfigField::FileManager);
        form.activate();
        if let Some(edit) = form.edit.as_mut() {
            edit.buffer = "yazi --hidden".into();
        }
        assert!(form.commit_edit());

        select(&mut form, ConfigField::FileManagerMode);
        form.adjust(1);
        assert_eq!(form.value(ConfigField::FileManagerMode), "GUI");

        select(&mut form, ConfigField::HerdrAgentBridge);
        form.activate();
        assert_eq!(form.value(ConfigField::HerdrAgentBridge), "off");

        assert!(form.save().is_some());
        let raw = std::fs::read_to_string(&path).unwrap();
        assert!(raw.contains("file_manager = \"yazi --hidden\""), "{raw}");
        assert!(raw.contains("file_manager_mode = \"gui\""), "{raw}");
        assert!(raw.contains("herdr_agent_bridge = false"), "{raw}");

        let saved = Config::load_from(&path).unwrap();
        assert_eq!(saved.file_manager, "yazi --hidden");
        assert_eq!(saved.file_manager_mode, FileManagerMode::Gui);
        assert!(!saved.launch.herdr_agent_bridge);
    }

    #[test]
    fn vm_form_saves_into_the_vm_store() {
        let dir = tempfile::tempdir().unwrap();
        let config = global_config(dir.path());
        let store = VmStore::new(&config);
        let vm = VmConfig {
            name: "demo".into(),
            ..VmConfig::from_config(&config, "demo", None)
        };
        store.save(&vm).unwrap();

        let mut form = ConfigForm::vm(vm, config);
        assert_eq!(form.kind, ConfigKind::Vm);
        assert_eq!(form.vm_name(), Some("demo"));
        select(&mut form, ConfigField::Vcpus);
        form.adjust(1);
        form.adjust(1);
        assert!(form.save().is_some());
        let reloaded = VmStore::new(&global_config(dir.path()))
            .load("demo")
            .unwrap();
        assert_eq!(reloaded.vcpus, 4);
    }

    #[test]
    fn saving_persists_update_settings_and_roundtrips() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let mut form = ConfigForm::global(global_config(dir.path()), path.clone());
        assert!(form.select_page_number(4));

        select_on_page(&mut form, ConfigPage::Updates, ConfigField::UpdateMode);
        form.adjust(1);
        select_on_page(&mut form, ConfigPage::Updates, ConfigField::UpdateInterval);
        form.adjust(1);
        select_on_page(
            &mut form,
            ConfigPage::Updates,
            ConfigField::UpdatePromptOnAttach,
        );
        form.activate();
        select_on_page(&mut form, ConfigPage::Updates, ConfigField::UpdateBackup);
        form.adjust(1);
        select_on_page(
            &mut form,
            ConfigPage::Updates,
            ConfigField::UpdateBackupKeep,
        );
        form.adjust(1);
        select_on_page(
            &mut form,
            ConfigPage::Updates,
            ConfigField::UpdateAllowMajor,
        );
        form.activate();
        assert!(form.save().is_some());

        let raw = std::fs::read_to_string(&path).unwrap();
        assert!(raw.contains("[updates]"), "{raw}");
        assert!(raw.contains("mode = \"security\""), "{raw}");
        assert!(raw.contains("check_interval_hours = 25"), "{raw}");
        assert!(raw.contains("prompt_on_attach = false"), "{raw}");
        assert!(raw.contains("backup = \"none\""), "{raw}");
        assert!(raw.contains("backup_keep = 2"), "{raw}");
        assert!(raw.contains("allow_major = true"), "{raw}");

        let saved = Config::load_from(&path).unwrap();
        assert_eq!(
            saved.updates,
            UpdateConfig {
                mode: UpdateMode::Security,
                check_interval_hours: 25,
                prompt_on_attach: false,
                backup: BackupMode::None,
                backup_keep: 2,
                allow_major: true,
            }
        );
    }

    #[test]
    fn invalid_update_values_are_rejected_on_save() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let mut form = ConfigForm::global(global_config(dir.path()), path.clone());
        if let Draft::Global(config) = &mut form.draft {
            config.updates.backup_keep = 6;
        }
        assert!(form.save().is_none());
        assert!(
            form.error
                .as_ref()
                .is_some_and(|error| error.contains("backup_keep")),
            "{:?}",
            form.error
        );
        assert!(!path.exists(), "an invalid policy must not be written");

        if let Draft::Global(config) = &mut form.draft {
            config.updates.backup_keep = 1;
            config.updates.check_interval_hours = 0;
        }
        assert!(form.save().is_none());
        assert!(
            form.error
                .as_ref()
                .is_some_and(|error| error.contains("check_interval_hours")),
            "{:?}",
            form.error
        );
        assert!(!path.exists());
    }

    #[test]
    fn vm_update_overrides_are_persisted_and_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let config = global_config(dir.path());
        let vm = VmConfig::from_config(&config, "demo", None);
        let mut form = ConfigForm::vm(vm, config.clone());
        let path = form.path.clone();

        select(&mut form, ConfigField::UpdateMode);
        form.adjust(1);
        assert_eq!(form.value(ConfigField::UpdateMode), "Off");
        select(&mut form, ConfigField::UpdateInterval);
        form.adjust(1);
        for _ in 0..23 {
            form.adjust(1);
        }
        assert_eq!(form.value(ConfigField::UpdateInterval), "24");
        assert!(form.save().is_some());

        let raw = std::fs::read_to_string(&path).unwrap();
        assert!(raw.contains("[updates]"), "{raw}");
        assert!(raw.contains("mode = \"off\""), "{raw}");
        assert!(raw.contains("check_interval_hours = 24"), "{raw}");
        let reloaded = VmStore::new(&config).load("demo").unwrap();
        assert_eq!(
            reloaded.updates,
            Some(VmUpdates {
                mode: Some(UpdateMode::Off),
                check_interval_hours: Some(24),
            })
        );
    }

    #[test]
    fn vm_without_update_overrides_writes_no_updates_table() {
        let dir = tempfile::tempdir().unwrap();
        let config = global_config(dir.path());
        let vm = VmConfig::from_config(&config, "demo", None);
        let mut form = ConfigForm::vm(vm, config.clone());
        let path = form.path.clone();
        assert!(form.save().is_some());

        let raw = std::fs::read_to_string(&path).unwrap();
        assert!(!raw.contains("updates"), "{raw}");
        let reloaded = VmStore::new(&config).load("demo").unwrap();
        assert!(reloaded.updates.is_none());
    }

    #[test]
    fn clearing_vm_update_overrides_omits_the_updates_table() {
        let dir = tempfile::tempdir().unwrap();
        let config = global_config(dir.path());
        let mut vm = VmConfig::from_config(&config, "demo", None);
        vm.updates = Some(VmUpdates {
            mode: Some(UpdateMode::Prompt),
            check_interval_hours: Some(24),
        });
        let mut form = ConfigForm::vm(vm, config.clone());
        let path = form.path.clone();

        select(&mut form, ConfigField::UpdateMode);
        form.adjust(1);
        form.adjust(1);
        assert_eq!(form.value(ConfigField::UpdateMode), "inherit");
        select(&mut form, ConfigField::UpdateInterval);
        for _ in 0..24 {
            form.adjust(-1);
        }
        assert_eq!(form.value(ConfigField::UpdateInterval), "inherit");
        assert!(form.save().is_some());

        let raw = std::fs::read_to_string(&path).unwrap();
        assert!(!raw.contains("updates"), "{raw}");
        let reloaded = VmStore::new(&config).load("demo").unwrap();
        assert!(reloaded.updates.is_none());
    }

    #[test]
    fn invalid_vm_update_overrides_are_rejected_on_save() {
        let dir = tempfile::tempdir().unwrap();
        let config = global_config(dir.path());
        let mut vm = VmConfig::from_config(&config, "demo", None);
        vm.updates = Some(VmUpdates {
            mode: None,
            check_interval_hours: Some(0),
        });
        let mut form = ConfigForm::vm(vm, config);
        assert!(form.save().is_none());
        assert!(
            form.error
                .as_ref()
                .is_some_and(|error| error.contains("check_interval_hours")),
            "{:?}",
            form.error
        );
    }
}
