//! Mouse handling: footer clicks, row selection, scrolling and scrollbar drags.

use std::time::{Duration, Instant};

use crossterm::event::{MouseButton, MouseEvent, MouseEventKind};
use ratatui::layout::Rect;

use crate::form::FormOutcome;
use hegn_project::ForkMode;

use super::util::rect_contains;
use super::*;

/// Maximum delay between two clicks on the same row to count as a double click.
const DOUBLE_CLICK: Duration = Duration::from_millis(450);

/// Which side of a clickable row a click landed on: -1 for the left third, 1
/// for the right third and 0 for the middle. Stepper fields use this to change
/// their value without extra arrow hit targets.
fn field_step(rect: Rect, x: u16) -> i8 {
    let third = (rect.width / 3).max(1);
    if x < rect.x.saturating_add(third) {
        -1
    } else if x >= rect.x.saturating_add(rect.width.saturating_sub(third)) {
        1
    } else {
        0
    }
}

impl App {
    /// Mouse handling for footer clicks, row selection and scrolling.
    pub fn handle_mouse(&mut self, mouse: MouseEvent) -> Vec<Effect> {
        let effects = self.handle_mouse_inner(mouse);
        self.flush_pending_completions_prompt(&effects);
        effects
    }

    fn handle_mouse_inner(&mut self, mouse: MouseEvent) -> Vec<Effect> {
        match mouse.kind {
            MouseEventKind::Moved => {
                let pos = (mouse.column, mouse.row);
                self.hovered = self
                    .footer_hits
                    .iter()
                    .find(|hit| rect_contains(hit.rect, pos))
                    .map(|hit| hit.action);
                self.config_hover = self
                    .config_rows
                    .iter()
                    .find(|row| rect_contains(row.rect, pos))
                    .map(|row| row.index);
                self.scroll_hover = self.scroll_dragging
                    || self
                        .modal_scroll
                        .is_some_and(|hit| rect_contains(hit.rect, pos));
                Vec::new()
            }
            MouseEventKind::ScrollUp => {
                self.scroll_at((mouse.column, mouse.row), -1);
                Vec::new()
            }
            MouseEventKind::ScrollDown => {
                self.scroll_at((mouse.column, mouse.row), 1);
                Vec::new()
            }
            MouseEventKind::Drag(MouseButton::Left) => {
                if self.scroll_dragging {
                    self.scroll_hover = true;
                    self.jump_modal_scroll(mouse.row);
                }
                Vec::new()
            }
            MouseEventKind::Up(MouseButton::Left) => {
                self.scroll_dragging = false;
                Vec::new()
            }
            MouseEventKind::Down(MouseButton::Left) => {
                let pos = (mouse.column, mouse.row);
                if let Some(hit) = self
                    .footer_hits
                    .iter()
                    .find(|hit| rect_contains(hit.rect, pos))
                    .copied()
                {
                    return self.handle_action(hit.action);
                }
                if let Some(hit) = self.modal_scroll
                    && rect_contains(hit.rect, pos)
                {
                    self.scroll_dragging = true;
                    self.scroll_hover = true;
                    self.jump_modal_scroll(pos.1);
                    return Vec::new();
                }
                if matches!(self.modal, Some(Modal::Palette(_))) {
                    if let Some(row) = self
                        .config_rows
                        .iter()
                        .find(|row| rect_contains(row.rect, pos))
                        .copied()
                    {
                        if let Some(Modal::Palette(state)) = self.modal.as_mut() {
                            state.cursor = row.index;
                        }
                        return self.run_palette_entry();
                    }
                    return Vec::new();
                }
                if matches!(self.modal, Some(Modal::Config(_))) {
                    return self.click_config_row(pos);
                }
                if matches!(self.modal, Some(Modal::AddProject(_))) {
                    return self.click_add_project(pos);
                }
                if matches!(self.modal, Some(Modal::CreateVm(_))) {
                    return self.click_create_vm(pos);
                }
                if matches!(self.modal, Some(Modal::AssignProject(_))) {
                    return self.click_assign_project(pos);
                }
                if matches!(self.modal, Some(Modal::ForkWorkspace(_))) {
                    return self.click_fork_workspace(pos);
                }
                if matches!(self.modal, Some(Modal::Quit(_))) {
                    return self.click_quit(pos);
                }
                if matches!(self.modal, Some(Modal::ProjectConfig(_))) {
                    return self.click_project_config(pos);
                }
                if matches!(self.modal, Some(Modal::Help(_))) {
                    return self.click_help(pos);
                }
                // Every remaining modal consumes its clicks: nothing behind the
                // overlay may react to a pointer that missed an interactive row.
                if self.modal.is_some() {
                    return Vec::new();
                }
                if self
                    .terminal_strip_hit
                    .is_some_and(|rect| rect_contains(rect, pos))
                {
                    return self.open_terminal();
                }
                if self
                    .terminal_hit
                    .is_some_and(|rect| rect_contains(rect, pos))
                {
                    self.project_view = ProjectView::Split;
                    self.terminal_focus = true;
                    self.terminal_mode = TerminalMode::Normal;
                    return Vec::new();
                }
                if let Some(row) = self
                    .project_rows
                    .iter()
                    .find(|row| rect_contains(row.rect, pos))
                    .copied()
                {
                    self.focus = Focus::Projects;
                    self.selected = row.index;
                    self.refresh_vm_filter();
                    let key = self
                        .selected_project()
                        .map(|project| format!("project:{}", project.path.display()))
                        .unwrap_or_default();
                    if self.is_double_click(key) {
                        return self.open_selected();
                    }
                }
                if let Some(row) = self
                    .dashboard_vm_rows
                    .iter()
                    .find(|row| rect_contains(row.rect, pos))
                    .copied()
                {
                    self.focus = Focus::Vms;
                    self.dashboard_vm_selected = row.index;
                    let key = self
                        .vms
                        .get(row.index)
                        .map(|vm| format!("vm:{}", vm.name))
                        .unwrap_or_default();
                    if self.is_double_click(key)
                        && let Some(vm) = self.vms.get(row.index).map(|vm| vm.name.clone())
                    {
                        return self.open_vm_screen(vm);
                    }
                }
                if let Some(row) = self
                    .vm_member_rows
                    .iter()
                    .find(|row| rect_contains(row.rect, pos))
                    .copied()
                {
                    self.focus = Focus::Projects;
                    self.vm_member_selected = row.index;
                    let key = self
                        .vm_members
                        .get(row.index)
                        .map(|member| format!("member:{}", member.path.display()))
                        .unwrap_or_default();
                    if self.is_double_click(key) {
                        return self.open_project_via_member(row.index);
                    }
                }
                if let Some(row) = self
                    .snapshot_rows
                    .iter()
                    .find(|row| rect_contains(row.rect, pos))
                    .copied()
                {
                    self.focus = Focus::Snapshots;
                    if self.screen == Screen::Project {
                        self.project_snapshot_selected = row.index;
                    } else if self.screen == Screen::Vm {
                        self.vm_snapshot_selected = row.index;
                    } else {
                        self.selected_snapshot = row.index;
                    }
                    let key = format!("snapshot:{:?}:{}", self.screen, row.index);
                    if self.is_double_click(key) {
                        return self.confirm_restore_snapshot();
                    }
                }
                if let Some(hit) = self
                    .section_hits
                    .iter()
                    .find(|hit| rect_contains(hit.rect, pos))
                    .copied()
                {
                    self.screen = Screen::Project;
                    self.focus = hit.section.focus();
                    self.project_view = ProjectView::Split;
                    self.terminal_focus = false;
                    let key = format!("section:{}", hit.section.number());
                    if self.is_double_click(key) {
                        return match hit.section {
                            crate::app::ProjectSection::Vm => self.attach_project_vm(),
                            crate::app::ProjectSection::Snapshots => {
                                self.confirm_restore_snapshot()
                            }
                            _ => Vec::new(),
                        };
                    }
                }
                if let Some(hit) = self
                    .vm_section_hits
                    .iter()
                    .find(|hit| rect_contains(hit.rect, pos))
                    .copied()
                {
                    self.focus = hit.section.focus();
                    let key = format!("vmsection:{}", hit.section.number());
                    if self.is_double_click(key) {
                        return match hit.section {
                            crate::app::VmSection::Projects => {
                                self.open_project_via_member(self.vm_member_selected)
                            }
                            crate::app::VmSection::Snapshots => self.confirm_restore_snapshot(),
                            crate::app::VmSection::Tools => self.attach_active_vm_ssh(),
                            crate::app::VmSection::Health => Vec::new(),
                        };
                    }
                }
                if let Some(hit) = self
                    .dashboard_panes
                    .iter()
                    .find(|hit| rect_contains(hit.rect, pos))
                    .copied()
                {
                    self.focus = hit.pane;
                }
                Vec::new()
            }
            _ => Vec::new(),
        }
    }

