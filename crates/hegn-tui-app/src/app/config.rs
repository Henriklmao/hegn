//! Settings modals: global, VM and project presentation editors and their
//! save/revert/launch transitions, opened from the action palette.

use std::path::Path;

use crate::form::{Applied, ConfigPage};
use hegn_agent::launch::{self, Integration};
use hegn_config::Config;
use hegn_project as project;
use hegn_project::state::StateStore;
use hegn_project::{ProjectMeta, ProjectRegistry};
use hegn_security::SecurityEngine;

use super::util::cycle_value;
use super::*;

impl App {
    pub(super) fn open_global_config(&mut self) -> Vec<Effect> {
        self.show_global_config_form(None);
        Vec::new()
    }

    pub(super) fn show_global_config_form(&mut self, status: Option<String>) {
        let mut form = ConfigForm::global(self.config.clone(), Config::config_path());
        form.status = status;
        self.config_hover = None;
        self.modal = Some(Modal::Config(form));
    }

    /// Reopen the global settings modal on a specific page, e.g. after editing
    /// a harness profile from the Profiles tab.
    pub fn reopen_global_config(&mut self, page: ConfigPage, status: Option<String>) {
        self.show_global_config_form(status);
        if let Some(Modal::Config(form)) = self.modal.as_mut() {
            form.set_page(page);
        }
    }

    /// Open the `vm.toml` editor for the active VM.
    pub(super) fn open_vm_config(&mut self) -> Vec<Effect> {
        let Some(vm) = self.active_vm_summary().cloned() else {
            self.toast("select a VM first", ToastLevel::Warn);
            return Vec::new();
        };
        self.show_vm_config_form(&vm.name, None);
        Vec::new()
    }

    pub(super) fn show_vm_config_form(&mut self, name: &str, status: Option<String>) {
        let store = hegn_config::vm::VmStore::new(&self.config);
        match store.load(name) {
            Ok(vm) => {
                let mut form = ConfigForm::vm(vm, self.config.clone());
                form.status = status;
                self.config_hover = None;
                self.modal = Some(Modal::Config(form));
            }
            Err(err) => self.toast(
                format!("could not load VM config: {err:#}"),
                ToastLevel::Error,
            ),
        }
    }

    /// Persist the settings modal and apply the result. The modal stays open so
    /// the user can keep adjusting; a failed save leaves the draft intact.
    pub(super) fn save_config_form(&mut self, mut form: ConfigForm) -> Vec<Effect> {
        match form.save() {
            Some(Applied::Global(config)) => {
                let projects_root_changed = self.config.projects_root != config.projects_root;
                let endpoints_changed = self.config.endpoint_ports() != config.endpoint_ports();
                self.apply_global_config(*config);
                self.modal = Some(Modal::Config(form));
                let effects = if projects_root_changed {
                    self.toast("settings saved — rescanning projects", ToastLevel::Info);
                    vec![Effect::RefreshProjects]
                } else {
                    self.toast("settings saved", ToastLevel::Info);
                    Vec::new()
                };
                if endpoints_changed {
                    self.toast(
                        "settings saved — run `sudo hegn network setup` for the new endpoints",
                        ToastLevel::Warn,
                    );
                }
                effects
            }
            Some(Applied::Vm) => {
                self.refresh_vms();
                self.modal = Some(Modal::Config(form));
                self.toast("VM settings saved — apply to restart", ToastLevel::Info);
                Vec::new()
            }
            None => {
                self.modal = Some(Modal::Config(form));
                Vec::new()
            }
        }
    }

