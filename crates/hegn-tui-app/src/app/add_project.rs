//! The unified add-project modal: New, Link and Clone tabs, path completion,
//! the security hand-off for clone warnings and the clone report.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use chrono::Utc;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use hegn_project as project;
use hegn_project::{Project, ProjectEntry, ProjectKind, ProjectRegistry};
use hegn_security::Decision;
use hegn_shared::path_complete::{complete_dirs, zoxide_dirs};

use super::util::rect_contains;
use super::*;

impl App {
    pub(super) fn open_add_project(&mut self, tab: AddTab) {
        self.modal = Some(Modal::AddProject(AddProjectForm::new(tab)));
    }

    pub(super) fn handle_add_project_key(
        &mut self,
        key: KeyEvent,
        mut form: AddProjectForm,
    ) -> Vec<Effect> {
        if form.busy.is_some() {
            self.modal = Some(Modal::AddProject(form));
            return Vec::new();
        }
        if key.code == KeyCode::Esc {
            if form.suggestions_open() {
                form.clear_suggestions();
                self.modal = Some(Modal::AddProject(form));
            } else {
                self.modal = None;
            }
            return Vec::new();
        }

        let control = key.modifiers.contains(KeyModifiers::CONTROL);
        match key.code {
            KeyCode::Char(number @ '1'..='3') if tab_shortcut_allowed(&form, number) => {
                form.set_tab(match number {
                    '1' => AddTab::New,
                    '2' => AddTab::Link,
                    _ => AddTab::Clone,
                });
            }
            KeyCode::Tab => form.cycle_focus(false),
            KeyCode::BackTab => form.cycle_focus(true),
            KeyCode::Char(' ') if control => self.complete_add_path(&mut form),
            KeyCode::Char('z') if control => self.toggle_zoxide(&mut form),
            KeyCode::Left if form.focus == AddFocus::Vm => self.cycle_add_vm(&mut form, -1),
            KeyCode::Right if form.focus == AddFocus::Vm => self.cycle_add_vm(&mut form, 1),
            KeyCode::Left => form.cycle_tab(true),
            KeyCode::Right => form.cycle_tab(false),
            KeyCode::Up if form.suggestions_open() => form.move_suggestion(-1),
            KeyCode::Down if form.suggestions_open() => form.move_suggestion(1),
            KeyCode::Enter if form.suggestions_open() => {
                apply_selected_suggestion(&mut form);
            }
            KeyCode::Enter => return self.submit_add_project(form),
            KeyCode::Char(' ') if form.focus == AddFocus::Vm => self.cycle_add_vm(&mut form, 1),
            _ => self.edit_add_form(&mut form, key),
        }
        self.modal = Some(Modal::AddProject(form));
        Vec::new()
    }

    fn edit_add_form(&mut self, form: &mut AddProjectForm, key: KeyEvent) {
        let was_open = form.suggestions_open();
        let control = key.modifiers.contains(KeyModifiers::CONTROL);
        match form.focus {
            AddFocus::Name => match key.code {
                KeyCode::Char(c) if !control && !key.modifiers.contains(KeyModifiers::ALT) => {
                    form.name.push(c);
                    form.name_touched = true;
                }
                KeyCode::Backspace => {
                    form.name.pop();
                    form.name_touched = true;
                }
                KeyCode::Char('u') if control => {
                    form.name.clear();
                    form.name_touched = true;
                }
                _ => {}
            },
            AddFocus::Path => {
                edit_text(&mut form.path, key);
                if !form.name_touched
                    && let Some(name) = name_from_path(&form.path)
                {
                    form.name = name;
                }
                if was_open {
                    self.refresh_path_suggestions(form);
                }
            }
            AddFocus::Url => {
                edit_text(&mut form.url, key);
                if !form.name_touched {
                    form.name = project::derive_name(&form.url).unwrap_or_default();
                }
            }
            AddFocus::Vm | AddFocus::Submit => {}
        }
    }

