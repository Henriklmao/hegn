//! Ratatui renderer. Pure functions over [`App`] make the UI testable with a
//! `TestBackend`.
//!
//! The renderer is split at screen and modal boundaries: [`header`] owns the
//! top bar, [`screens`] the dashboard, project and VM layouts, [`modals`] the
//! overlay dialogs, and [`widgets`]/[`text`]/[`theme`] the shared building
//! blocks. This module only wires them together in [`draw`].

use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::Style;
use ratatui::widgets::Block;

use crate::tui::app::{
    App, ConfigStepHit, ConfigTabHit, FooterHit, PaneHit, RowHit, Screen, ScrollHit, SectionHit,
    VmSectionHit,
};

mod footer;
mod header;
mod modals;
mod screens;
#[cfg(test)]
mod test_support;
mod text;
mod theme;
mod toast;
mod widgets;

#[derive(Debug, Default)]
pub struct UiHits {
    pub footer: Vec<FooterHit>,
    /// Clickable hint chips inside panes and modals.
    pub hints: Vec<FooterHit>,
    pub projects: Vec<RowHit>,
    pub vms: Vec<RowHit>,
    pub dashboard_panes: Vec<PaneHit>,
    /// Project rows inside the VM screen.
    pub vm_members: Vec<RowHit>,
    pub snapshots: Vec<RowHit>,
    /// Clickable project section headers/panels.
    pub sections: Vec<SectionHit>,
    /// Clickable VM section headers/panels.
    pub vm_sections: Vec<VmSectionHit>,
    /// Clickable terminal pane and collapsed terminal strip.
    pub terminal: Option<Rect>,
    pub terminal_strip: Option<Rect>,
    /// Settings rows and `‹ ›` steppers inside the configuration modal.
    pub config: Vec<RowHit>,
    pub config_steppers: Vec<ConfigStepHit>,
    pub config_tabs: Vec<ConfigTabHit>,
    /// Clickable input rows inside the open modal.
    pub fields: Vec<RowHit>,
    /// Clickable suggestion/choice rows inside the open modal.
    pub rows: Vec<RowHit>,
    /// Scrollbar track of the open modal, when its body overflows.
    pub modal_scroll: Option<ScrollHit>,
}

#[derive(Default)]
pub(crate) struct ModalHits {
    pub(crate) footer: Vec<FooterHit>,
    pub(crate) config: Vec<RowHit>,
    pub(crate) config_steppers: Vec<ConfigStepHit>,
    pub(crate) config_tabs: Vec<ConfigTabHit>,
    /// Input rows, with `index` into the modal form's field list.
    pub(crate) fields: Vec<RowHit>,
    /// Suggestion rows, with `index` into the modal form's suggestion list.
    pub(crate) rows: Vec<RowHit>,
    pub(crate) scroll: Option<ScrollHit>,
}

impl ModalHits {
    pub(crate) fn buttons(footer: Vec<FooterHit>) -> Self {
        Self {
            footer,
            ..Self::default()
        }
    }
}

pub fn draw(frame: &mut Frame, app: &App) -> UiHits {
    let area = frame.area();
    frame.render_widget(Block::default().style(Style::default()), area);

    let footer_height = footer::footer_height(area.width);
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(1),
            Constraint::Min(6),
            Constraint::Length(footer_height),
        ])
        .split(area);

    header::render_header(frame, app, chunks[0]);
    let hits = match app.screen {
        Screen::Dashboard => screens::dashboard::render_dashboard(frame, app, chunks[1]),
        Screen::Project => screens::project::render_project(frame, app, chunks[1]),
        Screen::Vm => screens::vm::render_vm(frame, app, chunks[1]),
    };
    // A dialog owns the interaction: the screen footer behind it must not
    // advertise actions that the modal would not run.
    let mut footer_hits = if app.modal.is_none() {
        footer::render_footer(frame, app, chunks[2])
    } else {
        Vec::new()
    };
    let hints = hits.hints;
    let mut config = Vec::new();
    let mut config_steppers = Vec::new();
    let mut config_tabs = Vec::new();
    let mut modal_fields = Vec::new();
    let mut modal_rows = Vec::new();
    let mut modal_scroll = None;
    if let Some(modal) = &app.modal {
        let modal_hits = modals::render_modal(frame, app, modal, area);
        footer_hits.extend(modal_hits.footer);
        config = modal_hits.config;
        config_steppers = modal_hits.config_steppers;
        config_tabs = modal_hits.config_tabs;
        modal_fields = modal_hits.fields;
        modal_rows = modal_hits.rows;
        modal_scroll = modal_hits.scroll;
    }
    toast::render_toast(frame, app, chunks[1]);

    UiHits {
        footer: footer_hits,
        hints,
        projects: hits.projects,
        vms: hits.vms,
        dashboard_panes: hits.dashboard_panes,
        vm_members: hits.vm_members,
        snapshots: hits.snapshots,
        sections: hits.sections,
        vm_sections: hits.vm_sections,
        terminal: hits.terminal,
        terminal_strip: hits.terminal_strip,
        config,
        config_steppers,
        config_tabs,
        fields: modal_fields,
        rows: modal_rows,
        modal_scroll,
    }
}