    /// Reload the settings modal from disk, discarding unsaved changes.
    pub(super) fn revert_config_form(&mut self, mut form: ConfigForm) -> Vec<Effect> {
        match form.kind {
            ConfigKind::Global => match Config::load() {
                Ok(config) => {
                    let projects_root_changed = self.config.projects_root != config.projects_root;
                    self.apply_global_config(config);
                    self.show_global_config_form(Some("reverted to the file on disk".into()));
                    if projects_root_changed {
                        vec![Effect::RefreshProjects]
                    } else {
                        Vec::new()
                    }
                }
                Err(err) => {
                    form.error = Some(format!("reload failed: {err:#}"));
                    self.modal = Some(Modal::Config(form));
                    Vec::new()
                }
            },
            ConfigKind::Vm => {
                match form.vm_name().map(str::to_string) {
                    Some(name) => {
                        self.show_vm_config_form(&name, Some("reverted to the file on disk".into()))
                    }
                    None => {
                        form.error = Some("VM name is missing".into());
                        self.modal = Some(Modal::Config(form));
                    }
                }
                Vec::new()
            }
        }
    }

    /// Install a saved global configuration in the running UI.
    pub(super) fn apply_global_config(&mut self, config: Config) {
        self.security_engine = SecurityEngine::new(config.security);
        self.store = StateStore::load(config.state_dir.join("state.json"));
        self.config = config;
        self.vm.vcpus = self.config.vcpus;
        self.vm.memory_mib = self.config.memory_mib;
        self.vm.virtiofs = if self.config.vm_assets_ready() {
            "configured"
        } else {
            "missing VM"
        };
        self.refresh_snapshots();
        self.refresh_vms();
    }

    /// Open the per-project settings editor for the project screen.
    pub(super) fn open_project_config(&mut self) -> Vec<Effect> {
        let Some(project) = self.open_project.clone() else {
            self.toast(
                "open a project first — its settings live in hegn.toml",
                ToastLevel::Warn,
            );
            return Vec::new();
        };
        let meta = match project::try_read_meta(&project) {
            Ok(meta) => meta,
            Err(err) => {
                self.toast(
                    format!("cannot edit project settings: {err:#}"),
                    ToastLevel::Error,
                );
                return Vec::new();
            }
        };
        let entry = self.project_entry(&project).cloned();
        self.project_meta = meta.clone();
        self.modal = Some(Modal::ProjectConfig(ProjectConfigForm::new(
            project,
            &meta,
            entry.as_ref(),
        )));
        Vec::new()
    }

    /// Change the value under the cursor in the project settings form.
    pub(super) fn cycle_project_config(&self, form: &mut ProjectConfigForm, delta: isize) {
        match form.row {
            0 => {
                let mut values = vec![
                    None,
                    Some(launch::HARNESS.to_string()),
                    Some(launch::SHELL.to_string()),
                ];
                values.extend(
                    self.config
                        .launch
                        .commands
                        .iter()
                        .map(|command| Some(command.name.clone())),
                );
                form.launch = cycle_value(&values, &form.launch, delta);
            }
            1 => {
                let values: Vec<Option<Integration>> = std::iter::once(None)
                    .chain(Integration::ALL.map(Some))
                    .collect();
                form.integration = cycle_value(&values, &form.integration, delta);
            }
            2 => {
                let values = [None, Some(true), Some(false)];
                form.auto_start = cycle_value(&values, &form.auto_start, delta);
            }
            3 if form.read_only_editable => form.read_only = !form.read_only,
            _ => {}
        }
    }

    /// Write the form values to the project's `hegn.toml`.
    pub(super) fn persist_project_config(form: &ProjectConfigForm) -> anyhow::Result<ProjectMeta> {
        // Refuse to rewrite a file that no longer parses: `read_meta` would
        // silently return defaults and wipe the user's hand-written settings.
        let mut meta = project::try_read_meta(&form.project)?;
        meta.launch = form.launch.clone();
        meta.integration = form.integration;
        meta.auto_start = form.auto_start;
        project::write_meta(&form.project, &meta)?;
        Ok(meta)
    }

    pub(super) fn apply_project_meta(&mut self, project: &Path, meta: ProjectMeta) {
        if self.open_project.as_deref() == Some(project) {
            self.project_meta = meta;
        }
    }

