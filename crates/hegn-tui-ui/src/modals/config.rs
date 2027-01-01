//! Global, VM and project settings modals.

use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span, Text};
use ratatui::widgets::Paragraph;
use unicode_width::UnicodeWidthStr;

use hegn_tui_app::app::{ActionId, App, ConfigStepHit, ConfigTabHit, RowHit};
use hegn_tui_app::form::{ConfigField, ConfigForm, ConfigRow, FieldKind};

use super::super::ModalHits;
use super::super::text::{fit_line, tail, truncate, wrap_text};
use super::super::theme::{ACCENT, BORDER, CYAN, GREEN, MUTED, ON_ACCENT, RED, TEXT, YELLOW};
use super::super::widgets::{Chrome, Hint, chrome, hint_line, render_scrollbar, scroll_pane};
use super::message::render_message;

pub(crate) const CONFIG_LABEL_WIDTH: usize = 20;
/// ` ‹ ›` plus the value column: two chevrons with breathing room.
pub(crate) const CONFIG_CONTROLS_WIDTH: usize = 4;
/// Below this list width the settings form stacks label and value.
pub(crate) const CONFIG_NARROW_WIDTH: u16 = 48;

pub(crate) fn render_config_form(
    frame: &mut Frame,
    app: &App,
    form: &ConfigForm,
    area: Rect,
) -> ModalHits {
    let title = if form.dirty() {
        format!("{} · unsaved", form.title)
    } else {
        form.title.clone()
    };
    let inner = chrome(frame, area, &Chrome::new(&title, 84, 88));
    if inner.width < 24 || inner.height < 4 {
        return ModalHits::default();
    }

    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(1),
            Constraint::Min(3),
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Length(1),
        ])
        .split(inner);
    let body = chunks[1];
    // Narrow terminals stack the label above the value instead of drawing a
    // label column beside a value column.
    let narrow = body.width < CONFIG_NARROW_WIDTH;
    let row_height = if narrow { 2 } else { 1 };
    let height = body.height.max(1) as usize;
    let rows = form.rows();
    let selected = form.selected_row();
    let visible_rows = (height / row_height).max(1);
    // Stateless scrolling: keep the cursor visible. The wheel moves the
    // selection, so the viewport follows automatically.
    let offset = selected.saturating_sub(visible_rows.saturating_sub(1));
    let pane = scroll_pane(body, rows.len() * row_height, offset * row_height);
    let list = pane.content;

    // Page tabs. Every page is a click target; `[`/`]` cycles them and the
    // leading number selects one directly. When the terminal is too narrow for
    // all tabs, drop leading tabs so the active page stays visible.
    let pages = form.pages();
    let labels: Vec<String> = pages
        .iter()
        .enumerate()
        .map(|(index, page)| format!(" {} {} ", index + 1, page.label()))
        .collect();
    let widths: Vec<usize> = labels.iter().map(|label| label.width()).collect();
    let available = chunks[0].width as usize;
    let current = pages
        .iter()
        .position(|page| *page == form.page())
        .unwrap_or(0);
    let mut start = 0usize;
    while start < current {
        let needed: usize = widths[start..].iter().sum::<usize>() + pages.len() - 1 - start;
        if needed <= available {
            break;
        }
        start += 1;
    }
    let mut config_tabs = Vec::new();
    let mut tab_spans = Vec::new();
    let mut tab_x = chunks[0].x;
    for index in start..pages.len() {
        let page = &pages[index];
        if index > start {
            tab_spans.push(Span::raw(" "));
            tab_x = tab_x.saturating_add(1);
        }
        let label = &labels[index];
        let width = (label.width() as u16).min(chunks[0].width.saturating_sub(tab_x - chunks[0].x));
        if width == 0 {
            break;
        }
        let style = if *page == form.page() {
            Style::default()
                .fg(ON_ACCENT)
                .bg(CYAN)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(MUTED)
        };
        tab_spans.push(Span::styled(label.clone(), style));
        config_tabs.push(ConfigTabHit {
            rect: Rect {
                x: tab_x,
                y: chunks[0].y,
                width,
                height: 1,
            },
            page: *page,
        });
        tab_x = tab_x.saturating_add(width);
    }
    frame.render_widget(
        Paragraph::new(Line::from(tab_spans)).style(Style::default()),
        chunks[0],
    );

    let mut lines = Vec::with_capacity(visible_rows * row_height);
    let mut config_hits = Vec::new();
    let mut steppers = Vec::new();
    for (index, row) in rows.iter().enumerate().skip(offset).take(visible_rows) {
        let y = list.y + ((index - offset) * row_height) as u16;
        let row_rect = Rect {
            x: list.x,
            y,
            width: list.width,
            height: row_height as u16,
        };
        match row {
            ConfigRow::Group(name) => {
                let label = format!(" ── {name} ");
                let fill = (list.width as usize)
                    .saturating_sub(label.width())
                    .min(list.width as usize);
                lines.push(Line::from(vec![
                    Span::styled(
                        label,
                        Style::default().fg(MUTED).add_modifier(Modifier::BOLD),
                    ),
                    Span::styled("─".repeat(fill), Style::default().fg(BORDER)),
                ]));
                if narrow {
                    lines.push(Line::default());
                }
            }
            ConfigRow::Note(note) => {
                lines.push(Line::from(Span::styled(
                    truncate(&format!("   {note}"), list.width as usize),
                    Style::default().fg(MUTED).add_modifier(Modifier::ITALIC),
                )));
                if narrow {
                    lines.push(Line::default());
                }
            }
            ConfigRow::Field(field) => {
                config_hits.push(RowHit {
                    rect: row_rect,
                    index,
                });
                let (field_lines, mut row_steppers) =
                    config_field_lines(app, form, *field, index, row_rect, narrow);
                lines.extend(field_lines);
                steppers.append(&mut row_steppers);
            }
        }
    }
    frame.render_widget(
        Paragraph::new(Text::from(lines)).style(Style::default()),
        list,
    );
    render_scrollbar(frame, app, &pane);

    // File path on the left, dirty/saved marker on the right.
    let info = chunks[2];
    let marker = if form.dirty() {
        ("● unsaved", YELLOW)
    } else if form.status.is_some() {
        (form.status.as_deref().unwrap_or_default(), GREEN)
    } else {
        ("", MUTED)
    };
    let reserved = (marker.0.width() as u16).saturating_add(2);
    frame.render_widget(
        Paragraph::new(Span::styled(
            format!(
                " {}",
                truncate(
                    &form.path.display().to_string(),
                    info.width.saturating_sub(reserved) as usize
                )
            ),
            Style::default().fg(MUTED),
        )),
        info,
    );
    if !marker.0.is_empty() {
        let width = marker.0.width() as u16;
        frame.render_widget(
            Paragraph::new(Span::styled(marker.0, Style::default().fg(marker.1))),
            Rect {
                x: info.x + info.width.saturating_sub(width),
                y: info.y,
                width,
                height: 1,
            },
        );
    }

    let hint = if let Some(error) = &form.error {
        Span::styled(
            format!(" {error}"),
            Style::default().fg(RED).add_modifier(Modifier::BOLD),
        )
    } else if form.is_editing() {
        Span::styled(
            " Enter apply · Esc cancel".to_string(),
            Style::default().fg(YELLOW),
        )
    } else {
        let pages_hint = if form.pages().len() > 1 {
            format!(" · [ ] or 1-{} page", form.pages().len())
        } else {
            String::new()
        };
        Span::styled(
            format!(" ↑↓ select · ←→ or click change · Enter edit/toggle{pages_hint} · Esc close"),
            Style::default().fg(MUTED),
        )
    };
    frame.render_widget(
        Paragraph::new(fit_line(Line::from(hint), chunks[3].width as usize)),
        chunks[3],
    );

    let footer = hint_line(
        frame,
        app,
        chunks[4],
        &[
            Hint::new("Ctrl-S", "save", ActionId::SaveConfig, "hegn config set"),
            Hint::new("e", "edit file", ActionId::EditConfig, "hegn config edit"),
            Hint::new("r", "revert", ActionId::ReloadConfig, "hegn config show"),
            Hint::new("Esc", "close", ActionId::Close, "—"),
        ],
    );

    ModalHits {
        footer,
        config: config_hits,
        config_steppers: steppers,
        config_tabs,
        fields: Vec::new(),
        rows: Vec::new(),
        scroll: pane.hit,
    }
}

