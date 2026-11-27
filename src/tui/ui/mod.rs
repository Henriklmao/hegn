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
    /// Scrollbar track of the open modal, when its body overflows.
    pub modal_scroll: Option<ScrollHit>,
}

#[derive(Default)]
pub(crate) struct ModalHits {
    pub(crate) footer: Vec<FooterHit>,
    pub(crate) config: Vec<RowHit>,
    pub(crate) config_steppers: Vec<ConfigStepHit>,
    pub(crate) config_tabs: Vec<ConfigTabHit>,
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
    let mut footer_hits = footer::render_footer(frame, app, chunks[2]);
    let hints = hits.hints;
    let mut config = Vec::new();
    let mut config_steppers = Vec::new();
    let mut config_tabs = Vec::new();
    let mut modal_scroll = None;
    if let Some(modal) = &app.modal {
        let modal_hits = modals::render_modal(frame, app, modal, area);
        footer_hits.extend(modal_hits.footer);
        config = modal_hits.config;
        config_steppers = modal_hits.config_steppers;
        config_tabs = modal_hits.config_tabs;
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
    use crate::tui::app::{AddProjectForm, AddTab, CreateVmForm, HelpState, Modal};
    use crate::tui::ui::test_support::*;

    #[test]
    fn footer_hint_row_is_visible() {
        let (_dir, app) = app();
        let (text, _) = render(&app);
        assert!(text.contains("/ filter"), "{text}");
    }

    #[test]
    fn tiny_terminals_render_modals_without_panicking() {
        let (_dir, mut app) = app();
        let path = app.config.state_dir.join("config.toml");
        for (width, height) in [(40, 10), (24, 8), (16, 6)] {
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