    /// Write the read-only export flag to the registry when the form changed it.
    ///
    /// `hegn.toml` never carries membership, so this is the only save path that
    /// touches the private registry. The change takes effect on the next start.
    pub(super) fn persist_project_read_only(
        &mut self,
        form: &ProjectConfigForm,
    ) -> anyhow::Result<()> {
        if !form.read_only_editable {
            return Ok(());
        }
        let Some(entry) = self.project_entry(&form.project) else {
            return Ok(());
        };
        if entry.read_only == form.read_only {
            return Ok(());
        }
        let name = entry.name.clone();
        let vm = entry.vm.clone();
        let mut registry = ProjectRegistry::load(&self.config.state_dir)?;
        registry.set_read_only(&name, form.read_only)?;
        self.refresh_project_entries();
        if let Some(vm) = vm {
            self.refresh_vm_members_for(&vm);
        }
        Ok(())
    }

    pub(super) fn save_project_config(&mut self, form: ProjectConfigForm) -> Vec<Effect> {
        match Self::persist_project_config(&form) {
            Ok(meta) => {
                self.apply_project_meta(&form.project, meta);
                if let Err(err) = self.persist_project_read_only(&form) {
                    let mut form = form;
                    form.error = Some(format!("could not update read-only export: {err}"));
                    self.modal = Some(Modal::ProjectConfig(form));
                    return Vec::new();
                }
                self.modal = None;
                self.toast(
                    format!(
                        "project settings saved to {}",
                        form.project.join(project::PROJECT_META_FILE).display()
                    ),
                    ToastLevel::Info,
                );
                Vec::new()
            }
            Err(err) => {
                let mut form = form;
                form.error = Some(format!("could not save hegn.toml: {err}"));
                self.modal = Some(Modal::ProjectConfig(form));
                Vec::new()
            }
        }
    }