    /// True when the same logical row was clicked twice inside the window.
    pub(super) fn is_double_click(&mut self, key: String) -> bool {
        let now = Instant::now();
        let double = self.last_click.as_ref().is_some_and(|(at, previous)| {
            previous == &key && now.duration_since(*at) < DOUBLE_CLICK
        });
        self.last_click = Some((now, key));
        double
    }

    /// Wheel routing: a modal scrolls itself, a project terminal scrolls its
    /// buffer, and any other pane under the pointer becomes focused and moves
    /// its own selection.
    fn scroll_at(&mut self, pos: (u16, u16), delta: isize) {
        if let Some(Modal::Config(form)) = self.modal.as_mut() {
            form.select_delta(delta);
            return;
        }
        if let Some(Modal::CreateVm(form)) = self.modal.as_mut() {
            if delta < 0 {
                form.config_cursor = form.config_cursor.saturating_sub(1);
            } else {
                form.config_cursor =
                    (form.config_cursor + 1).min(form.configs.len().saturating_sub(1));
            }
            return;
        }
        if let Some(Modal::AssignProject(form)) = self.modal.as_mut() {
            form.cycle(delta.signum());
            return;
        }
        if let Some(Modal::Palette(state)) = self.modal.as_mut() {
            let len = state.actions().len();
            if delta < 0 {
                state.cursor = state.cursor.saturating_sub(1);
            } else if len > 0 && state.cursor + 1 < len {
                state.cursor += 1;
            }
            state.clamp();
            return;
        }
        if self.modal.is_some() {
            self.scroll_modal(delta * 3);
            return;
        }
        if self.screen == Screen::Project
            && self
                .terminal_hit
                .is_some_and(|rect| rect_contains(rect, pos))
        {
            if delta < 0 {
                self.scroll = self.scroll.saturating_add(3).min(self.terminal.len());
            } else {
                self.scroll = self.scroll.saturating_sub(3);
            }
            return;
        }
        if let Some(hit) = self
            .dashboard_panes
            .iter()
            .find(|hit| rect_contains(hit.rect, pos))
            .copied()
        {
            self.focus = hit.pane;
        } else if let Some(hit) = self
            .section_hits
            .iter()
            .find(|hit| rect_contains(hit.rect, pos))
            .copied()
        {
            self.focus = hit.section.focus();
        } else if let Some(hit) = self
            .vm_section_hits
            .iter()
            .find(|hit| rect_contains(hit.rect, pos))
            .copied()
        {
            self.focus = hit.section.focus();
        }
        self.select_next(delta);
    }

