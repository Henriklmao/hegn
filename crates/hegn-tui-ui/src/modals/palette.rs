//! Action palette: a substring filter over the static action list.

use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};

use hegn_tui_app::app::{App, PaletteState, RowHit};

use super::super::ModalHits;
use super::super::theme::{ACCENT, MUTED, ON_ACCENT, YELLOW};
use super::super::widgets::{Chrome, Hint, chrome, field, hint_line, render_scrolled, scroll_pane};

pub(crate) fn render_palette(
    frame: &mut Frame,
    app: &App,
    state: &PaletteState,
    area: Rect,
) -> ModalHits {
    let inner = chrome(frame, area, &Chrome::new("Actions", 62, 70));
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(2),
            Constraint::Min(3),
            Constraint::Length(1),
        ])
        .split(inner);

    field(
        frame,
        chunks[0],
        0,
        "Filter",
        &state.query,
        true,
        "type to filter actions · Esc closes",
    );

    let actions = state.actions();
    let pane = scroll_pane(chunks[1], actions.len(), state.scroll);
    let mut rows = Vec::new();
    let mut lines = Vec::new();
    let offset = state.scroll;
    for (index, action) in actions.iter().enumerate().skip(offset) {
        if index - offset >= pane.content.height as usize {
            break;
        }
        let selected = index == state.cursor;
        let hovered = app.config_hover == Some(index);
        let style = if selected || hovered {
            Style::default()
                .fg(ON_ACCENT)
                .bg(ACCENT)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default()
        };
        let shortcut = action.shortcut.unwrap_or("");
        let line = Line::from(vec![
            Span::styled(format!(" {} ", if selected { ">" } else { " " }), style),
            Span::styled(action.label.to_string(), style),
            Span::styled(
                format!("  {shortcut}"),
                if selected || hovered {
                    style
                } else {
                    Style::default().fg(YELLOW)
                },
            ),
        ]);
        lines.push(line);
        rows.push(RowHit {
            rect: Rect {
                x: pane.content.x,
                y: pane.content.y + (index - offset) as u16,
                width: pane.content.width,
                height: 1,
            },
            index,
        });
    }
    if actions.is_empty() {
        lines.push(Line::from(Span::styled(
            " no matching action",
            Style::default().fg(MUTED),
        )));
    }
    render_scrolled(frame, app, &pane, lines);

    let hints = [
        Hint::new(
            "Enter",
            "run",
            hegn_tui_app::app::ActionId::Confirm,
            "hegn --help",
        ),
        Hint::new(
            "Esc",
            "close",
            hegn_tui_app::app::ActionId::Close,
            "hegn --help",
        ),
    ];
    let footer = hint_line(frame, app, chunks[2], &hints);
    ModalHits {
        footer,
        config: rows,
        scroll: pane.hit,
        ..ModalHits::default()
    }
}

#[cfg(test)]
mod tests {
    use crate::test_support::*;
    use hegn_tui_app::app::{ActionId, Modal, PALETTE_ACTIONS};

    #[test]
    fn palette_filter_is_case_insensitive_and_enter_runs_the_entry() {
        let (_dir, mut app) = app();
        app.handle_key(key(crossterm::event::KeyCode::Char(' ')));
        assert!(matches!(app.modal, Some(Modal::Palette(_))));
        for c in "DOCTOR".chars() {
            app.handle_key(key(crossterm::event::KeyCode::Char(c)));
        }
        match &app.modal {
            Some(Modal::Palette(state)) => {
                assert_eq!(state.actions().len(), 1);
                assert!(state.actions()[0].label.contains("doctor"));
            }
            other => panic!("expected palette, got {other:?}"),
        }
        app.handle_key(key(crossterm::event::KeyCode::Enter));
        assert!(matches!(app.modal, Some(Modal::Doctor(_))));
    }

    #[test]
    fn palette_escape_closes_without_running() {
        let (_dir, mut app) = app();
        app.handle_key(key(crossterm::event::KeyCode::Char(' ')));
        app.handle_key(key(crossterm::event::KeyCode::Esc));
        assert!(app.modal.is_none());
        assert_eq!(app.screen, hegn_tui_app::app::Screen::Dashboard);
    }

    #[test]
    fn palette_click_runs_the_row_and_hover_inverts() {
        let (_dir, mut app) = app();
        app.modal = Some(Modal::Palette(hegn_tui_app::app::PaletteState {
            query: "doctor".into(),
            ..hegn_tui_app::app::PaletteState::default()
        }));
        let (_, hits) = render_sized(&app, 100, 30);
        assert!(!hits.config.is_empty());
        let row = hits.config[0].rect;
        app.config_hover = Some(0);
        app.config_rows = hits.config;
        let effects = app.handle_mouse(crossterm::event::MouseEvent {
            kind: crossterm::event::MouseEventKind::Down(crossterm::event::MouseButton::Left),
            column: row.x + 1,
            row: row.y,
            modifiers: crossterm::event::KeyModifiers::NONE,
        });
        assert!(effects.is_empty());
        assert!(matches!(app.modal, Some(Modal::Doctor(_))));
    }

    #[test]
    fn palette_lists_every_former_function_and_footer_action() {
        let actions: Vec<ActionId> = PALETTE_ACTIONS.iter().map(|entry| entry.action).collect();
        for action in [
            ActionId::Doctor,
            ActionId::GlobalConfig,
            ActionId::VmConfig,
            ActionId::ProjectConfig,
            ActionId::DeleteVm,
            ActionId::DeleteProject,
            ActionId::ForkWorkspace,
            ActionId::DetachProject,
            ActionId::DownloadImages,
            ActionId::NewSnapshot,
            ActionId::Restore,
            ActionId::DeleteSnapshot,
            ActionId::Open,
            ActionId::Create,
            ActionId::Import,
            ActionId::NewVm,
            ActionId::AssignProject,
            ActionId::Refresh,
            ActionId::Help,
            ActionId::Quit,
        ] {
            assert!(actions.contains(&action), "palette misses {action:?}");
        }
    }
}
