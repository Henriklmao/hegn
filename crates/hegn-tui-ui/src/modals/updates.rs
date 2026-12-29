//! Guest update modal: selectable categories, progress and apply status.

use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;
use unicode_width::UnicodeWidthStr;

use hegn_tui_app::app::{ActionId, App, UpdateModalState};

use super::super::ModalHits;
use super::super::text::truncate;
use super::super::theme::{ACCENT, CYAN, GREEN, MUTED, RED, TEXT, YELLOW, spinner};
use super::super::widgets::{Chrome, Hint, chrome, hint_line};

fn footer_rows(hints: &[Hint<'_>], width: u16) -> u16 {
    let needed: usize = hints
        .iter()
        .map(|hint| format!(" <{}> {} ", hint.key, hint.label).width() + 1)
        .sum();
    if needed > width as usize { 2 } else { 1 }
}

pub(crate) fn render_updates(
    frame: &mut Frame,
    app: &App,
    state: &UpdateModalState,
    area: Rect,
) -> ModalHits {
    let title = format!("Updates · {}", state.vm);
    let inner = chrome(frame, area, &Chrome::new(&title, 76, 66));
    if inner.width < 16 || inner.height < 3 {
        return ModalHits::default();
    }
    let hints = [
        Hint::new("↑", "up", ActionId::UpdateModalUp, "—"),
        Hint::new("↓", "down", ActionId::UpdateModalDown, "—"),
        Hint::new("Space", "toggle", ActionId::UpdateModalToggle, "—"),
        Hint::new("m", "major", ActionId::UpdateModalToggleMajor, "—"),
        Hint::new(
            "a",
            "apply",
            ActionId::UpdateModalApply,
            "hegn update apply",
        ),
        Hint::new("Esc", "close", ActionId::UpdateModalClose, "—"),
    ];
    let rows = footer_rows(&hints, inner.width);
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Min(1), Constraint::Length(rows)])
        .split(inner);
    let body = chunks[0];
    let width = body.width as usize;

    // Status lines are pinned below the scrollable rows so a small modal still
    // shows errors, notes and progress while the cursor stays visible.
    let mut status: Vec<Line<'static>> = Vec::new();
    if state.checking {
        status.push(Line::from(vec![
            Span::styled(" ", Style::default()),
            Span::styled(
                format!("{} checking for updates…", spinner(app.tick())),
                Style::default().fg(CYAN).add_modifier(Modifier::BOLD),
            ),
        ]));
    } else if !state.loaded {
        status.push(Line::from(Span::styled(
            " no update status loaded yet",
            Style::default().fg(MUTED),
        )));
    }
    if state.busy {
        status.push(Line::from(Span::styled(
            format!(" {} applying updates…", spinner(app.tick())),
            Style::default().fg(YELLOW).add_modifier(Modifier::BOLD),
        )));
    }
    if let Some(note) = &state.note {
        status.push(Line::from(Span::styled(
            format!(" {}", truncate(note, width.saturating_sub(1))),
            Style::default().fg(YELLOW),
        )));
    }
    if let Some(progress) = &state.progress {
        status.push(Line::from(Span::styled(
            format!(" {}", truncate(progress, width.saturating_sub(1))),
            Style::default().fg(MUTED),
        )));
    }
    if let Some(error) = &state.error {
        status.push(Line::from(Span::styled(
            format!(" {}", truncate(error, width.saturating_sub(1))),
            Style::default().fg(RED).add_modifier(Modifier::BOLD),
        )));
    }

    let status_height = (status.len() as u16).min(body.height.saturating_sub(1));
    let body_chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Min(1), Constraint::Length(status_height)])
        .split(body);
    let rows_area = body_chunks[0];

    let mut row_lines: Vec<Line<'static>> = Vec::new();
    let mut row_starts = [0usize; UpdateModalState::ROWS];
    let mut row_heights = [0usize; UpdateModalState::ROWS];
    // On short terminals show only the selected row's detail so all four rows
    // stay visible without scrolling; tall modals keep every detail line.
    let compact = rows_area.height < (UpdateModalState::ROWS * 2) as u16;
    if state.loaded {
        for row in 0..UpdateModalState::ROWS {
            row_starts[row] = row_lines.len();
            let selected = row == state.cursor;
            let marker = if selected { ">" } else { " " };
            let checkbox = if state.row_selected(row) {
                "[x]"
            } else {
                "[ ]"
            };
            let row_style = if selected {
                Style::default().fg(ACCENT).add_modifier(Modifier::BOLD)
            } else {
                Style::default().fg(TEXT)
            };
            let marker_style = if selected {
                Style::default().fg(ACCENT).add_modifier(Modifier::BOLD)
            } else {
                Style::default().fg(MUTED)
            };
            let check_style = if state.row_selected(row) {
                if selected {
                    row_style
                } else {
                    Style::default().fg(GREEN).add_modifier(Modifier::BOLD)
                }
            } else if selected {
                row_style
            } else {
                Style::default().fg(MUTED)
            };
            let prefix_width = 7usize; // " > [x] "
            let label = truncate(
                &state.row_label(row),
                rows_area.width.saturating_sub(prefix_width as u16) as usize,
            );
            row_lines.push(Line::from(vec![
                Span::styled(format!(" {marker} "), marker_style),
                Span::styled(checkbox.to_string(), check_style),
                Span::styled(" ", Style::default()),
                Span::styled(label, row_style),
            ]));
            let mut height = 1usize;
            let detail = state.row_detail(row);
            if !detail.is_empty() && (!compact || selected) {
                let indent = "     ";
                let max = rows_area.width.saturating_sub(indent.len() as u16) as usize;
                row_lines.push(Line::from(vec![
                    Span::styled(indent, Style::default().fg(MUTED)),
                    Span::styled(
                        truncate(&detail, max.max(1)),
                        Style::default().fg(if selected { CYAN } else { MUTED }),
                    ),
                ]));
                height += 1;
            }
            row_heights[row] = height;
        }
    } else if state.checking {
        row_lines.push(Line::from(""));
    }

    let visible = rows_area.height as usize;
    let offset = if state.loaded && visible > 0 {
        let selected_start = row_starts[state.cursor];
        let selected_end = selected_start + row_heights[state.cursor];
        let min_offset = selected_end.saturating_sub(visible);
        let max_offset = row_lines.len().saturating_sub(visible);
        min_offset.min(max_offset)
    } else {
        0
    };
    let visible_lines: Vec<Line<'static>> =
        row_lines.into_iter().skip(offset).take(visible).collect();
    frame.render_widget(Paragraph::new(visible_lines), rows_area);
    if !status.is_empty() && status_height > 0 {
        frame.render_widget(
            Paragraph::new(
                status
                    .into_iter()
                    .take(status_height as usize)
                    .collect::<Vec<_>>(),
            ),
            body_chunks[1],
        );
    }
    let footer = hint_line(frame, app, chunks[1], &hints);
    ModalHits {
        footer,
        ..ModalHits::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::*;
    use hegn_agent::update::{
        HarnessUpdate, PackageSummary, ToolchainUpdate, UpdateEntries, UpdateState,
    };
    use hegn_tui_app::app::Modal;

    fn entries() -> UpdateEntries {
        UpdateEntries {
            harness: vec![HarnessUpdate {
                name: "opencode".into(),
                current: "1.0.0".into(),
                available: "1.0.1".into(),
                major: false,
                manual_only: false,
            }],
            packages: PackageSummary {
                security: 1,
                regular: 2,
                names: vec!["curl".into(), "bash".into(), "openssl".into()],
            },
            toolchains: vec![ToolchainUpdate {
                slug: "rust".into(),
                available: true,
                current: Some("1.80.0".into()),
                latest: Some("1.81.0".into()),
            }],
            ..UpdateEntries::default()
        }
    }

    fn state() -> UpdateState {
        UpdateState {
            entries: entries(),
            checked_at: Some(chrono::Utc::now()),
            ..UpdateState::default()
        }
    }

    #[test]
    fn update_modal_renders_rows_checks_and_cursor() {
        let (_dir, mut app) = app();
        let mut modal = UpdateModalState::from_state("demo", &state(), false);
        modal.cursor = 1;
        modal.include_packages = false;
        app.modal = Some(Modal::Updates(modal));
        let (text, hits) = render_sized(&app, 110, 36);

        assert!(text.contains("Updates · demo"), "{text}");
        assert!(text.contains("Harness (1)"), "{text}");
        assert!(text.contains("Packages (1 security / 2 regular)"), "{text}");
        assert!(text.contains("Toolchains (1)"), "{text}");
        assert!(text.contains("Allow major updates: off"), "{text}");
        assert!(text.contains("opencode 1.0.0 → 1.0.1"), "{text}");
        assert!(
            text.contains("> [ ]"),
            "cursor marks the packages row:\n{text}"
        );
        assert!(
            text.contains("[x]"),
            "selected rows show a checked box:\n{text}"
        );
        assert!(
            text.contains("major-version upgrades require explicit opt-in"),
            "{text}"
        );
        for action in [
            ActionId::UpdateModalUp,
            ActionId::UpdateModalDown,
            ActionId::UpdateModalToggle,
            ActionId::UpdateModalToggleMajor,
            ActionId::UpdateModalApply,
            ActionId::UpdateModalClose,
        ] {
            assert!(
                hits.footer.iter().any(|hit| hit.action == action),
                "missing footer action {action:?}"
            );
        }
    }

    #[test]
    fn update_modal_renders_checking_and_unloaded_states() {
        let (_dir, mut app) = app();
        let mut modal = UpdateModalState::from_state("demo", &state(), false);
        modal.checking = true;
        modal.loaded = false;
        app.modal = Some(Modal::Updates(modal));
        let (text, _) = render_sized(&app, 100, 30);
        assert!(text.contains("checking for updates…"), "{text}");
        assert!(!text.contains("no update status loaded yet"), "{text}");

        let mut modal = UpdateModalState::from_state("demo", &UpdateState::default(), false);
        modal.loaded = false;
        app.modal = Some(Modal::Updates(modal));
        let (text, _) = render_sized(&app, 100, 30);
        assert!(text.contains("no update status loaded yet"), "{text}");
    }

    #[test]
    fn update_modal_renders_busy_note_progress_and_error() {
        let (_dir, mut app) = app();
        let mut modal = UpdateModalState::from_state("demo", &state(), false);
        modal.busy = true;
        modal.note = Some("helper not installed".into());
        modal.progress = Some("hegn-update: installing packages".into());
        modal.error = Some("update failed: disk full".into());
        app.modal = Some(Modal::Updates(modal));
        let (text, _) = render_sized(&app, 100, 34);
        assert!(text.contains("applying updates…"), "{text}");
        assert!(text.contains("helper not installed"), "{text}");
        assert!(text.contains("hegn-update: installing packages"), "{text}");
        assert!(text.contains("update failed: disk full"), "{text}");
    }

    #[test]
    fn update_modal_footer_wraps_while_keeping_every_hint_clickable() {
        let (_dir, mut app) = app();
        let modal = UpdateModalState::from_state("demo", &state(), false);
        app.modal = Some(Modal::Updates(modal));
        let (text, hits) = render_sized(&app, 80, 30);
        assert!(text.contains("<a> apply"), "{text}");
        assert!(text.contains("<Esc> close"), "{text}");
        assert_eq!(hits.footer.len(), 6, "{text}");
        for action in [
            ActionId::UpdateModalUp,
            ActionId::UpdateModalDown,
            ActionId::UpdateModalToggle,
            ActionId::UpdateModalToggleMajor,
            ActionId::UpdateModalApply,
            ActionId::UpdateModalClose,
        ] {
            assert!(
                hits.footer.iter().any(|hit| hit.action == action),
                "missing footer action {action:?}"
            );
        }
    }

    #[test]
    fn update_modal_scrolls_to_the_cursor_and_ellipsizes_labels() {
        let (_dir, mut app1) = app();
        let mut modal = UpdateModalState::from_state("demo", &state(), false);
        modal.cursor = UpdateModalState::ROW_MAJOR;
        app1.modal = Some(Modal::Updates(modal));
        let (text, _) = render_sized(&app1, 40, 12);
        assert!(text.contains("Allow major updates: off"), "{text}");

        let (_dir, mut app2) = app();
        let modal = UpdateModalState::from_state("demo", &state(), false);
        app2.modal = Some(Modal::Updates(modal));
        let (text, _) = render_sized(&app2, 40, 12);
        assert!(
            text.contains("Packages (1 security"),
            "narrow labels keep their prefix:\n{text}"
        );
        assert!(
            text.contains('…'),
            "clipped labels must use an ellipsis:\n{text}"
        );
        let (text16, _) = render_sized(&app2, 40, 16);
        assert!(
            text16.contains("Allow major updates: off"),
            "all rows stay visible on a short but taller terminal:\n{text16}"
        );
    }

    #[test]
    fn update_modal_clips_long_details_and_survives_tiny_areas() {
        let (_dir, mut app) = app();
        let mut state = state();
        state.entries.packages.names = vec!["x".repeat(200)];
        let modal = UpdateModalState::from_state("demo", &state, false);
        app.modal = Some(Modal::Updates(modal));

        let (text, _) = render_sized(&app, 80, 30);
        assert!(
            !text.contains(&"x".repeat(120)),
            "long details must be ellipsized:\n{text}"
        );

        for (width, height) in [(40, 12), (24, 8), (16, 6)] {
            let _ = render_sized(&app, width, height);
        }
    }
}