    fn open_project_via_member(&mut self, index: usize) -> Vec<Effect> {
        let Some(member) = self.vm_members.get(index).cloned() else {
            return Vec::new();
        };
        self.open_project_path(member.path);
        self.attach_project_vm()
    }

    /// Click inside the settings modal: steppers change a value, a row click
    /// selects and activates it (toggle, cycle, step or inline edit).
    pub(super) fn click_config_row(&mut self, pos: (u16, u16)) -> Vec<Effect> {
        let tab = self
            .config_tabs
            .iter()
            .find(|hit| rect_contains(hit.rect, pos))
            .map(|hit| hit.page);
        if let Some(page) = tab
            && let Some(Modal::Config(form)) = self.modal.as_mut()
        {
            form.set_page(page);
            return Vec::new();
        }
        let stepper = self
            .config_steppers
            .iter()
            .find(|hit| rect_contains(hit.rect, pos))
            .copied();
        let row = self
            .config_rows
            .iter()
            .find(|row| rect_contains(row.rect, pos))
            .copied();
        let outcome = {
            let Some(Modal::Config(form)) = self.modal.as_mut() else {
                return Vec::new();
            };
            if let Some(stepper) = stepper {
                form.adjust_field(stepper.field, stepper.step);
                return Vec::new();
            }
            if let Some(row) = row
                && form.select_row(row.index)
            {
                form.click()
            } else {
                FormOutcome::Stay
            }
        };
        match outcome {
            FormOutcome::OpenProfile(harness) => {
                self.modal = None;
                vec![Effect::OpenProfileEditor(harness)]
            }
            _ => Vec::new(),
        }
    }

    /// Click inside the create-VM form: a field row moves the focus, and the
    /// left or right third of a stepper field changes its value. A config row
    /// selects and toggles that config. Double clicks never submit.
    pub(super) fn click_create_vm(&mut self, pos: (u16, u16)) -> Vec<Effect> {
        let field = self
            .modal_fields
            .iter()
            .find(|hit| rect_contains(hit.rect, pos))
            .map(|hit| (hit.index, hit.rect));
        let config = self
            .modal_rows
            .iter()
            .find(|hit| rect_contains(hit.rect, pos))
            .map(|hit| hit.index);
        let Some(Modal::CreateVm(form)) = self.modal.as_mut() else {
            return Vec::new();
        };
        if let Some((index, rect)) = field {
            form.focus = match index {
                0 => CreateVmFocus::Name,
                1 => CreateVmFocus::Harness,
                2 => CreateVmFocus::Shell,
                3 => CreateVmFocus::Vcpus,
                _ => CreateVmFocus::Memory,
            };
            let step = field_step(rect, pos.0);
            match (form.focus, step) {
                (CreateVmFocus::Harness, step) if step != 0 => {
                    form.harness = cycle_optional_harness(form.harness, step);
                }
                (CreateVmFocus::Shell, step) if step != 0 => {
                    form.shell = cycle_shell(form.shell, step);
                }
                (CreateVmFocus::Vcpus, step) if step < 0 => {
                    form.vcpus = form.vcpus.saturating_sub(1).max(1);
                }
                (CreateVmFocus::Vcpus, step) if step > 0 => {
                    form.vcpus = form.vcpus.saturating_add(1).min(32);
                }
                (CreateVmFocus::Memory, step) if step < 0 => {
                    form.memory_mib = form.memory_mib.saturating_sub(256).max(128);
                }
                (CreateVmFocus::Memory, step) if step > 0 => {
                    form.memory_mib = form.memory_mib.saturating_add(256).min(262_144);
                }
                _ => {}
            }
        } else if let Some(index) = config
            && form.configs.get(index).is_some()
        {
            form.focus = CreateVmFocus::Configs;
            form.config_cursor = index;
            if let Some(config) = form.configs.get_mut(index) {
                config.selected = !config.selected;
            }
        }
        Vec::new()
    }

    /// Click inside the assign-project prompt: choose a candidate (a double
    /// click submits it) or toggle the read-only option.
    pub(super) fn click_assign_project(&mut self, pos: (u16, u16)) -> Vec<Effect> {
        let Some(Modal::AssignProject(mut form)) = self.modal.take() else {
            return Vec::new();
        };
        let Some(row) = self
            .modal_rows
            .iter()
            .find(|hit| rect_contains(hit.rect, pos))
            .copied()
        else {
            self.modal = Some(Modal::AssignProject(form));
            return Vec::new();
        };
        if row.index >= form.candidates.len() {
            form.read_only = !form.read_only;
            self.modal = Some(Modal::AssignProject(form));
            return Vec::new();
        }
        form.cursor = row.index;
        if self.is_double_click(format!("assign:{}", row.index)) {
            return self.submit_assign_project(form);
        }
        self.modal = Some(Modal::AssignProject(form));
        Vec::new()
    }