    /// Save the settings and launch the selected command in the chosen
    /// integration (`embedded`, `external`, `tmux`, or `herdr`).
    pub(super) fn launch_project_config(&mut self, form: ProjectConfigForm) -> Vec<Effect> {
        let meta = match Self::persist_project_config(&form) {
            Ok(meta) => meta,
            Err(err) => {
                let mut form = form;
                form.error = Some(format!("could not save hegn.toml: {err}"));
                self.modal = Some(Modal::ProjectConfig(form));
                return Vec::new();
            }
        };
        self.apply_project_meta(&form.project, meta);
        if let Err(err) = self.persist_project_read_only(&form) {
            let mut form = form;
            form.error = Some(format!("could not update read-only export: {err}"));
            self.modal = Some(Modal::ProjectConfig(form));
            return Vec::new();
        }
        self.modal = None;

        let Some(vm) = self.active_vm_summary().cloned() else {
            self.toast(
                "select a VM first; the command runs inside it",
                ToastLevel::Warn,
            );
            return Vec::new();
        };
        let spec = match launch::resolve(
            &self.config,
            vm.harness,
            form.launch.as_deref(),
            form.integration,
        ) {
            Ok(spec) => spec,
            Err(err) => {
                self.toast(format!("launch failed: {err}"), ToastLevel::Error);
                return Vec::new();
            }
        };
        vec![Effect::LaunchAgent {
            spec,
            vm: vm.name,
            project: form.project,
        }]
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::test_support::*;

    fn selected_project_app(app: &mut App) -> std::path::PathBuf {
        let project = app.config.projects_root.join("demo");
        std::fs::create_dir_all(&project).unwrap();
        app.vms = vec![fake_vm(app, "rust", project.clone())];
        assign_fake_project(app, &project, "rust");
        app.projects = vec![Project {
            name: "demo".into(),
            path: project.clone(),
            git: GitSummary::default(),
            last_opened: None,
        }];
        app.visible = vec![0];
        app.selected = 0;
        app.screen = Screen::Project;
        app.open_project = Some(project.clone());
        project
    }

    #[test]
    fn project_settings_cycle_the_integration_and_save_hegn_toml() {
        let (_dir, mut app) = test_app();
        let project = selected_project_app(&mut app);

        app.handle_action(ActionId::ProjectConfig);
        assert!(matches!(app.modal, Some(Modal::ProjectConfig(_))));

        // Row 0 is the launch command; row 1 is the integration.
        app.handle_key(key(KeyCode::Down));
        for _ in 0..4 {
            app.handle_key(key(KeyCode::Right));
        }
        match &app.modal {
            Some(Modal::ProjectConfig(form)) => {
                assert_eq!(form.row, 1);
                assert_eq!(form.integration, Some(Integration::Tmux));
            }
            other => panic!("expected project config, got {other:?}"),
        }

        app.handle_key(key(KeyCode::Enter));
        assert!(app.modal.is_none(), "saving closes the form");
        let meta = project::read_meta(&project);
        assert_eq!(meta.integration, Some(Integration::Tmux));
        assert!(project.join(project::PROJECT_META_FILE).is_file());
        assert_eq!(app.project_meta.integration, Some(Integration::Tmux));
    }

    #[test]
    fn project_settings_have_no_harness_field() {
        let (_dir, mut app) = test_app();
        selected_project_app(&mut app);
        app.handle_action(ActionId::ProjectConfig);
        let Some(Modal::ProjectConfig(form)) = &app.modal else {
            panic!("expected project settings");
        };
        assert!(!form.project.join(project::PROJECT_META_FILE).exists());
        assert_eq!(ProjectConfigForm::ROWS, 4);
    }

    #[test]
    fn project_settings_toggle_the_registry_read_only_flag() {
        let (_dir, mut app) = test_app();
        let project = selected_project_app(&mut app);

        app.handle_action(ActionId::ProjectConfig);
        let Some(Modal::ProjectConfig(form)) = &app.modal else {
            panic!("expected project settings");
        };
        assert_eq!(form.vm.as_deref(), Some("rust"));
        assert!(form.read_only_editable);
        assert!(!form.read_only);

        for _ in 0..3 {
            app.handle_key(key(KeyCode::Down));
        }
        app.handle_key(key(KeyCode::Right));
        let Some(Modal::ProjectConfig(form)) = &app.modal else {
            panic!("expected project settings");
        };
        assert_eq!(form.row, 3);
        assert!(form.read_only);

        app.handle_key(key(KeyCode::Enter));
        assert!(app.modal.is_none(), "saving closes the form");
        let registry = hegn_project::ProjectRegistry::load(&app.config.state_dir).unwrap();
        assert!(registry.get("demo").unwrap().read_only);
        let raw = std::fs::read_to_string(project.join(project::PROJECT_META_FILE)).unwrap();
        assert!(
            !raw.contains("read_only"),
            "hegn.toml stays presentation-only"
        );
    }

    #[test]
    fn project_settings_leave_read_only_alone_for_unassigned_projects() {
        let (_dir, mut app) = test_app();
        let project = app.config.projects_root.join("demo");
        std::fs::create_dir_all(&project).unwrap();
        app.screen = Screen::Project;
        app.open_project = Some(project);

        app.handle_action(ActionId::ProjectConfig);
        let Some(Modal::ProjectConfig(form)) = &app.modal else {
            panic!("expected project settings");
        };
        assert!(form.vm.is_none());
        assert!(!form.read_only_editable);

        for _ in 0..3 {
            app.handle_key(key(KeyCode::Down));
        }
        app.handle_key(key(KeyCode::Right));
        let Some(Modal::ProjectConfig(form)) = &app.modal else {
            panic!("expected project settings");
        };
        assert_eq!(form.row, 3);
        assert!(
            !form.read_only,
            "an unassigned project cannot turn read-only"
        );
    }

    #[test]
    fn project_settings_open_from_the_focused_terminal() {
        let (_dir, mut app) = test_app();
        let project = app.config.projects_root.join("demo");
        std::fs::create_dir_all(&project).unwrap();
        app.screen = Screen::Project;
        app.open_project = Some(project);
        app.terminal_focus = true;
        app.terminal_mode = TerminalMode::Insert;

        app.handle_action(ActionId::ProjectConfig);
        assert!(matches!(app.modal, Some(Modal::ProjectConfig(_))));
    }

    #[test]
    fn project_settings_refuse_to_overwrite_a_malformed_hegn_toml() {
        let (_dir, mut app) = test_app();
        let project = app.config.projects_root.join("demo");
        std::fs::create_dir_all(&project).unwrap();
        let file = project.join(project::PROJECT_META_FILE);
        std::fs::write(&file, "launch = [\n").unwrap();
        app.screen = Screen::Project;
        app.open_project = Some(project);

        app.handle_action(ActionId::ProjectConfig);
        assert!(app.modal.is_none(), "the editor must not open");
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "launch = [\n");
    }

