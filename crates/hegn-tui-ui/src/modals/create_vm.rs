//! New-VM modal: name, harness, shell, resources and extra packages.

use hegn_tui_app::app::{ActionId, App, CreateVmFocus, RowHit};
use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use unicode_width::UnicodeWidthStr;

use super::super::ModalHits;
use super::super::theme::{CYAN, GREEN, MUTED, ON_ACCENT};
use super::super::widgets::{
    Chrome, Hint, chrome, field_hit, hint_line, render_scrolled, scroll_pane,
};

pub(crate) fn render_create_vm_form(
    frame: &mut Frame,
    app: &App,
    form: &hegn_tui_app::app::CreateVmForm,
    area: Rect,
) -> ModalHits {
    // Small terminals need every row they have: no vertical margin below 16
    // rows, and the modal fills the available height instead of 84%.
    let height_pct = if area.height <= 16 { 100 } else { 84 };
    let inner = chrome(frame, area, &Chrome::new("new VM", 74, height_pct));
    // On short terminals drop the per-field hint lines so every field, the
    // config list and the footer stay visible instead of being clipped.
    let compact = inner.height < 15;
    let field_rows: u16 = if compact { 5 } else { 12 };
    let footer_hints = [
        Hint::new("Tab", "field", ActionId::NextField, "—"),
        Hint::new("Enter", "create", ActionId::SubmitVm, "hegn vm create"),
        Hint::new("Esc", "cancel", ActionId::Close, "—"),
    ];
    let footer_rows = hint_rows(inner.width, &footer_hints);
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(field_rows),
            Constraint::Min(1),
            Constraint::Length(footer_rows),
        ])
        .split(inner);

    let mut fields = Vec::new();
    let field_specs: [(&str, String, CreateVmFocus, &str); 5] = [
        (
            "Name",
            form.name.clone(),
            CreateVmFocus::Name,
            "letters, digits and dashes",
        ),
        (
            "Harness",
            format!("◀ {} ▶", hegn_tui_app::app::harness_label(form.harness)),
            CreateVmFocus::Harness,
            "←/→ or click a side; none disables agents",
        ),
        (
            "Shell",
            format!("◀ {} ▶", form.shell.label()),
            CreateVmFocus::Shell,
            "←/→ or click a side (Bash/Zsh/Fish)",
        ),
        (
            "vCPUs",
            form.vcpus.to_string(),
            CreateVmFocus::Vcpus,
            "←/→ or click a side (1-32)",
        ),
        (
            "Memory",
            format!("{} MiB", form.memory_mib),
            CreateVmFocus::Memory,
            "←/→ or click a side; 256 MiB steps",
        ),
    ];
    for (index, (label, value, focus, hint)) in field_specs.iter().enumerate() {
        let row = if compact {
            index as u16
        } else {
            index as u16 * 2
        };
        let (_, hit) = field_hit(
            frame,
            chunks[0],
            row,
            label,
            value,
            form.focus == *focus,
            if compact { "" } else { hint },
            index,
        );
        fields.push(hit);
    }

    let config_inner = chunks[1];
    let visible = config_inner.height.saturating_sub(1).max(1) as usize;
    let config_offset = form.config_cursor.saturating_sub(visible.saturating_sub(1));
    let config_pane = scroll_pane(config_inner, form.configs.len() + 2, config_offset);
    let offset = config_pane.hit.map_or(0, |hit| hit.offset);
    let mut rows = Vec::new();
    for (index, _) in form.configs.iter().enumerate() {
        // The header occupies the first body line, so config `index` follows.
        let body_row = 1 + index;
        let Some(offset_row) = body_row.checked_sub(offset) else {
            continue;
        };
        if offset_row >= config_pane.content.height as usize {
            break;
        }
        rows.push(RowHit {
            rect: Rect {
                x: config_pane.content.x,
                y: config_pane.content.y + offset_row as u16,
                width: config_pane.content.width,
                height: 1,
            },
            index,
        });
    }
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
            Style::default().fg(crate::theme::RED),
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

    let footer = hint_line(frame, app, chunks[2], &footer_hints);
    ModalHits {
        footer,
        fields,
        rows,
        scroll: config_pane.hit,
        ..ModalHits::default()
    }
}