    /// Click a fork-mode segment instead of pressing Tab.
    pub(super) fn click_fork_workspace(&mut self, pos: (u16, u16)) -> Vec<Effect> {
        let Some(Modal::ForkWorkspace(mut form)) = self.modal.take() else {
            return Vec::new();
        };
        if let Some(row) = self
            .modal_rows
            .iter()
            .find(|hit| rect_contains(hit.rect, pos))
        {
            form.mode = match row.index {
                0 => ForkMode::Clone,
                1 => ForkMode::Worktree,
                _ => form.mode,
            };
        }
        self.modal = Some(Modal::ForkWorkspace(form));
        Vec::new()
    }

    /// Click a project-settings row. A double click cycles its value forward,
    /// mirroring the arrow keys.
    pub(super) fn click_project_config(&mut self, pos: (u16, u16)) -> Vec<Effect> {
        let Some(Modal::ProjectConfig(mut form)) = self.modal.take() else {
            return Vec::new();
        };
        let Some(row) = self
            .modal_rows
            .iter()
            .find(|hit| rect_contains(hit.rect, pos))
            .copied()
        else {
            self.modal = Some(Modal::ProjectConfig(form));
            return Vec::new();
        };
        if row.index < ProjectConfigForm::ROWS {
            form.row = row.index;
            if self.is_double_click(format!("project-config:{}", row.index)) {
                self.cycle_project_config(&mut form, 1);
            }
        }
        self.modal = Some(Modal::ProjectConfig(form));
        Vec::new()
    }

    /// Click the help search field to start typing a filter.
    pub(super) fn click_help(&mut self, pos: (u16, u16)) -> Vec<Effect> {
        if self
            .modal_fields
            .iter()
            .any(|hit| rect_contains(hit.rect, pos))
            && let Some(Modal::Help(help)) = self.modal.as_mut()
        {
            help.searching = true;
        }
        Vec::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::test_support::*;

    #[test]
    fn footer_buttons_track_mouse_hover() {
        let (_dir, mut app) = test_app();
        app.footer_hits = vec![FooterHit {
            rect: Rect::new(4, 10, 8, 1),
            action: ActionId::Open,
        }];
        app.handle_mouse(MouseEvent {
            kind: MouseEventKind::Moved,
            column: 6,
            row: 10,
            modifiers: KeyModifiers::NONE,
        });
        assert_eq!(app.hovered, Some(ActionId::Open));

        app.handle_mouse(MouseEvent {
            kind: MouseEventKind::Moved,
            column: 40,
            row: 20,
            modifiers: KeyModifiers::NONE,
        });
        assert_eq!(app.hovered, None);

        app.hovered = Some(ActionId::Open);
        app.handle_key(key(KeyCode::Char('?')));
        assert_eq!(app.hovered, None, "keyboard input clears the hover state");
    }

    fn click(column: u16, row: u16) -> MouseEvent {
        MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column,
            row,
            modifiers: KeyModifiers::NONE,
        }
    }

    #[test]
    fn double_clicking_a_project_row_opens_it() {
        let (_dir, mut app) = test_app();
        let path = app.config.projects_root.join("demo");
        std::fs::create_dir_all(&path).unwrap();
        app.set_projects(vec![Project {
            name: "demo".into(),
            path: path.clone(),
            git: GitSummary::default(),
            last_opened: None,
        }]);
        app.project_rows = vec![RowHit {
            rect: Rect::new(0, 2, 20, 1),
            index: 0,
        }];

        app.handle_mouse(click(1, 2));
        assert_eq!(app.screen, Screen::Dashboard, "one click only selects");
        assert_eq!(app.selected_project().unwrap().name, "demo");

        app.handle_mouse(click(1, 2));
        assert_eq!(app.screen, Screen::Project);
        assert_eq!(app.open_project.as_deref(), Some(path.as_path()));
    }

    #[test]
    fn double_clicking_a_vm_member_opens_and_attaches_it() {
        let (_dir, mut app) = test_app();
        let project = app.config.projects_root.join("demo");
        std::fs::create_dir_all(&project).unwrap();
        app.vms = vec![fake_vm(&app, "rust", project.clone())];
        assign_fake_project(&mut app, &project, "rust");
        app.open_vm_screen("rust".into());
        app.vm_members = vec![hegn_project::ProjectEntry {
            name: "demo".into(),
            path: project.clone(),
            vm: Some("rust".into()),
            read_only: false,
            kind: hegn_project::ProjectKind::External,
            parent: None,
            managed: false,
            hidden: false,
            created_at: chrono::Utc::now(),
        }];
        app.vm_member_rows = vec![RowHit {
            rect: Rect::new(0, 4, 20, 1),
            index: 0,
        }];

        assert!(app.handle_mouse(click(1, 4)).is_empty());
        let effects = app.handle_mouse(click(1, 4));

        assert!(matches!(
            effects.as_slice(),
            [Effect::AttachSsh { vm, .. }] if vm == "rust"
        ));
    }