    fn refresh_path_suggestions(&self, form: &mut AddProjectForm) {
        if form.zoxide_mode {
            let cached = self.zoxide_cache.clone().flatten();
            if let Some(paths) = cached {
                apply_zoxide(form, &paths);
            }
            return;
        }
        let completion = complete_dirs(&form.path, 8);
        form.suggestions = completion.items;
        form.suggestion_cursor = (!form.suggestions.is_empty()).then_some(0);
    }

    pub(super) fn complete_add_path(&self, form: &mut AddProjectForm) {
        if form.focus != AddFocus::Path {
            return;
        }
        if form.zoxide_mode {
            if let Some(paths) = self.zoxide_cache.clone().flatten() {
                apply_zoxide(form, &paths);
            } else {
                form.error = Some("zoxide not installed".into());
            }
            return;
        }
        let completion = complete_dirs(&form.path, 8);
        if completion.items.is_empty() {
            form.error = Some("no matching directories".into());
            form.clear_suggestions();
            return;
        }
        if completion.common.len() > form.path.len() {
            form.path = completion.common;
        }
        form.suggestions = completion.items;
        form.suggestion_cursor = Some(0);
        form.error = None;
    }

    pub(super) fn toggle_zoxide(&mut self, form: &mut AddProjectForm) {
        if form.focus != AddFocus::Path {
            return;
        }
        if form.zoxide_mode {
            form.zoxide_mode = false;
            form.clear_suggestions();
            form.error = None;
            return;
        }
        if self.zoxide_cache.is_none() {
            self.zoxide_cache = Some(zoxide_dirs("", usize::MAX));
        }
        match self.zoxide_cache.clone().flatten() {
            Some(paths) => {
                form.zoxide_mode = true;
                form.error = None;
                apply_zoxide(form, &paths);
            }
            None => {
                form.zoxide_mode = false;
                form.error = Some("zoxide not installed".into());
            }
        }
    }

    pub(super) fn cycle_add_vm(&self, form: &mut AddProjectForm, delta: isize) {
        let mut choices: Vec<Option<String>> = vec![None];
        choices.extend(self.vms.iter().map(|vm| Some(vm.name.clone())));
        let current = choices
            .iter()
            .position(|choice| choice == &form.vm)
            .unwrap_or(0);
        let len = choices.len() as isize;
        form.vm = choices[(current as isize + delta).rem_euclid(len) as usize].clone();
    }

    /// Mouse click inside the add-project modal: a field row takes focus, the
    /// VM row steps on its outer thirds, and suggestion rows select (a double
    /// click applies the path just like `Enter`).
    pub(super) fn click_add_project(&mut self, pos: (u16, u16)) -> Vec<Effect> {
        let field = self
            .modal_fields
            .iter()
            .find(|hit| rect_contains(hit.rect, pos))
            .copied();
        let row = self
            .modal_rows
            .iter()
            .find(|hit| rect_contains(hit.rect, pos))
            .copied();
        let Some(Modal::AddProject(mut form)) = self.modal.take() else {
            return Vec::new();
        };
        if form.busy.is_some() {
            self.modal = Some(Modal::AddProject(form));
            return Vec::new();
        }
        if let Some(hit) = field {
            let focus = form
                .fields()
                .get(hit.index)
                .copied()
                .unwrap_or(AddFocus::Name);
            if focus == AddFocus::Vm {
                // Left third steps back, middle focuses, right third steps on.
                let third = (hit.rect.width / 3).max(1);
                let offset = pos.0.saturating_sub(hit.rect.x);
                if offset < third {
                    self.cycle_add_vm(&mut form, -1);
                } else if offset >= hit.rect.width.saturating_sub(third) {
                    self.cycle_add_vm(&mut form, 1);
                }
                form.focus = AddFocus::Vm;
            } else {
                form.focus = focus;
                form.clear_suggestions();
                form.error = None;
            }
        } else if let Some(hit) = row {
            form.suggestion_cursor = Some(hit.index);
            form.error = None;
            if self.is_double_click(format!("add-suggestion:{}", hit.index)) {
                apply_selected_suggestion(&mut form);
            }
        }
        self.modal = Some(Modal::AddProject(form));
        Vec::new()
    }

