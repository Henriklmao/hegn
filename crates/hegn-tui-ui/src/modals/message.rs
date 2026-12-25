//! Generic scrollable message modal shared by confirmations and errors.

use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Style};
use ratatui::text::{Line, Span};

use hegn_tui_app::app::{App, FooterHit, ScrollHit};

use super::super::text::wrap_text;
use super::super::theme::TEXT;
use super::super::widgets::{Chrome, Hint, chrome, hint_bar, render_scrolled, scroll_pane};

#[allow(clippy::too_many_arguments)]
pub(crate) fn render_message(
    frame: &mut Frame,
    app: &App,
    area: Rect,
    width_pct: u16,
    height_pct: u16,
    hint_rows: u16,
    title: &str,
    body: &str,
    _color: Color,
    offset: usize,
    buttons: &[Hint<'_>],
) -> (Vec<FooterHit>, Option<ScrollHit>) {
    let inner = chrome(frame, area, &Chrome::new(title, width_pct, height_pct));
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Min(2), Constraint::Length(hint_rows.max(1))])
        .split(inner);
    let width = chunks[0].width.saturating_sub(1) as usize;
    let lines: Vec<Line<'static>> = body
        .lines()
        .flat_map(|line| wrap_text(line, width))
        .map(|line| Line::from(Span::styled(line, Style::default().fg(TEXT))))
        .collect();
    let pane = scroll_pane(chunks[0], lines.len(), offset);
    render_scrolled(frame, app, &pane, lines);
    let footer = hint_bar(frame, chunks[1], buttons, app.hovered);
    (footer, pane.hit)
}