    #[test]
    fn section_clicks_focus_the_section_and_expand_only_when_split() {
        let (_dir, mut app) = test_app();
        app.screen = Screen::Project;
        app.section_hits = vec![SectionHit {
            rect: Rect::new(0, 1, 12, 1),
            section: ProjectSection::Snapshots,
        }];
        app.project_view = ProjectView::Split;

        app.handle_mouse(click(1, 1));

        assert_eq!(app.focus, Focus::Snapshots);
        assert_eq!(app.project_view, ProjectView::Split);
        assert!(!app.terminal_focus);

        app.project_view = ProjectView::Split;
        app.focus = Focus::Vm;
        app.handle_mouse(click(1, 1));
        assert_eq!(app.focus, Focus::Snapshots);
        assert_eq!(app.project_view, ProjectView::Split);
    }

    #[test]
    fn clicking_the_terminal_pane_returns_to_normal_mode() {
        let (_dir, mut app) = test_app();
        app.attach_console(Box::new(FakeConsole::new("/projects/demo")));
        app.project_view = ProjectView::Split;
        app.terminal_focus = false;
        app.terminal_mode = TerminalMode::Insert;
        app.terminal_hit = Some(Rect::new(40, 0, 30, 20));

        app.handle_mouse(click(45, 5));

        assert_eq!(app.project_view, ProjectView::Split);
        assert!(app.terminal_focus);
        assert_eq!(
            app.terminal_mode,
            TerminalMode::Normal,
            "a mouse focus change must not leave the guest in insert passthrough"
        );
    }

    #[test]
    fn clicking_delete_project_opens_a_confirmation_not_a_deletion() {
        let (_dir, mut app) = test_app();
        let path = app.config.projects_root.join("demo");
        std::fs::create_dir_all(&path).unwrap();
        app.projects = vec![Project {
            name: "demo".into(),
            path,
            git: GitSummary::default(),
            last_opened: None,
        }];
        app.visible = vec![0];
        app.selected = 0;
        app.footer_hits = vec![FooterHit {
            rect: Rect::new(0, 30, 10, 1),
            action: ActionId::DeleteProject,
        }];

        let effects = app.handle_mouse(click(1, 30));

        assert!(effects.is_empty());
        assert!(matches!(app.modal, Some(Modal::DeleteProject(_))));
    }

    #[test]
    fn scrolling_the_split_view_moves_the_terminal_not_the_selection() {
        let (_dir, mut app) = test_app();
        app.set_projects(vec![fake_project("a"), fake_project("b")]);
        app.screen = Screen::Project;
        app.project_view = ProjectView::Split;
        app.terminal_hit = Some(Rect::new(0, 0, 80, 20));
        app.terminal.push_bytes(b"one\ntwo\nthree\n");
        app.scroll = 0;
        app.selected = 0;

        let scroll = |kind| MouseEvent {
            kind,
            column: 0,
            row: 0,
            modifiers: KeyModifiers::NONE,
        };
        app.handle_mouse(scroll(MouseEventKind::ScrollUp));
        assert!(app.scroll > 0);
        assert_eq!(
            app.selected, 0,
            "terminal scrolling must not move the picker"
        );
        app.handle_mouse(scroll(MouseEventKind::ScrollDown));
        assert_eq!(app.scroll, 0);
        assert_eq!(app.selected, 0);
    }

    #[test]
    fn double_clicking_a_dashboard_vm_opens_the_vm_screen() {
        let (_dir, mut app) = test_app();
        app.vms = vec![fake_vm(&app, "rust", app.config.projects_root.join("demo"))];
        app.focus = Focus::Vms;
        app.dashboard_vm_rows = vec![RowHit {
            rect: Rect::new(0, 4, 20, 1),
            index: 0,
        }];

        app.handle_mouse(click(1, 4));
        assert_eq!(app.screen, Screen::Dashboard, "one click only selects");
        assert_eq!(app.dashboard_vm_selected, 0);

        app.handle_mouse(click(1, 4));
        assert_eq!(app.screen, Screen::Vm);
        assert_eq!(app.vm_open.as_deref(), Some("rust"));
    }

    #[test]
    fn double_clicking_a_snapshot_restores_it() {
        let (_dir, mut app) = test_app();
        let paths = SnapshotStore::new(&app.config.snapshots_dir)
            .prepare("old")
            .unwrap();
        SnapshotStore::new(&app.config.snapshots_dir)
            .save_meta(&SnapshotMeta {
                name: "old".into(),
                created_at: chrono::Utc::now(),
                vm_state: "Paused".into(),
                dir: paths.dir,
                vm: None,
                project: None,
                size_bytes: 0,
                note: None,
                ..SnapshotMeta::default()
            })
            .unwrap();
        app.refresh_snapshots();
        app.screen = Screen::Dashboard;
        app.focus = Focus::Snapshots;
        app.snapshot_rows = vec![RowHit {
            rect: Rect::new(0, 3, 20, 1),
            index: 0,
        }];

        app.handle_mouse(click(1, 3));
        assert_eq!(app.focus, Focus::Snapshots);
        app.handle_mouse(click(1, 3));
        assert!(
            matches!(
                app.modal,
                Some(Modal::Confirm(crate::app::ConfirmPrompt { .. }))
            ),
            "a double click asks to restore: {:?}",
            app.modal
        );
    }