    pub(super) fn submit_add_project(&mut self, mut form: AddProjectForm) -> Vec<Effect> {
        match form.tab {
            AddTab::New => {
                let name = form.name.trim().to_string();
                if name.is_empty() {
                    form.error = Some("enter a project name".into());
                    self.modal = Some(Modal::AddProject(form));
                    return Vec::new();
                }
                let template = self.config.templates_dir.join("AGENTS.md");
                let template = template.is_file().then_some(template);
                match project::create_project(
                    &self.config.projects_root,
                    &name,
                    template.as_deref(),
                    self.config.harness,
                ) {
                    Ok(path) => self.finish_added_project(form, &name, path),
                    Err(err) => {
                        form.error = Some(err.to_string());
                        self.modal = Some(Modal::AddProject(form));
                        Vec::new()
                    }
                }
            }
            AddTab::Link => {
                let path = form.path.trim().to_string();
                if path.is_empty() {
                    form.error = Some("enter the path of an existing directory".into());
                    self.modal = Some(Modal::AddProject(form));
                    return Vec::new();
                }
                let name = {
                    let name = form.name.trim();
                    (!name.is_empty()).then_some(name)
                };
                match hegn_project::import_project_for_config(&self.config, Path::new(&path), name)
                {
                    Ok(link) => {
                        let loaded = Project::load(link.clone());
                        let name = loaded.name.clone();
                        self.finish_added_project(form, &name, link)
                    }
                    Err(err) => {
                        form.error = Some(err.to_string());
                        self.modal = Some(Modal::AddProject(form));
                        Vec::new()
                    }
                }
            }
            AddTab::Clone => {
                let url = form.url.trim().to_string();
                if url.is_empty() {
                    form.error = Some("enter a clone URL".into());
                    self.modal = Some(Modal::AddProject(form));
                    return Vec::new();
                }
                let name = form.name.trim().to_string();
                let name = if name.is_empty() {
                    match project::derive_name(&url) {
                        Some(name) => name,
                        None => {
                            form.error = Some("cannot derive a name from the URL".into());
                            self.modal = Some(Modal::AddProject(form));
                            return Vec::new();
                        }
                    }
                } else {
                    name
                };
                form.name = name.clone();
                let plan = match project::plan_clone(
                    &self.config.projects_root,
                    &url,
                    &name,
                    &self.security_engine,
                ) {
                    Ok(plan) => plan,
                    Err(err) => {
                        form.error = Some(err.to_string());
                        self.modal = Some(Modal::AddProject(form));
                        return Vec::new();
                    }
                };
                if plan.inspection.decision == Decision::Block {
                    form.error = Some("clone blocked by the security policy".into());
                    self.modal = Some(Modal::AddProject(form));
                    return Vec::new();
                }
                if plan.inspection.decision == Decision::Warn {
                    let prompt = SecurityPrompt {
                        command: format!(
                            "git clone -- {} {}",
                            hegn_project::redact_clone_url(&url),
                            plan.target.display()
                        ),
                        project: self.config.projects_root.clone(),
                        inspection: plan.inspection.clone(),
                        error: None,
                        scroll: 0,
                    };
                    self.pending_clone = Some((plan, form));
                    self.modal = Some(Modal::Security(prompt));
                    return Vec::new();
                }
                form.busy = Some("clone".into());
                self.clone_modal = Some(form.clone());
                self.clone_started = Some(std::time::Instant::now());
                self.modal = Some(Modal::AddProject(form));
                vec![Effect::CloneProject(plan)]
            }
        }
    }