/// Build a settings row (or two stacked lines on narrow terminals) and its
/// chevron hit boxes.
pub(crate) fn config_field_lines(
    app: &App,
    form: &ConfigForm,
    field: ConfigField,
    index: usize,
    rect: Rect,
    narrow: bool,
) -> (Vec<Line<'static>>, Vec<ConfigStepHit>) {
    let selected = index == form.selected_row();
    let hovered = app.config_hover == Some(index) && !selected;
    let base = if selected {
        Style::default()
            .fg(ON_ACCENT)
            .bg(CYAN)
            .add_modifier(Modifier::BOLD)
    } else if hovered {
        Style::default().fg(CYAN)
    } else {
        Style::default().fg(TEXT)
    };
    let muted = if selected {
        Style::default().fg(ON_ACCENT).bg(CYAN)
    } else if hovered {
        Style::default().fg(CYAN)
    } else {
        Style::default().fg(MUTED)
    };
    let accent = if selected {
        Style::default()
            .fg(ON_ACCENT)
            .bg(CYAN)
            .add_modifier(Modifier::BOLD)
    } else {
        Style::default().fg(ACCENT).add_modifier(Modifier::BOLD)
    };
    let editing = selected && form.editing_buffer(field).is_some();
    let value_style = if editing {
        Style::default()
            .fg(if selected { ON_ACCENT } else { YELLOW })
            .bg(if selected { CYAN } else { Color::Reset })
            .add_modifier(Modifier::BOLD | Modifier::UNDERLINED)
    } else {
        base
    };

    let width = rect.width as usize;
    let label_width = CONFIG_LABEL_WIDTH.min(width.saturating_sub(CONFIG_CONTROLS_WIDTH + 4));
    let value_width = if narrow {
        width.saturating_sub(3 + CONFIG_CONTROLS_WIDTH).max(2)
    } else {
        width
            .saturating_sub(3 + label_width + CONFIG_CONTROLS_WIDTH)
            .max(2)
    };
    let kind = field.kind();

    let raw = form.value(field);
    let display = if let Some(buffer) = form.editing_buffer(field) {
        format!("[{}▌]", tail(buffer, value_width.saturating_sub(3)))
    } else if kind == FieldKind::Bool {
        format!("[{}] {raw}", if raw == "on" { "x" } else { " " })
    } else {
        raw
    };
    let shown = truncate(&display, value_width);
    let mut value = shown.clone();
    value.push_str(&" ".repeat(value_width.saturating_sub(shown.width())));

    let marker = if selected { "▸" } else { " " };
    let mut spans = if narrow {
        vec![
            Span::styled("   ", base),
            Span::styled(value.clone(), value_style),
        ]
    } else {
        vec![
            Span::styled(format!(" {marker} "), base),
            Span::styled(format!("{:<label_width$}", field.label()), base),
            Span::styled(value, value_style),
        ]
    };

    let mut steppers = Vec::new();
    let right = rect.x + rect.width.saturating_sub(1);
    let value_y = if narrow { rect.y + 1 } else { rect.y };
    match kind {
        FieldKind::Choice | FieldKind::Integer { .. } => {
            spans.push(Span::styled(" ", base));
            spans.push(Span::styled("‹", accent));
            spans.push(Span::styled(" ", base));
            spans.push(Span::styled("›", accent));
            steppers.push(ConfigStepHit {
                rect: Rect {
                    x: right.saturating_sub(2),
                    y: value_y,
                    width: 1,
                    height: 1,
                },
                field,
                step: -1,
            });
            steppers.push(ConfigStepHit {
                rect: Rect {
                    x: right,
                    y: value_y,
                    width: 1,
                    height: 1,
                },
                field,
                step: 1,
            });
        }
        FieldKind::Locked => spans.push(Span::styled("    ", muted)),
        FieldKind::Action => spans.push(Span::styled("  ↵ ", accent)),
        FieldKind::Bool | FieldKind::Text => spans.push(Span::styled("    ", base)),
    }

    let lines = if narrow {
        vec![
            Line::from(vec![
                Span::styled(format!(" {marker} "), base),
                Span::styled(field.label().to_string(), base),
            ]),
            Line::from(spans),
        ]
    } else {
        vec![Line::from(spans)]
    };
    (lines, steppers)
}