    #[test]
    fn wheel_scrolls_the_pane_under_the_cursor() {
        let (_dir, mut app) = test_app();
        app.set_projects(vec![
            fake_project("a"),
            fake_project("b"),
            fake_project("c"),
        ]);
        app.dashboard_panes = vec![PaneHit {
            rect: Rect::new(0, 1, 40, 20),
            pane: Focus::Projects,
        }];
        app.focus = Focus::Details;
        let wheel = |row| MouseEvent {
            kind: MouseEventKind::ScrollDown,
            column: 2,
            row,
            modifiers: KeyModifiers::NONE,
        };

        app.handle_mouse(wheel(5));
        assert_eq!(
            app.focus,
            Focus::Projects,
            "the pane under the pointer wins"
        );
        assert_eq!(app.selected, 1);
    }

    #[test]
    fn clicking_a_dashboard_pane_title_focuses_it() {
        let (_dir, mut app) = test_app();
        app.dashboard_panes = vec![PaneHit {
            rect: Rect::new(40, 1, 30, 10),
            pane: Focus::Preview,
        }];
        app.handle_mouse(click(45, 2));
        assert_eq!(app.focus, Focus::Preview);
    }

    #[test]
    fn clicking_an_add_project_field_focuses_it() {
        let (_dir, mut app) = test_app();
        let mut form = AddProjectForm::new(AddTab::Link);
        form.suggestions = vec![PathBuf::from("/projects/alpha")];
        form.suggestion_cursor = Some(0);
        form.error = Some("stale".into());
        app.modal = Some(Modal::AddProject(form));
        app.modal_fields = vec![
            RowHit {
                rect: Rect::new(2, 4, 20, 1),
                index: 0,
            },
            RowHit {
                rect: Rect::new(2, 6, 20, 1),
                index: 1,
            },
            RowHit {
                rect: Rect::new(2, 8, 20, 1),
                index: 2,
            },
        ];

        app.handle_mouse(click(4, 6));

        let Some(Modal::AddProject(form)) = &app.modal else {
            panic!("the add-project modal stays open");
        };
        assert_eq!(form.focus, AddFocus::Name);
        assert!(form.suggestions.is_empty(), "a text field closes the list");
        assert!(form.error.is_none(), "a click clears the old error");
    }

    #[test]
    fn clicking_the_add_project_vm_row_steps_or_focuses() {
        let (_dir, mut app) = test_app();
        app.vms = vec![fake_vm(&app, "rust", app.config.projects_root.join("demo"))];
        app.modal = Some(Modal::AddProject(AddProjectForm::new(AddTab::Link)));
        app.modal_fields = vec![RowHit {
            rect: Rect::new(10, 8, 30, 1),
            index: 2,
        }];

        app.handle_mouse(click(25, 8));
        assert!(
            matches!(&app.modal, Some(Modal::AddProject(form))
                if form.focus == AddFocus::Vm && form.vm.is_none()),
            "the middle third only focuses"
        );

        app.handle_mouse(click(38, 8));
        assert!(
            matches!(&app.modal, Some(Modal::AddProject(form))
                if form.vm.as_deref() == Some("rust")),
            "the right third steps forward"
        );

        app.handle_mouse(click(12, 8));
        assert!(
            matches!(&app.modal, Some(Modal::AddProject(form))
                if form.vm.is_none()),
            "the left third steps back"
        );
    }

    #[test]
    fn clicking_an_add_project_suggestion_selects_and_double_click_applies() {
        let (_dir, mut app) = test_app();
        let mut form = AddProjectForm::new(AddTab::Link);
        form.suggestions = vec![
            PathBuf::from("/projects/alpha"),
            PathBuf::from("/projects/beta"),
        ];
        app.modal = Some(Modal::AddProject(form));
        app.modal_rows = vec![
            RowHit {
                rect: Rect::new(2, 12, 30, 1),
                index: 0,
            },
            RowHit {
                rect: Rect::new(2, 13, 30, 1),
                index: 1,
            },
        ];

        app.handle_mouse(click(4, 13));
        let Some(Modal::AddProject(form)) = &app.modal else {
            panic!("the add-project modal stays open");
        };
        assert_eq!(form.suggestion_cursor, Some(1));
        assert!(form.path.is_empty(), "one click only selects");

        app.handle_mouse(click(4, 13));
        let Some(Modal::AddProject(form)) = &app.modal else {
            panic!("the add-project modal stays open");
        };
        assert_eq!(form.path, "/projects/beta");
        assert!(form.suggestions.is_empty(), "applying closes the list");
    }

    #[test]
    fn clicks_are_ignored_while_add_project_is_busy() {
        let (_dir, mut app) = test_app();
        let mut form = AddProjectForm::new(AddTab::Link);
        form.busy = Some("clone".into());
        app.modal = Some(Modal::AddProject(form));
        app.modal_fields = vec![RowHit {
            rect: Rect::new(2, 6, 20, 1),
            index: 1,
        }];

        app.handle_mouse(click(4, 6));

        let Some(Modal::AddProject(form)) = &app.modal else {
            panic!("the add-project modal stays open");
        };
        assert_eq!(form.focus, AddFocus::Path, "the link tab starts on Path");
    }