    #[test]
    fn project_settings_save_and_launch_returns_a_launch_effect() {
        let (_dir, mut app) = test_app();
        let project = selected_project_app(&mut app);
        app.attached_vm = Some("rust".into());
        app.config.launch.default = Some(launch::HARNESS.to_string());

        app.handle_action(ActionId::ProjectConfig);
        app.handle_key(key(KeyCode::Down));
        for _ in 0..4 {
            app.handle_key(key(KeyCode::Right));
        }
        let effects = app.handle_key(key(KeyCode::Char('r')));
        let [
            Effect::LaunchAgent {
                spec,
                vm,
                project: launched,
            },
        ] = effects.as_slice()
        else {
            panic!("expected one launch effect, got {effects:?}");
        };
        assert_eq!(vm, "rust");
        assert_eq!(launched, &project);
        assert_eq!(spec.integration, Integration::Tmux);
        assert_eq!(
            project::read_meta(&project).integration,
            Some(Integration::Tmux)
        );
    }

    #[test]
    fn config_menus_open_for_global_and_vm() {
        let (_dir, mut app) = test_app();
        app.handle_action(ActionId::GlobalConfig);
        match &app.modal {
            Some(Modal::Config(form)) => {
                assert_eq!(form.kind, ConfigKind::Global);
                assert_eq!(form.value(ConfigField::Harness), "none");
                assert_eq!(form.value(ConfigField::Shell), "Bash");
                assert_eq!(
                    form.value(ConfigField::ShellDir),
                    app.config.shell_dir.display().to_string()
                );
                assert!(form.selected_field().is_some());
            }
            other => panic!("expected global settings, got {other:?}"),
        }
        app.modal = None;
        let inside = app.config.vms_dir.join("demo").join("workspace");
        let project = app.config.projects_root.join("demo");
        std::fs::create_dir_all(&project).unwrap();
        app.focus = Focus::Vm;
        app.vms = vec![fake_vm(&app, "demo", inside.clone())];
        assign_fake_project(&mut app, &project, "demo");
        app.attached_vm = Some("demo".into());
        let stored = hegn_config::vm::VmConfig {
            name: "demo".into(),
            harness: None,
            primary: Some("demo".into()),
            ..hegn_config::vm::VmConfig::default()
        };
        hegn_config::vm::VmStore::new(&app.config)
            .save(&stored)
            .unwrap();
        app.handle_action(ActionId::VmConfig);
        match &app.modal {
            Some(Modal::Config(form)) => assert_eq!(form.kind, ConfigKind::Vm),
            other => panic!("expected VM settings, got {other:?}"),
        }
    }

    #[test]
    fn vm_config_requires_an_unambiguous_vm() {
        let (_dir, mut app) = test_app();
        let project = app.config.projects_root.join("demo");
        std::fs::create_dir_all(&project).unwrap();
        app.vms = vec![
            fake_vm(&app, "one", project.clone()),
            fake_vm(&app, "two", project),
        ];

        app.handle_action(ActionId::VmConfig);
        assert!(
            app.modal.is_none(),
            "the first VM in the list is not a valid target"
        );
        assert!(
            app.toast
                .as_ref()
                .is_some_and(|toast| toast.text.contains("select a VM first"))
        );

        hegn_config::vm::VmStore::new(&app.config)
            .save(&hegn_config::vm::VmConfig::from_config(
                &app.config,
                "two",
                Some(Harness::Opencode),
            ))
            .unwrap();
        app.attached_vm = Some("two".into());
        app.handle_action(ActionId::VmConfig);
        match &app.modal {
            Some(Modal::Config(form)) => {
                assert_eq!(form.kind, ConfigKind::Vm);
                assert_eq!(form.value(ConfigField::Harness), "OpenCode");
                assert_eq!(form.value(ConfigField::Shell), "Bash");
                assert_eq!(form.value(ConfigField::ShellDir), "—");
            }
            other => panic!("expected VM settings, got {other:?}"),
        }
    }