const PROJECT_CONFIG_WIDTH: u16 = 76;
const PROJECT_CONFIG_HEIGHT: u16 = 66;

pub(crate) fn render_project_config(
    frame: &mut Frame,
    app: &App,
    form: &hegn_tui_app::app::ProjectConfigForm,
    area: Rect,
) -> ModalHits {
    let marker = |row: usize| if form.row == row { "›" } else { " " };
    let launch_value = match &form.launch {
        Some(name) if name == hegn_config::launch::HARNESS => "harness".to_string(),
        Some(name) => name.clone(),
        None => match &app.config.launch.default {
            Some(default) => format!("global default ({default})"),
            None => "global default (none)".to_string(),
        },
    };
    let integration_value = match form.integration {
        None => format!("global default ({})", app.config.launch.integration.label()),
        Some(integration) => match integration.resolve() {
            resolved if resolved != integration => {
                format!("{} → {}", integration.label(), resolved.label())
            }
            _ => integration.label().to_string(),
        },
    };
    let auto_start_value = match form.auto_start {
        Some(true) => "on".to_string(),
        Some(false) => "off".to_string(),
        None => format!(
            "global default ({})",
            if app.config.launch.auto_start {
                "on"
            } else {
                "off"
            }
        ),
    };
    let read_only_value = if form.vm.is_none() {
        "unavailable (assign to a VM first)".to_string()
    } else if !form.read_only_editable {
        format!(
            "inherited from parent ({})",
            if form.read_only { "on" } else { "off" }
        )
    } else if form.read_only {
        "on".to_string()
    } else {
        "off".to_string()
    };
    let availability: Vec<String> = [
        hegn_config::launch::Integration::Tmux,
        hegn_config::launch::Integration::Herdr,
    ]
    .into_iter()
    .map(|integration| {
        format!(
            "{} {}",
            integration.label(),
            if integration.available() {
                "available"
            } else {
                "unavailable"
            }
        )
    })
    .collect();
    let mut body = format!(
        "Project  {}\nFile     {}\n\n\
         {} Launch command   {}\n\
         {} Integration      {}\n\
         {} Auto-launch      {}\n\
         {} Read-only export {}\n\n\
         Presentation only: the harness and tools live in the VM's vm.toml.\n\
         Read-only is a registry export flag and applies on the next VM start.\n\
         ↑/↓ row · ←/→ value · Enter save · r save + launch\n\
         {}\n\
         Inside tmux, Ctrl-B is the tmux prefix — Ctrl-] detaches hegn.",
        form.project.display(),
        form.project.join(hegn_project::PROJECT_META_FILE).display(),
        marker(0),
        launch_value,
        marker(1),
        integration_value,
        marker(2),
        auto_start_value,
        marker(3),
        read_only_value,
        availability.join(" · "),
    );
    if let Some(error) = &form.error {
        body.push_str(&format!("\n\n{error}"));
    }
    let chrome_rect =
        super::super::theme::centered(area, PROJECT_CONFIG_WIDTH, PROJECT_CONFIG_HEIGHT);
    let inner = Rect {
        x: chrome_rect.x.saturating_add(1),
        y: chrome_rect.y.saturating_add(1),
        width: chrome_rect.width.saturating_sub(2),
        height: chrome_rect.height.saturating_sub(2),
    };
    // `render_message` wraps every body line independently, so a long project
    // or file path shifts the Launch/Integration/Auto-launch rows down. Count
    // the wrapped lines up to each row instead of assuming a fixed offset. The
    // message is rendered without scrolling, so no offset is applied here.
    let wrap_width = inner.width.saturating_sub(1) as usize;
    let mut body_starts = Vec::new();
    let mut wrapped_lines = 0usize;
    for line in body.lines() {
        body_starts.push(wrapped_lines);
        wrapped_lines += wrap_text(line, wrap_width).len().max(1);
    }
    let body_height = inner.height.saturating_sub(1) as usize;
    let mut rows = Vec::new();
    for index in 0..hegn_tui_app::app::ProjectConfigForm::ROWS {
        let Some(start) = body_starts.get(3 + index).copied() else {
            break;
        };
        if start >= body_height {
            break;
        }
        rows.push(RowHit {
            rect: Rect {
                x: inner.x.saturating_add(1),
                y: inner.y.saturating_add(start as u16),
                width: inner.width.saturating_sub(2),
                height: 1,
            },
            index,
        });
    }
    let (footer, scroll) = render_message(
        frame,
        app,
        area,
        PROJECT_CONFIG_WIDTH,
        PROJECT_CONFIG_HEIGHT,
        1,
        "project settings",
        &body,
        CYAN,
        0,
        &[
            Hint::new(
                "Enter",
                "Save",
                ActionId::ProjectConfigSave,
                "hegn project info",
            ),
            Hint::new(
                "r",
                "Save + launch",
                ActionId::ProjectConfigLaunch,
                "hegn project info",
            ),
            Hint::new("Esc", "Cancel", ActionId::Cancel, "hegn project info"),
        ],
    );
    ModalHits {
        footer,
        rows,
        scroll,
        ..ModalHits::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::*;
    use hegn_tui_app::app::{Modal, Screen};

    #[test]
    fn project_settings_modal_lists_launch_and_integration() {
        let (_dir, mut app) = app();
        let project = app.config.projects_root.join("demo");
        std::fs::create_dir_all(&project).unwrap();
        app.screen = Screen::Project;
        app.open_project = Some(project.clone());
        app.modal = Some(Modal::ProjectConfig(
            hegn_tui_app::app::ProjectConfigForm::new(
                project,
                &hegn_project::ProjectMeta {
                    launch: Some(hegn_config::launch::HARNESS.into()),
                    integration: Some(hegn_config::launch::Integration::Herdr),
                    ..hegn_project::ProjectMeta::default()
                },
                None,
            ),
        ));
        let (text, hits) = render(&app);
        assert!(text.contains("project settings"), "{text}");
        assert!(text.contains("Launch command"), "{text}");
        assert!(text.contains("herdr"), "{text}");
        assert!(text.contains("Presentation only"), "{text}");
        assert!(text.contains("Read-only export"), "{text}");
        assert!(text.contains("Save + launch"), "{text}");
        assert!(
            hits.footer
                .iter()
                .any(|hit| hit.action == ActionId::ProjectConfigLaunch)
        );
        assert_eq!(
            hits.rows.iter().map(|hit| hit.index).collect::<Vec<_>>(),
            vec![0, 1, 2, 3],
            "launch, integration, auto-launch and read-only are clickable"
        );
        let lines: Vec<&str> = text.lines().collect();
        for (hit, needle) in hits.rows.iter().zip([
            "Launch command",
            "Integration",
            "Auto-launch",
            "Read-only export",
        ]) {
            let expected = lines
                .iter()
                .position(|line| line.contains(needle))
                .unwrap_or_else(|| panic!("missing {needle}:\n{text}"));
            assert_eq!(
                hit.rect.y as usize, expected,
                "{needle} must map to its rendered body row"
            );
        }
    }

    #[test]
    fn project_settings_rows_follow_wrapped_paths() {
        let (_dir, mut app) = app();
        let project = app.config.projects_root.join("x".repeat(140));
        app.screen = Screen::Project;
        app.open_project = Some(project.clone());
        app.modal = Some(Modal::ProjectConfig(
            hegn_tui_app::app::ProjectConfigForm::new(
                project,
                &hegn_project::ProjectMeta::default(),
                None,
            ),
        ));
        let (text, hits, _) = render_buffer(&app, 100, 40);
        assert_eq!(hits.rows.len(), 4);
        let lines: Vec<&str> = text.lines().collect();
        for (hit, needle) in hits.rows.iter().zip([
            "Launch command",
            "Integration",
            "Auto-launch",
            "Read-only export",
        ]) {
            let expected = lines
                .iter()
                .position(|line| line.contains(needle))
                .unwrap_or_else(|| panic!("missing {needle}:\n{text}"));
            assert_eq!(
                hit.rect.y as usize, expected,
                "{needle} must stay clickable when the header wraps"
            );
        }
    }

    #[test]
    fn config_modal_renders_clickable_tabs() {
        let (_dir, mut app) = app();
        let path = app.config.state_dir.join("config.toml");
        app.modal = Some(Modal::Config(hegn_tui_app::form::ConfigForm::global(
            app.config.clone(),
            path,
        )));
        let (text, hits) = render_sized(&app, 100, 40);
        assert!(text.contains(" 1 General "), "{text}");
        assert!(text.contains(" 2 Profiles "), "{text}");
        assert!(text.contains(" 3 Local LLM "), "{text}");
        assert!(text.contains(" 4 Updates "), "{text}");
        assert!(text.contains("General"), "{text}");
        assert!(text.contains("Profiles"), "{text}");
        assert!(text.contains("Local LLM"), "{text}");
        assert!(text.contains("1-4 page"), "{text}");
        assert_eq!(hits.config_tabs.len(), 4);
        assert!(
            hits.config_tabs
                .iter()
                .any(|hit| hit.page == hegn_tui_app::form::ConfigPage::Profiles)
        );
        assert!(
            hits.config_tabs
                .iter()
                .any(|hit| hit.page == hegn_tui_app::form::ConfigPage::LocalLlm)
        );
        assert!(
            hits.config_tabs
                .iter()
                .any(|hit| hit.page == hegn_tui_app::form::ConfigPage::Updates)
        );
    }

    #[test]
    fn config_modal_keeps_the_active_tab_visible_when_narrow() {
        let (_dir, mut app) = app();
        let path = app.config.state_dir.join("config.toml");
        let mut form = hegn_tui_app::form::ConfigForm::global(app.config.clone(), path);
        assert!(form.set_page(hegn_tui_app::form::ConfigPage::Updates));
        app.modal = Some(Modal::Config(form));
        let (text, hits) = render_sized(&app, 40, 20);
        assert!(text.contains("4 Updates"), "{text}");
        assert!(
            hits.config_tabs
                .iter()
                .any(|hit| hit.page == hegn_tui_app::form::ConfigPage::Updates),
            "the active tab must stay clickable:\n{text}"
        );
    }

    #[test]
    fn config_modal_profiles_tab_renders_templates() {
        let (_dir, mut app) = app();
        let path = app.config.state_dir.join("config.toml");
        let mut form = hegn_tui_app::form::ConfigForm::global(app.config.clone(), path);
        assert!(form.set_page(hegn_tui_app::form::ConfigPage::Profiles));
        app.modal = Some(Modal::Config(form));
        let (text, hits) = render_sized(&app, 110, 40);
        assert!(text.contains("Harness profiles"), "{text}");
        assert!(text.contains("opencode.toml"), "{text}");
        assert!(text.contains("missing"), "{text}");
        assert!(!hits.config.is_empty(), "profile rows must be clickable");
    }

    #[test]
    fn config_modal_stacks_label_and_value_when_narrow() {
        let (_dir, mut app) = app();
        let path = app.config.state_dir.join("config.toml");
        app.modal = Some(Modal::Config(hegn_tui_app::form::ConfigForm::global(
            app.config.clone(),
            path,
        )));
        let (text, hits) = render_sized(&app, 50, 24);
        let lines: Vec<&str> = text.lines().collect();
        assert!(
            lines.iter().any(|line| line.contains("▸ Harness")),
            "the selected label gets its own line:\n{text}"
        );
        assert!(
            lines
                .iter()
                .any(|line| line.contains("▸ Harness") && !line.contains("none")),
            "the value moves below the label:\n{text}"
        );
        assert!(
            hits.config.iter().any(|row| row.rect.height == 2),
            "stacked settings rows are two lines tall"
        );
        assert!(hits.modal_scroll.is_some());
    }

    #[test]
    fn config_modal_renders_editable_rows_and_hit_boxes() {
        let (_dir, mut app) = app();
        let path = app.config.state_dir.join("config.toml");
        app.modal = Some(Modal::Config(hegn_tui_app::form::ConfigForm::global(
            app.config.clone(),
            path,
        )));
        let (text, hits) = render(&app);
        assert!(text.contains("global settings"), "{text}");
        assert!(text.contains("Runtime"), "{text}");
        assert!(text.contains("Harness"), "{text}");
        assert!(text.contains("Shell"), "{text}");
        assert!(text.contains("none"), "{text}");
        assert!(text.contains("Bash"), "{text}");
        assert!(!text.contains("OpenCode")); // only the current value is shown
        assert!(text.contains('‹'), "{text}");
        assert!(text.contains("Ctrl-S"), "{text}");
        assert!(!hits.config.is_empty(), "settings rows must be clickable");
        assert!(
            !hits.config_steppers.is_empty(),
            "choice and number rows expose steppers"
        );
        assert!(
            hits.footer
                .iter()
                .any(|hit| hit.action == ActionId::SaveConfig)
        );
        assert!(
            hits.footer
                .iter()
                .any(|hit| hit.action == ActionId::EditConfig)
        );
        let mut ys: Vec<u16> = hits.config.iter().map(|row| row.rect.y).collect();
        ys.sort_unstable();
        let distinct = ys.len();
        ys.dedup();
        assert_eq!(ys.len(), distinct, "every settings row gets its own line");
    }

    #[test]
    fn config_modal_scrolls_to_shell_dir() {
        let (_dir, mut app) = app();
        let path = app.config.state_dir.join("config.toml");
        let mut form = hegn_tui_app::form::ConfigForm::global(app.config.clone(), path);
        let row = hegn_tui_app::form::row_of(
            hegn_tui_app::form::ConfigKind::Global,
            ConfigField::ShellDir,
        )
        .unwrap();
        assert!(form.select_row(row));
        app.modal = Some(Modal::Config(form));
        let (text, _) = render(&app);
        assert!(text.contains("Shell dir"), "{text}");
        assert!(
            text.contains(&app.config.shell_dir.display().to_string()),
            "{text}"
        );
    }

    #[test]
    fn vm_config_modal_marks_read_only_context() {
        let (_dir, mut app) = app();
        let vm = hegn_config::vm::VmConfig {
            name: "demo".into(),
            primary: Some("demo".into()),
            ..hegn_config::vm::VmConfig::default()
        };
        app.modal = Some(Modal::Config(hegn_tui_app::form::ConfigForm::vm(
            vm,
            app.config.clone(),
        )));
        let (text, hits) = render(&app);
        assert!(text.contains("VM 'demo' settings"), "{text}");
        assert!(text.contains(" 1 General "), "{text}");
        assert!(!text.contains(" 2 Profiles"), "{text}");
        assert!(text.contains("read-only"), "{text}");
        assert!(text.contains("demo"), "{text}");
        assert!(
            hits.config.iter().any(|row| row.rect.height == 1),
            "vm settings must be clickable"
        );
    }
}