#[derive(Default)]
pub(crate) struct RenderHits {
    pub(crate) projects: Vec<RowHit>,
    pub(crate) vms: Vec<RowHit>,
    pub(crate) dashboard_panes: Vec<PaneHit>,
    pub(crate) hints: Vec<FooterHit>,
    pub(crate) vm_members: Vec<RowHit>,
    pub(crate) snapshots: Vec<RowHit>,
    pub(crate) sections: Vec<SectionHit>,
    pub(crate) vm_sections: Vec<VmSectionHit>,
    pub(crate) terminal: Option<Rect>,
    pub(crate) terminal_strip: Option<Rect>,
}

#[cfg(test)]
mod tests {
    use crate::config::Harness;
    use crate::config::form::ConfigForm;
    use crate::tui::app::{
        AddProjectForm, AddTab, ConfirmAction, ConfirmPrompt, CreateVmForm, HelpState, Modal,
        PaletteState,
    };
    use crate::tui::ui::test_support::*;

    #[test]
    fn footer_hint_row_is_visible() {
        let (_dir, app) = app();
        let (text, _) = render(&app);
        assert!(text.contains("/ filter"), "{text}");
    }

    #[test]
    fn dialogs_do_not_advertise_the_screen_footer() {
        let (_dir, mut app) = app();
        app.modal = Some(Modal::Confirm(ConfirmPrompt {
            title: "confirm".into(),
            message: "safe".into(),
            confirm_label: "yes".into(),
            action: ConfirmAction::SetupEnvironment,
            scroll: 0,
        }));
        let (text, hits) = render_sized(&app, 120, 40);
        assert!(!text.contains("<Space> Actions"), "{text}");
        assert!(
            !hits
                .footer
                .iter()
                .any(|hit| hit.action == crate::tui::app::ActionId::Quit),
            "only the dialog footer is interactive"
        );
    }

    #[test]
    fn tiny_terminals_render_modals_without_panicking() {
        let (_dir, mut app) = app();
        let path = app.config.state_dir.join("config.toml");
        for (width, height) in [(40, 10), (24, 8), (16, 6)] {
            app.modal = Some(Modal::Palette(PaletteState::default()));
            let _ = render_sized(&app, width, height);
            app.modal = Some(Modal::Help(HelpState::default()));
            let _ = render_sized(&app, width, height);
            app.modal = Some(Modal::AddProject(AddProjectForm::new(AddTab::New)));
            let _ = render_sized(&app, width, height);
            app.modal = Some(Modal::CreateVm(CreateVmForm::new(Harness::Shell, 2, 2048)));
            let _ = render_sized(&app, width, height);
            app.modal = Some(Modal::Config(ConfigForm::global(
                app.config.clone(),
                path.clone(),
            )));
            let _ = render_sized(&app, width, height);
        }
    }
}

#[cfg(test)]
mod stage4_tests {
    use crate::tui::app::{Focus, Screen};
    use crate::tui::ui::test_support::*;

    #[test]
    fn no_function_keys_are_rendered_on_any_screen() {
        let (_dir, mut app) = app();
        for screen in [Screen::Dashboard, Screen::Project, Screen::Vm] {
            app.screen = screen;
            if screen == Screen::Project {
                app.open_project = Some(app.config.projects_root.join("demo"));
            }
            if screen == Screen::Vm {
                app.vms = vec![crate::vm::registry::VmSummary {
                    name: "rust".into(),
                    harness: crate::config::Harness::Shell,
                    primary: None,
                    members: 0,
                    project: app.config.projects_root.join("demo"),
                    workspace: app.config.projects_root.join("demo"),
                    created_at: chrono::Utc::now(),
                    state: "stopped".into(),
                    vm_pid: None,
                    serial_log: None,
                    config_path: app.config.vms_dir.join("rust/vm.toml"),
                    vcpus: 2,
                    memory_mib: 2048,
                    error: None,
                }];
                app.open_vm_screen("rust".into());
            }
            let (text, _) = render_sized(&app, 120, 40);
            for key in ["F1", "F2", "F3", "F4", "F5", "F6"] {
                assert!(!text.contains(key), "{key} rendered on {screen:?}:\n{text}");
            }
        }
    }

    #[test]
    fn tiny_dashboard_hides_hint_rows_without_panicking() {
        let (_dir, mut app) = app();
        app.focus = Focus::Vms;
        let (text, hits) = render_sized(&app, 40, 12);
        assert!(!text.is_empty());
        assert!(hits.hints.is_empty(), "40x12 has no hint row: {text}");
        assert!(
            hits.footer
                .iter()
                .any(|hit| { hit.action == crate::tui::app::ActionId::Palette })
        );
    }

    #[test]
    fn clicking_a_hint_chip_dispatches_its_action() {
        let (_dir, mut app) = app();
        // Only the active pane renders chips, so focus the VM list to reach the
        // New VM chip.
        app.focus = Focus::Vms;
        let (_, hits) = render_sized(&app, 120, 40);
        let chip = hits
            .hints
            .iter()
            .find(|hit| hit.action == crate::tui::app::ActionId::NewVm)
            .copied()
            .expect("dashboard has a New VM chip");
        app.footer_hits = hits.hints;
        app.handle_mouse(crossterm::event::MouseEvent {
            kind: crossterm::event::MouseEventKind::Down(crossterm::event::MouseButton::Left),
            column: chip.rect.x,
            row: chip.rect.y,
            modifiers: crossterm::event::KeyModifiers::NONE,
        });
        assert!(matches!(
            app.modal,
            Some(crate::tui::app::Modal::CreateVm(_))
        ));
    }
}