    fn finish_added_project(
        &mut self,
        form: AddProjectForm,
        name: &str,
        path: PathBuf,
    ) -> Vec<Effect> {
        let loaded = Project::load(path.clone());
        self.add_project(loaded);
        let mut effects = Vec::new();
        if let Err(err) = self.register_project_path(name, &path) {
            self.show_error("project registration failed", err.to_string());
            return effects;
        }
        if let Some(vm) = form.vm.clone() {
            effects.push(Effect::AssignProject {
                project: name.to_string(),
                path,
                vm,
                read_only: false,
            });
        } else {
            self.toast(format!("added {name}"), ToastLevel::Info);
        }
        effects
    }

    pub fn finish_clone(&mut self, path: PathBuf, report: project::RepoReport) {
        let tracked = self.clone_modal.take();
        self.clone_started = None;
        let name = path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| path.display().to_string());
        let truncation = report.truncation_warning();
        let owns_modal = matches!(
            &self.modal,
            Some(Modal::AddProject(form)) if form.busy.as_deref() == Some("clone")
        );
        if !owns_modal {
            // The user opened another modal while the clone ran; never replace
            // it. Keep the result discoverable instead of stealing focus.
            let message = match &truncation {
                Some(warning) => format!(
                    "clone {name} is ready at {}; {warning}; press c to add it",
                    path.display()
                ),
                None => format!(
                    "clone {name} is ready at {}; press c to add it",
                    path.display()
                ),
            };
            let level = if truncation.is_some() {
                ToastLevel::Warn
            } else {
                ToastLevel::Info
            };
            self.toast(message, level);
            return;
        }
        let vm = tracked
            .and_then(|form| form.vm)
            .or_else(|| match &self.modal {
                Some(Modal::AddProject(form)) => form.vm.clone(),
                _ => None,
            });
        // An incomplete scan is never silently reassuring: the toast stays
        // visible even if the report modal is dismissed or loses focus.
        if let Some(warning) = truncation {
            self.toast(format!("clone {name}: {warning}"), ToastLevel::Warn);
        }
        self.modal = Some(Modal::CloneReport(CloneReportModal {
            name,
            path,
            vm,
            report,
            scroll: 0,
        }));
    }

    pub fn fail_clone(&mut self, err: String) {
        let tracked = self.clone_modal.take();
        self.clone_started = None;
        let owns_modal = matches!(
            &self.modal,
            Some(Modal::AddProject(form)) if form.busy.as_deref() == Some("clone")
        );
        if !owns_modal {
            self.toast(format!("clone failed: {err}"), ToastLevel::Error);
            return;
        }
        let mut form = match self.modal.take() {
            Some(Modal::AddProject(form)) => form,
            _ => tracked.unwrap_or_else(|| AddProjectForm::new(AddTab::Clone)),
        };
        form.busy = None;
        form.error = Some(err);
        self.modal = Some(Modal::AddProject(form));
    }

    pub(super) fn handle_clone_report_key(
        &mut self,
        key: KeyEvent,
        mut modal: CloneReportModal,
    ) -> Vec<Effect> {
        match key.code {
            KeyCode::Char('d') => self.delete_clone_report(modal),
            KeyCode::Esc | KeyCode::Enter => self.accept_clone_report(modal),
            KeyCode::Char('j') | KeyCode::Down => {
                modal.scroll = modal.scroll.saturating_add(1);
                self.modal = Some(Modal::CloneReport(modal));
                Vec::new()
            }
            KeyCode::Char('k') | KeyCode::Up => {
                modal.scroll = modal.scroll.saturating_sub(1);
                self.modal = Some(Modal::CloneReport(modal));
                Vec::new()
            }
            _ => {
                self.modal = Some(Modal::CloneReport(modal));
                Vec::new()
            }
        }
    }

    fn accept_clone_report(&mut self, modal: CloneReportModal) -> Vec<Effect> {
        if let Err(err) = self.register_project_path(&modal.name, &modal.path) {
            self.show_error("project registration failed", err.to_string());
            return Vec::new();
        }
        self.add_project(Project::load(modal.path.clone()));
        if let Some(vm) = modal.vm.clone() {
            self.toast(
                format!("kept {} · assigning to {vm}…", modal.name),
                ToastLevel::Info,
            );
            return vec![Effect::AssignProject {
                project: modal.name,
                path: modal.path,
                vm,
                read_only: false,
            }];
        }
        self.toast(format!("kept clone {}", modal.name), ToastLevel::Info);
        Vec::new()
    }

    fn delete_clone_report(&mut self, modal: CloneReportModal) -> Vec<Effect> {
        let root = self.config.projects_root.clone();
        if modal.path.parent() != Some(root.as_path()) {
            self.show_error(
                "could not delete the clone",
                format!(
                    "{} is not a direct child of the projects root",
                    modal.path.display()
                ),
            );
            return Vec::new();
        }
        match std::fs::symlink_metadata(&modal.path) {
            Ok(metadata) if metadata.file_type().is_dir() => {}
            Ok(_) => {
                self.show_error(
                    "could not delete the clone",
                    format!("{} is not a directory", modal.path.display()),
                );
                return Vec::new();
            }
            Err(err) => {
                self.show_error("could not delete the clone", err.to_string());
                return Vec::new();
            }
        }
        match std::fs::remove_dir_all(&modal.path) {
            Ok(()) => {
                self.toast(format!("deleted clone {}", modal.name), ToastLevel::Warn);
            }
            Err(err) => {
                self.show_error("could not delete the clone", err.to_string());
            }
        }
        Vec::new()
    }

    fn register_project_path(&mut self, name: &str, path: &Path) -> Result<()> {
        let name = hegn_config::validate::validate_project_name(name)?.to_string();
        let canonical = path
            .canonicalize()
            .with_context(|| format!("failed to resolve {}", path.display()))?;
        let mut registry = ProjectRegistry::load(&self.config.state_dir)?;
        if let Some(existing) = registry.get(&name)
            && existing.path != canonical
        {
            bail!(
                "a different project named '{}' is already registered at {}",
                name,
                existing.path.display()
            );
        }
        let entry = registry
            .get(&name)
            .cloned()
            .unwrap_or_else(|| ProjectEntry {
                name: name.clone(),
                path: canonical,
                vm: None,
                read_only: false,
                kind: ProjectKind::External,
                parent: None,
                managed: false,
                hidden: false,
                created_at: Utc::now(),
            });
        registry.upsert(entry)?;
        self.refresh_project_entries();
        Ok(())
    }
}