/// Number of hint rows [`hint_bar`] needs at `width`, mirroring its wrap rule.
fn hint_rows(width: u16, hints: &[Hint<'_>]) -> u16 {
    let max = u32::from(width);
    if max == 0 || hints.is_empty() {
        return 1;
    }
    let mut rows = 1u16;
    let mut x = 0u32;
    for hint in hints {
        let chip = format!(" <{}> {} ", hint.key, hint.label).width() as u32;
        if chip == 0 {
            continue;
        }
        if x + chip > max {
            rows = rows.saturating_add(1);
            x = 0;
            if chip > max {
                continue;
            }
        }
        x += chip + 1;
    }
    rows
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::*;
    use hegn_tui_app::app::{CreateVmForm, Modal};

    #[test]
    fn create_vm_modal_renders_fields_and_configs() {
        let (_dir, mut app) = app();
        app.modal = Some(Modal::CreateVm(CreateVmForm::new(
            Some(hegn_config::Harness::Opencode),
            hegn_config::Shell::Bash,
            4,
            4096,
        )));
        let (text, hits) = render(&app);
        assert!(text.contains("new VM"), "{text}");
        assert!(text.contains("OpenCode"), "{text}");
        assert!(text.contains("Bash"), "{text}");
        assert!(text.contains("4096"), "{text}");
        assert!(text.contains("configs"), "{text}");
        assert!(text.contains("Rust"), "{text}");
        assert!(text.contains("harness preset only"), "{text}");
        assert!(hits.footer.iter().any(|h| h.action == ActionId::SubmitVm));
        assert_eq!(
            hits.fields.iter().map(|hit| hit.index).collect::<Vec<_>>(),
            vec![0, 1, 2, 3, 4],
            "name, harness, shell, vCPUs and memory are clickable"
        );
        assert!(
            hits.fields
                .iter()
                .all(|hit| hit.rect.height == 1 && hit.rect.width > 0),
            "{:?}",
            hits.fields
        );
        assert_eq!(
            hits.rows.len(),
            CreateVmForm::new(
                Some(hegn_config::Harness::Opencode),
                hegn_config::Shell::Bash,
                4,
                4096
            )
            .configs
            .len(),
            "every visible config row is clickable"
        );
        assert_eq!(
            hits.rows.first().map(|hit| hit.index),
            Some(0),
            "config rows preserve their index"
        );
    }

    #[test]
    fn create_vm_modal_renders_none_harness_and_shell_choice() {
        let (_dir, mut app) = app();
        let mut form = CreateVmForm::new(None, hegn_config::Shell::Fish, 2, 2048);
        form.shell = hegn_config::Shell::Zsh;
        app.modal = Some(Modal::CreateVm(form));
        let (text, _) = render(&app);
        assert!(text.contains("none"), "{text}");
        assert!(text.contains("◀ Zsh ▶"), "{text}");
        assert!(text.contains("Shell"), "{text}");
    }

    #[test]
    fn create_vm_modal_keeps_fields_and_actions_visible_on_small_terminals() {
        for (width, height) in [(40, 12), (40, 16)] {
            let (_dir, mut app) = app();
            app.modal = Some(Modal::CreateVm(CreateVmForm::new(
                Some(hegn_config::Harness::Opencode),
                hegn_config::Shell::Fish,
                2,
                2048,
            )));
            let (text, hits) = render_sized(&app, width, height);
            for needle in [
                "new VM",
                "Name",
                "Harness",
                "OpenCode",
                "Shell",
                "Fish",
                "vCPUs",
                "Memory",
                "2048 MiB",
                "<Enter> create",
                "<Esc> cancel",
            ] {
                assert!(
                    text.contains(needle),
                    "{width}x{height} is missing {needle:?}:\n{text}"
                );
            }
            assert_eq!(
                hits.fields.iter().map(|hit| hit.index).collect::<Vec<_>>(),
                vec![0, 1, 2, 3, 4],
                "{width}x{height}: every field stays clickable"
            );
            assert!(
                hits.footer
                    .iter()
                    .any(|hit| hit.action == ActionId::SubmitVm),
                "{width}x{height}: create action stays clickable"
            );
            assert!(
                hits.footer.iter().any(|hit| hit.action == ActionId::Close),
                "{width}x{height}: cancel action stays clickable"
            );
        }
    }
}