    #[test]
    fn project_vm_section_opens_vm_config_without_an_attached_console() {
        let (_dir, mut app) = test_app();
        selected_project_app(&mut app);
        hegn_config::vm::VmStore::new(&app.config)
            .save(&hegn_config::vm::VmConfig::from_config(
                &app.config,
                "rust",
                Some(Harness::Opencode),
            ))
            .unwrap();
        app.attached_vm = None;
        app.focus = Focus::Vm;
        app.handle_key(key(KeyCode::Char('e')));
        match &app.modal {
            Some(Modal::Config(form)) => {
                assert_eq!(form.kind, ConfigKind::Vm);
                assert_eq!(form.vm_name(), Some("rust"));
            }
            other => panic!("expected VM settings from the project VM section, got {other:?}"),
        }
    }

    #[test]
    fn invalid_inline_edit_keeps_the_settings_page() {
        let (dir, mut app) = test_app();
        app.handle_action(ActionId::GlobalConfig);
        let row = crate::form::row_of(ConfigKind::Global, ConfigField::SharedTag).unwrap();
        if let Some(Modal::Config(form)) = app.modal.as_mut() {
            form.path = dir.path().join("config.toml");
            assert!(form.select_row(row));
            form.activate();
        }
        assert!(matches!(
            &app.modal,
            Some(Modal::Config(form)) if form.is_editing()
        ));

        // Replace the valid tag with an invalid one, then try to switch tabs.
        for _ in 0.."hegn-prj".len() {
            app.handle_key(key(KeyCode::Backspace));
        }
        for c in "bad tag".chars() {
            app.handle_key(key(KeyCode::Char(c)));
        }
        app.config_tabs = vec![ConfigTabHit {
            rect: Rect::new(0, 0, 4, 1),
            page: ConfigPage::Profiles,
        }];
        app.handle_mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: 1,
            row: 0,
            modifiers: KeyModifiers::NONE,
        });

        match &app.modal {
            Some(Modal::Config(form)) => {
                assert_eq!(form.page(), ConfigPage::General, "the page must not change");
                assert!(form.is_editing(), "the invalid text stays editable");
                assert!(form.error.is_some());
                assert_eq!(form.value(ConfigField::SharedTag), "hegn-prj");
            }
            other => panic!("expected settings modal, got {other:?}"),
        }
    }

    #[test]
    fn saving_global_settings_applies_and_persists_them() {
        let (dir, mut app) = test_app();
        let path = dir.path().join("config.toml");
        app.handle_action(ActionId::GlobalConfig);
        if let Some(Modal::Config(form)) = app.modal.as_mut() {
            // Never write the real user config from a unit test.
            form.path = path.clone();
        }
        // The first row is the harness choice.
        app.handle_key(key(KeyCode::Right));
        let effects = app.handle_key(key(KeyCode::Char('s')));

        assert!(effects.is_empty(), "only a moved projects root rescans");
        assert_eq!(app.config.harness, Some(Harness::Opencode));
        assert_eq!(
            Config::load_from(&path).unwrap().harness,
            Some(Harness::Opencode)
        );
        assert!(matches!(
            &app.modal,
            Some(Modal::Config(form))
                if form.status.as_deref() == Some("saved") && !form.dirty()
        ));
        assert!(
            app.toast
                .as_ref()
                .is_some_and(|toast| toast.text.contains("settings saved"))
        );
    }

    #[test]
    fn reloading_vm_settings_discards_the_edit() {
        let (_dir, mut app) = test_app();
        let project = app.config.projects_root.join("demo");
        std::fs::create_dir_all(&project).unwrap();
        let inside = app.config.vms_dir.join("demo").join("workspace");
        hegn_config::vm::VmStore::new(&app.config)
            .save(&hegn_config::vm::VmConfig {
                name: "demo".into(),
                harness: None,
                vcpus: 2,
                memory_mib: 2048,
                primary: Some("demo".into()),
                ..hegn_config::vm::VmConfig::default()
            })
            .unwrap();
        app.vms = vec![fake_vm(&app, "demo", inside)];
        assign_fake_project(&mut app, &project, "demo");
        app.attached_vm = Some("demo".into());
        app.focus = Focus::Vm;

        app.handle_action(ActionId::VmConfig);
        app.handle_key(key(KeyCode::Down)); // Harness -> Shell
        app.handle_key(key(KeyCode::Down)); // Shell -> vCPUs
        app.handle_key(key(KeyCode::Right));
        assert!(matches!(
            &app.modal,
            Some(Modal::Config(form)) if form.value(ConfigField::Vcpus) == "3"
        ));

        app.handle_action(ActionId::ReloadConfig);

        match &app.modal {
            Some(Modal::Config(form)) => {
                assert_eq!(form.kind, ConfigKind::Vm);
                assert_eq!(form.value(ConfigField::Vcpus), "2");
                assert!(!form.dirty());
                assert_eq!(form.status.as_deref(), Some("reverted to the file on disk"));
            }
            other => panic!("expected VM settings, got {other:?}"),
        }
    }

    #[test]
    fn cancelling_project_settings_never_writes_hegn_toml() {
        let (_dir, mut app) = test_app();
        let project = app.config.projects_root.join("demo");
        std::fs::create_dir_all(&project).unwrap();
        app.screen = Screen::Project;
        app.open_project = Some(project.clone());

        app.handle_action(ActionId::ProjectConfig);
        app.handle_key(key(KeyCode::Down)); // launch -> integration
        app.handle_key(key(KeyCode::Right));
        app.handle_key(key(KeyCode::Esc));

        assert!(app.modal.is_none());
        assert!(
            !project.join(project::PROJECT_META_FILE).exists(),
            "an unsaved project setting must not reach disk"
        );
    }

    #[test]
    fn config_profiles_tab_opens_the_profile_editor() {
        let (_dir, mut app) = test_app();
        app.handle_action(ActionId::GlobalConfig);
        app.handle_key(key(KeyCode::Char(']')));
        match &app.modal {
            Some(Modal::Config(form)) => {
                assert_eq!(form.page(), ConfigPage::Profiles);
                assert_eq!(
                    form.selected_field(),
                    Some(ConfigField::Profile(Harness::Opencode))
                );
            }
            other => panic!("expected settings modal, got {other:?}"),
        }
        let effects = app.handle_key(key(KeyCode::Enter));
        assert!(matches!(
            effects.as_slice(),
            [Effect::OpenProfileEditor(Harness::Opencode)]
        ));
    }

    #[test]
    fn config_modal_changes_values_with_keys_and_mouse() {
        let (_dir, mut app) = test_app();
        app.handle_action(ActionId::GlobalConfig);
        let harness_row = match &app.modal {
            Some(Modal::Config(form)) => form.selected_row(),
            _ => panic!("expected settings modal"),
        };
        // The renderer has not run in this test, so install a synthetic row
        // rectangle and click it.
        app.config_rows = vec![RowHit {
            rect: Rect {
                x: 0,
                y: 0,
                width: 20,
                height: 1,
            },
            index: harness_row,
        }];
        app.handle_mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: 1,
            row: 0,
            modifiers: KeyModifiers::NONE,
        });
        match &app.modal {
            Some(Modal::Config(form)) => {
                assert_eq!(form.value(ConfigField::Harness), "OpenCode");
            }
            other => panic!("expected settings modal, got {other:?}"),
        }

        // Esc guards unsaved edits: the first press warns, the second discards.
        let effects = app.handle_key(key(KeyCode::Esc));
        assert!(effects.is_empty());
        assert!(app.modal.is_some());
        let effects = app.handle_key(key(KeyCode::Esc));
        assert!(effects.is_empty());
        assert!(app.modal.is_none());
        assert_eq!(app.config.harness, None);
    }
}
