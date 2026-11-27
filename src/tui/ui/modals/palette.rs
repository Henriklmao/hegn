//! Action palette: a substring filter over the static action list.

use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};

use crate::tui::app::{App, PaletteState, RowHit};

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
            crate::tui::app::ActionId::Confirm,
            "hegn --help",
        ),
        Hint::new(
            "Esc",
            "close",
            crate::tui::app::ActionId::Close,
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