    #[test]
    fn clicking_a_create_vm_field_and_config_row_updates_the_form() {
        let (_dir, mut app) = test_app();
        app.modal = Some(Modal::CreateVm(CreateVmForm::new(
            None,
            hegn_config::Shell::Bash,
            2,
            2048,
        )));
        app.modal_fields = vec![
            RowHit {
                rect: Rect::new(2, 4, 30, 1),
                index: 0,
            },
            RowHit {
                rect: Rect::new(2, 6, 30, 1),
                index: 1,
            },
            RowHit {
                rect: Rect::new(2, 8, 30, 1),
                index: 2,
            },
            RowHit {
                rect: Rect::new(2, 10, 30, 1),
                index: 3,
            },
            RowHit {
                rect: Rect::new(2, 12, 30, 1),
                index: 4,
            },
        ];
        app.modal_rows = vec![RowHit {
            rect: Rect::new(2, 20, 30, 1),
            index: 1,
        }];

        app.handle_mouse(click(4, 8));
        let Some(Modal::CreateVm(form)) = &app.modal else {
            panic!("the create-VM modal stays open");
        };
        assert_eq!(form.focus, CreateVmFocus::Shell);

        app.handle_mouse(click(4, 10));
        let Some(Modal::CreateVm(form)) = &app.modal else {
            panic!("the create-VM modal stays open");
        };
        assert_eq!(form.focus, CreateVmFocus::Vcpus);

        app.handle_mouse(click(4, 20));
        let Some(Modal::CreateVm(form)) = &app.modal else {
            panic!("the create-VM modal stays open");
        };
        assert_eq!(form.focus, CreateVmFocus::Configs);
        assert_eq!(form.config_cursor, 1);
        assert!(form.configs[1].selected);

        app.handle_mouse(click(4, 20));
        let Some(Modal::CreateVm(form)) = &app.modal else {
            panic!("a double click only toggles, it never submits");
        };
        assert!(!form.configs[1].selected);
    }

    #[test]
    fn clicking_a_create_vm_stepper_side_changes_the_value() {
        let (_dir, mut app) = test_app();
        app.modal = Some(Modal::CreateVm(CreateVmForm::new(
            None,
            hegn_config::Shell::Bash,
            2,
            2048,
        )));
        app.modal_fields = vec![
            RowHit {
                rect: Rect::new(2, 4, 30, 1),
                index: 0,
            },
            RowHit {
                rect: Rect::new(2, 6, 30, 1),
                index: 1,
            },
            RowHit {
                rect: Rect::new(2, 8, 30, 1),
                index: 2,
            },
            RowHit {
                rect: Rect::new(2, 10, 30, 1),
                index: 3,
            },
            RowHit {
                rect: Rect::new(2, 12, 30, 1),
                index: 4,
            },
        ];

        app.handle_mouse(click(4, 10));
        let Some(Modal::CreateVm(form)) = &app.modal else {
            panic!("the create-VM modal stays open");
        };
        assert_eq!(form.focus, CreateVmFocus::Vcpus);
        assert_eq!(form.vcpus, 1, "the left third decrements");
        app.handle_mouse(click(28, 10));
        let Some(Modal::CreateVm(form)) = &app.modal else {
            panic!("the create-VM modal stays open");
        };
        assert_eq!(form.vcpus, 2, "the right third increments");

        app.handle_mouse(click(28, 12));
        let Some(Modal::CreateVm(form)) = &app.modal else {
            panic!("the create-VM modal stays open");
        };
        assert_eq!(form.memory_mib, 2304);
        app.handle_mouse(click(4, 12));
        let Some(Modal::CreateVm(form)) = &app.modal else {
            panic!("the create-VM modal stays open");
        };
        assert_eq!(form.memory_mib, 2048);

        app.handle_mouse(click(28, 6));
        let Some(Modal::CreateVm(form)) = &app.modal else {
            panic!("the create-VM modal stays open");
        };
        assert_eq!(form.focus, CreateVmFocus::Harness);
        assert_eq!(form.harness, Some(Harness::Opencode));
        app.handle_mouse(click(4, 6));
        let Some(Modal::CreateVm(form)) = &app.modal else {
            panic!("the create-VM modal stays open");
        };
        assert_eq!(form.harness, None, "left cycles back to none");

        app.handle_mouse(click(28, 8));
        let Some(Modal::CreateVm(form)) = &app.modal else {
            panic!("the create-VM modal stays open");
        };
        assert_eq!(form.focus, CreateVmFocus::Shell);
        assert_eq!(form.shell, hegn_config::Shell::Zsh);
        app.handle_mouse(click(4, 8));
        let Some(Modal::CreateVm(form)) = &app.modal else {
            panic!("the create-VM modal stays open");
        };
        assert_eq!(form.shell, hegn_config::Shell::Bash);
    }