/// Move the selected path suggestion into the form and close the list, exactly
/// like `Enter` on an open suggestion list.
fn apply_selected_suggestion(form: &mut AddProjectForm) {
    if let Some(path) = form.selected_suggestion() {
        form.path = path.display().to_string();
        form.clear_suggestions();
        form.error = None;
    }
}

/// Number keys select tabs only when they cannot be part of a typed value.
///
/// Otherwise a repository name or path containing `1`, `2` or `3` would switch
/// tabs in the middle of typing. `←`/`→` always switch tabs from these fields.
fn tab_shortcut_allowed(form: &AddProjectForm, number: char) -> bool {
    let text_is_empty = match form.focus {
        AddFocus::Name => form.name.is_empty(),
        AddFocus::Path => form.path.is_empty(),
        AddFocus::Url => form.url.is_empty(),
        AddFocus::Vm | AddFocus::Submit => true,
    };
    if !text_is_empty {
        return false;
    }
    matches!(number, '1' | '2' | '3')
}

fn edit_text(field: &mut String, key: KeyEvent) {
    match key.code {
        KeyCode::Char(c)
            if !key.modifiers.contains(KeyModifiers::CONTROL)
                && !key.modifiers.contains(KeyModifiers::ALT) =>
        {
            if field.len() < 4096 {
                field.push(c);
            }
        }
        KeyCode::Backspace => {
            field.pop();
        }
        KeyCode::Char('u') if key.modifiers.contains(KeyModifiers::CONTROL) => {
            field.clear();
        }
        _ => {}
    }
}

