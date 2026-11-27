//! One-line header: breadcrumb on the left, VM status and backend on the right.

use ratatui::Frame;
use ratatui::layout::{Alignment, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;
use unicode_width::UnicodeWidthStr;

use crate::tui::app::{App, Screen, VmUiState};

use super::text::truncate;
use super::theme::{ACCENT, CYAN, GREEN, MUTED, ON_ACCENT, RED, YELLOW, spinner};

/// Below this width the breadcrumb is ellipsized.
pub(crate) const HEADER_TRUNCATE_WIDTH: u16 = 60;
/// Below this width the status/backend cluster is hidden.
pub(crate) const HEADER_HIDE_STATUS_WIDTH: u16 = 40;

pub(crate) fn render_header(frame: &mut Frame, app: &App, area: Rect) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let line = breadcrumb(app);
    let status = status_text(app);

    let mut left_area = area;
    if area.width >= HEADER_HIDE_STATUS_WIDTH {
        let status_width = (format!(" {} ", status.0).width() as u16).min(area.width);
        left_area.width = area.width.saturating_sub(status_width);
        if left_area.width > 2 {
            let right = Rect {
                x: area.x + area.width.saturating_sub(status_width),
                y: area.y,
                width: status_width,
                height: 1,
            };
            frame.render_widget(
                Paragraph::new(Line::from(Span::styled(
                    format!(" {} ", status.0),
                    Style::default().fg(status.1),
                )))
                .alignment(Alignment::Right),
                right,
            );
        }
    }

    let rendered = if area.width < HEADER_TRUNCATE_WIDTH {
        truncate_line(line, left_area.width as usize)
    } else {
        line
    };
    frame.render_widget(Paragraph::new(rendered), left_area);
}

fn breadcrumb(app: &App) -> Line<'static> {
    let mut spans = vec![
        Span::styled(
            " hegn ",
            Style::default()
                .fg(ON_ACCENT)
                .bg(ACCENT)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(" ▸ ", Style::default().fg(ACCENT)),
    ];
    match app.screen {
        Screen::Dashboard => {
            spans.push(Span::styled(
                "Dashboard",
                Style::default().fg(CYAN).add_modifier(Modifier::BOLD),
            ));
        }
        Screen::Project => {
            let project = app.active_project();
            let name = project
                .map(|project| project.name.clone())
                .unwrap_or_else(|| "project".to_string());
            spans.push(Span::styled(
                name,
                Style::default().fg(CYAN).add_modifier(Modifier::BOLD),
            ));
            let vm = project
                .and_then(|project| app.project_vm_name(&project.path))
                .map(str::to_string)
                .or_else(|| app.attached_vm.clone());
            if let Some(vm) = vm {
                spans.push(Span::styled(" ▸ ", Style::default().fg(ACCENT)));
                spans.push(Span::styled(
                    vm,
                    Style::default().fg(ACCENT).add_modifier(Modifier::BOLD),
                ));
            }
        }
        Screen::Vm => {
            spans.push(Span::styled("VM", Style::default().fg(CYAN)));
            if let Some(vm) = &app.vm_open {
                spans.push(Span::styled(" ▸ ", Style::default().fg(ACCENT)));
                spans.push(Span::styled(
                    vm.clone(),
                    Style::default().fg(ACCENT).add_modifier(Modifier::BOLD),
                ));
            }
        }
    }
    Line::from(spans)
}

fn status_text(app: &App) -> (String, ratatui::style::Color) {
    let (label, color) = match app.vm.state {
        VmUiState::Running => ("● running".to_string(), GREEN),
        VmUiState::Starting => (format!("{} starting", spinner(app.tick())), YELLOW),
        VmUiState::Paused => ("Ⅱ paused".to_string(), YELLOW),
        VmUiState::Failed => ("✕ failed".to_string(), RED),
        VmUiState::Stopped => {
            if app.screen == Screen::Dashboard && app.vms.is_empty() {
                ("○ no VM".to_string(), MUTED)
            } else {
                ("○ stopped".to_string(), MUTED)
            }
        }
    };
    (format!("{label}  {}", app.vm.backend), color)
}

/// Head-truncate a styled line to `max` columns, keeping its spans.
fn truncate_line(line: Line<'static>, max: usize) -> Line<'static> {
    let mut used = 0usize;
    let mut spans = Vec::new();
    for span in line.spans {
        let width = span.content.width();
        let remaining = max.saturating_sub(used);
        if remaining == 0 {
            break;
        }
        if width <= remaining {
            used += width;
            spans.push(span);
        } else {
            spans.push(Span::styled(truncate(&span.content, remaining), span.style));
            break;
        }
    }
    Line::from(spans)
}

#[cfg(test)]
mod tests {
    use crate::tui::ui::test_support::*;

    #[test]
    fn header_is_one_line_with_breadcrumb_and_status() {
        let (_dir, app) = app();
        let (text, _) = render_sized(&app, 120, 24);
        let first = text.lines().next().unwrap();
        assert!(first.contains("hegn"), "{text}");
        assert!(first.contains("Dashboard"), "{text}");
        assert!(first.contains("cloud-hypervisor"), "{text}");
        assert!(text.contains("projects"), "{text}");
    }

    #[test]
    fn header_stays_one_line_at_eighty_and_one_twenty_columns() {
        let (_dir, app) = app();
        for (width, height) in [(80, 24), (120, 40)] {
            let (text, _) = render_sized(&app, width, height);
            let first = text.lines().next().unwrap();
            assert!(first.contains("hegn"), "{width}x{height}:\n{text}");
            assert!(
                first.contains("cloud-hypervisor"),
                "{width}x{height}:\n{text}"
            );
            assert!(!first.contains('\u{2500}'), "the header has no border");
        }
    }

    #[test]
    fn header_hides_the_status_on_a_narrow_terminal() {
        let (_dir, app) = app();
        let (text, _) = render_sized(&app, 38, 16);
        let first = text.lines().next().unwrap();
        assert!(first.contains("hegn"), "{text}");
        assert!(
            !first.contains("cloud-hypervisor"),
            "status is hidden below 40 columns:\n{text}"
        );
    }

    #[test]
    fn header_truncates_the_breadcrumb_below_sixty_columns() {
        let (_dir, mut app) = app();
        let project = app.config.projects_root.join("a-very-long-project-name");
        std::fs::create_dir_all(&project).unwrap();
        app.projects[0].name = "a-very-long-project-name".into();
        app.projects[0].path = project.clone();
        app.screen = crate::tui::app::Screen::Project;
        app.open_project = Some(project);
        let (text, _) = render_sized(&app, 55, 20);
        let first = text.lines().next().unwrap();
        assert!(first.contains('…'), "breadcrumb is ellipsized:\n{text}");
    }
}