    #[test]
    fn clicking_a_candidate_assigns_or_toggles_read_only() {
        let (_dir, mut app) = test_app();
        app.modal = Some(Modal::AssignProject(AssignProjectForm::for_project(
            "demo",
            vec!["rust".into(), "go".into()],
        )));
        app.modal_rows = vec![
            RowHit {
                rect: Rect::new(2, 5, 30, 1),
                index: 0,
            },
            RowHit {
                rect: Rect::new(2, 6, 30, 1),
                index: 1,
            },
            RowHit {
                rect: Rect::new(2, 8, 30, 1),
                index: 2,
            },
        ];

        app.handle_mouse(click(4, 6));
        let Some(Modal::AssignProject(form)) = &app.modal else {
            panic!("one click only selects");
        };
        assert_eq!(form.cursor, 1);

        let effects = app.handle_mouse(click(4, 6));
        assert!(
            matches!(
                effects.as_slice(),
                [Effect::AssignProject {
                    project,
                    vm,
                    read_only: false,
                    ..
                }] if project == "demo" && vm == "go"
            ),
            "{effects:?}"
        );
        assert!(app.modal.is_none(), "submitting consumes the modal");

        app.modal = Some(Modal::AssignProject(AssignProjectForm::for_project(
            "demo",
            vec!["rust".into(), "go".into()],
        )));
        app.handle_mouse(click(4, 8));
        let Some(Modal::AssignProject(form)) = &app.modal else {
            panic!("the read-only row keeps the modal open");
        };
        assert!(form.read_only);
        assert_eq!(form.cursor, 0, "the read-only row is not a candidate");
    }

    #[test]
    fn wheel_cycles_assign_candidates() {
        let (_dir, mut app) = test_app();
        app.modal = Some(Modal::AssignProject(AssignProjectForm::for_project(
            "demo",
            vec!["rust".into(), "go".into()],
        )));
        let wheel = |kind| MouseEvent {
            kind,
            column: 2,
            row: 5,
            modifiers: KeyModifiers::NONE,
        };

        app.handle_mouse(wheel(MouseEventKind::ScrollDown));
        let Some(Modal::AssignProject(form)) = &app.modal else {
            panic!("the assign prompt stays open");
        };
        assert_eq!(form.cursor, 1);
        app.handle_mouse(wheel(MouseEventKind::ScrollUp));
        let Some(Modal::AssignProject(form)) = &app.modal else {
            panic!("the assign prompt stays open");
        };
        assert_eq!(form.cursor, 0);
    }

    #[test]
    fn clicking_a_fork_mode_segment_switches_the_mode() {
        let (_dir, mut app) = test_app();
        app.modal = Some(Modal::ForkWorkspace(ForkWorkspaceForm::new("demo", "rust")));
        app.modal_rows = vec![
            RowHit {
                rect: Rect::new(10, 8, 5, 1),
                index: 0,
            },
            RowHit {
                rect: Rect::new(17, 8, 8, 1),
                index: 1,
            },
        ];

        app.handle_mouse(click(20, 8));
        let Some(Modal::ForkWorkspace(form)) = &app.modal else {
            panic!("the fork modal stays open");
        };
        assert_eq!(form.mode, ForkMode::Worktree);

        app.handle_mouse(click(12, 8));
        let Some(Modal::ForkWorkspace(form)) = &app.modal else {
            panic!("the fork modal stays open");
        };
        assert_eq!(form.mode, ForkMode::Clone);
    }

    #[test]
    fn clicking_a_project_config_row_selects_and_double_click_cycles() {
        let (_dir, mut app) = test_app();
        let project = app.config.projects_root.join("demo");
        app.modal = Some(Modal::ProjectConfig(ProjectConfigForm::new(
            project,
            &hegn_project::ProjectMeta::default(),
            None,
        )));
        app.modal_rows = vec![
            RowHit {
                rect: Rect::new(10, 10, 40, 1),
                index: 0,
            },
            RowHit {
                rect: Rect::new(10, 11, 40, 1),
                index: 1,
            },
            RowHit {
                rect: Rect::new(10, 12, 40, 1),
                index: 2,
            },
        ];

        app.handle_mouse(click(20, 11));
        let Some(Modal::ProjectConfig(form)) = &app.modal else {
            panic!("one click only selects");
        };
        assert_eq!(form.row, 1);
        assert_eq!(form.integration, None);

        app.handle_mouse(click(20, 11));
        let Some(Modal::ProjectConfig(form)) = &app.modal else {
            panic!("the project settings modal stays open");
        };
        assert_eq!(form.row, 1);
        assert_eq!(
            form.integration,
            Some(Integration::Auto),
            "a double click cycles the value forward"
        );

        app.handle_mouse(click(20, 10));
        let Some(Modal::ProjectConfig(form)) = &app.modal else {
            panic!("the project settings modal stays open");
        };
        assert_eq!(form.row, 0);
    }

    #[test]
    fn clicking_the_help_search_field_starts_searching() {
        let (_dir, mut app) = test_app();
        app.modal = Some(Modal::Help(HelpState::default()));
        app.modal_fields = vec![RowHit {
            rect: Rect::new(10, 4, 40, 1),
            index: 0,
        }];

        app.handle_mouse(click(12, 4));
        assert!(
            matches!(&app.modal, Some(Modal::Help(help)) if help.searching),
            "clicking the search field starts typing"
        );

        if let Some(Modal::Help(help)) = &mut app.modal {
            help.searching = false;
        }
        app.handle_mouse(click(12, 20));
        assert!(
            matches!(&app.modal, Some(Modal::Help(help)) if !help.searching),
            "a click outside the search field stays in the modal"
        );
    }

    #[test]
    fn mouse_scroll_moves_selection() {
        let (_dir, mut app) = test_app();
        app.set_projects(vec![fake_project("a"), fake_project("b")]);
        let event = MouseEvent {
            kind: MouseEventKind::ScrollDown,
            column: 0,
            row: 0,
            modifiers: KeyModifiers::NONE,
        };
        app.handle_mouse(event);
        assert_eq!(app.selected, 1);
    }
}