fn name_from_path(path: &str) -> Option<String> {
    let path = path.trim().trim_end_matches('/');
    let segment = path.rsplit('/').next()?;
    let segment = segment.strip_suffix(".git").unwrap_or(segment);
    hegn_config::validate::validate_project_name(segment)
        .ok()
        .map(str::to_string)
}

fn apply_zoxide(form: &mut AddProjectForm, paths: &[PathBuf]) {
    let query = form.path.to_lowercase();
    let items: Vec<PathBuf> = paths
        .iter()
        .filter(|path| path.to_string_lossy().to_lowercase().contains(&query))
        .take(8)
        .cloned()
        .collect();
    if items.is_empty() {
        form.error = Some("no zoxide match".into());
        form.clear_suggestions();
        return;
    }
    form.suggestions = items;
    form.suggestion_cursor = Some(0);
    form.error = None;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::test_support::*;

    fn clone_form() -> AddProjectForm {
        let mut form = AddProjectForm::new(AddTab::Clone);
        form.busy = Some("clone".into());
        form.vm = Some("rust".into());
        form
    }

    #[test]
    fn clone_completion_never_replaces_an_unrelated_modal() {
        let (_dir, mut app) = test_app();
        let path = app.config.projects_root.join("demo");
        std::fs::create_dir_all(&path).unwrap();

        app.modal = Some(Modal::Help(HelpState::default()));
        app.clone_modal = Some(clone_form());
        app.finish_clone(path, project::RepoReport::default());
        assert!(
            matches!(app.modal, Some(Modal::Help(_))),
            "a finished clone must not steal the help modal"
        );
        assert!(
            app.toast
                .as_ref()
                .is_some_and(|toast| toast.text.contains("is ready")),
            "the result stays discoverable as a toast"
        );

        app.modal = Some(Modal::Help(HelpState::default()));
        app.clone_modal = Some(clone_form());
        app.fail_clone("no network".into());
        assert!(
            matches!(app.modal, Some(Modal::Help(_))),
            "a failed clone must not steal the help modal"
        );
        assert!(
            app.toast
                .as_ref()
                .is_some_and(|toast| toast.text.contains("clone failed"))
        );
    }

    #[test]
    fn truncated_clone_report_raises_a_warning_toast() {
        let (_dir, mut app) = test_app();
        let path = app.config.projects_root.join("demo");
        std::fs::create_dir_all(&path).unwrap();

        app.modal = Some(Modal::AddProject(clone_form()));
        app.clone_modal = Some(clone_form());
        app.finish_clone(
            path,
            project::RepoReport {
                truncated: true,
                entries_scanned: 100_000,
                ..project::RepoReport::default()
            },
        );
        assert!(
            matches!(app.modal, Some(Modal::CloneReport(_))),
            "the report modal still opens"
        );
        let toast = app.toast.as_ref().expect("a truncated scan raises a toast");
        assert_eq!(toast.level, ToastLevel::Warn);
        assert!(
            toast
                .text
                .contains("scan stopped after 100000 entries; the list is incomplete"),
            "{}",
            toast.text
        );
    }

    #[test]
    fn clone_completion_updates_the_modal_it_owns() {
        let (_dir, mut app) = test_app();
        let path = app.config.projects_root.join("demo");
        std::fs::create_dir_all(&path).unwrap();

        app.modal = Some(Modal::AddProject(clone_form()));
        app.clone_modal = Some(clone_form());
        app.finish_clone(path, project::RepoReport::default());
        match &app.modal {
            Some(Modal::CloneReport(modal)) => assert_eq!(modal.vm.as_deref(), Some("rust")),
            other => panic!("expected the clone report, got {other:?}"),
        }

        app.modal = Some(Modal::AddProject(clone_form()));
        app.clone_modal = Some(clone_form());
        app.fail_clone("no network".into());
        match &app.modal {
            Some(Modal::AddProject(form)) => {
                assert!(form.busy.is_none());
                assert_eq!(form.error.as_deref(), Some("no network"));
            }
            other => panic!("expected the clone form, got {other:?}"),
        }
    }
}
