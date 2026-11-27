//! New-VM modal: name, harness, resources and extra packages.

use crate::tui::app::{ActionId, App, CreateVmFocus, FooterHit, ScrollHit};
use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};

use super::super::theme::{CYAN, GREEN, MUTED, ON_ACCENT};
use super::super::widgets::{Chrome, Hint, chrome, field, hint_line, render_scrolled, scroll_pane};

pub(crate) fn render_create_vm_form(
    frame: &mut Frame,
    app: &App,
    form: &crate::tui::app::CreateVmForm,
    area: Rect,
) -> (Vec<FooterHit>, Option<ScrollHit>) {
    let inner = chrome(frame, area, &Chrome::new("new VM", 74, 84));
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(10),
            Constraint::Min(4),
            Constraint::Length(1),
        ])
        .split(inner);

    field(
        frame,
        chunks[0],
        0,
        "Name",
        &form.name,
        form.focus == CreateVmFocus::Name,
        "letters, digits and dashes",
    );
    field(
        frame,
        chunks[0],
        2,
        "Harness",
        &format!("◀ {} ▶", form.harness.label()),
        form.focus == CreateVmFocus::Harness,
        "←/→ selects; configs are added on top",
    );
    field(
        frame,
        chunks[0],
        4,
        "vCPUs",
        &form.vcpus.to_string(),
        form.focus == CreateVmFocus::Vcpus,
        "←/→ (1-32)",
    );
    field(
        frame,
        chunks[0],
        6,
        "Memory",
        &format!("{} MiB", form.memory_mib),
        form.focus == CreateVmFocus::Memory,
        "←/→ in 256 MiB steps",
    );

    let config_inner = chunks[1];
    let visible = config_inner.height.saturating_sub(1).max(1) as usize;
    let config_offset = form.config_cursor.saturating_sub(visible.saturating_sub(1));
    let config_pane = scroll_pane(config_inner, form.configs.len() + 2, config_offset);
    let mut lines = vec![Line::from(Span::styled(
        " configs (space toggles)",
        Style::default()
            .fg(if form.focus == CreateVmFocus::Configs {
                CYAN
            } else {
                MUTED
            })
            .add_modifier(Modifier::BOLD),
    ))];
    for (index, config) in form.configs.iter().enumerate() {
        let cursor = index == form.config_cursor && form.focus == CreateVmFocus::Configs;
        let marker = if config.selected { "[x]" } else { "[ ]" };
        let style = if cursor {
            Style::default().fg(ON_ACCENT).bg(CYAN)
        } else if config.selected {
            Style::default().fg(GREEN)
        } else {
            Style::default().fg(MUTED)
        };
        lines.push(Line::from(Span::styled(
            format!(" {marker} {} — {}", config.label, config.description),
            style,
        )));
    }
    if let Some(error) = &form.error {
        lines.push(Line::from(Span::styled(
            format!(" error: {error}"),
            Style::default().fg(crate::tui::ui::theme::RED),
        )));
    }
    lines.push(Line::from(Span::styled(
        format!(
            " {}",
            if form.selected_configs().is_empty() {
                "harness preset only".to_string()
            } else {
                format!("selected: {}", form.selected_configs().join(", "))
            }
        ),
        Style::default().fg(MUTED),
    )));
    render_scrolled(frame, app, &config_pane, lines);

    let footer = hint_line(
        frame,
        app,
        chunks[2],
        &[
            Hint::new("Tab", "field", ActionId::NextField, "—"),
            Hint::new("Enter", "create", ActionId::SubmitVm, "hegn vm create"),
            Hint::new("Esc", "cancel", ActionId::Close, "—"),
        ],
    );
    (footer, config_pane.hit)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tui::app::{CreateVmForm, Modal};
    use crate::tui::ui::test_support::*;

    #[test]
    fn create_vm_modal_renders_fields_and_configs() {
        let (_dir, mut app) = app();
        app.modal = Some(Modal::CreateVm(CreateVmForm::new(
            crate::config::Harness::Opencode,
            4,
            4096,
        )));
        let (text, hits) = render(&app);
        assert!(text.contains("new VM"), "{text}");
        assert!(text.contains("OpenCode"), "{text}");
        assert!(text.contains("4096"), "{text}");
        assert!(text.contains("configs"), "{text}");
        assert!(text.contains("Rust"), "{text}");
        assert!(text.contains("harness preset only"), "{text}");
        assert!(hits.footer.iter().any(|h| h.action == ActionId::SubmitVm));
    }
}
