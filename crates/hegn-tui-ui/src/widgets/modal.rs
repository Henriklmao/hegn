//! Shared modal chrome: centered frame, title, optional tabs, labelled fields
//! with their hint directly underneath, and one bottom hint line.

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Borders, Clear, Paragraph};

use hegn_tui_app::app::{App, FooterHit, RowHit};
use unicode_width::UnicodeWidthStr;

use super::super::text::{fit_line, truncate};
use super::super::theme::{ACCENT, CYAN, MUTED, ON_ACCENT, TEXT, centered};
use super::hints::{Hint, hint_bar};

/// Background for the focused form row. Subtle enough to keep the cyan value
/// readable while marking the whole row, not only the text.
pub(crate) const FOCUS_BG: Color = Color::Rgb(30, 41, 59);

/// Preferred modal geometry and chrome.
pub struct Chrome<'a> {
    pub title: &'a str,
    /// `(key, label)` pairs shown as a tab strip below the title.
    pub tabs: &'a [(&'a str, &'a str)],
    pub width: u16,
    pub height: u16,
    /// Index into `tabs` drawn inverted.
    pub active_tab: Option<usize>,
}

impl<'a> Chrome<'a> {
    pub const fn new(title: &'a str, width: u16, height: u16) -> Chrome<'a> {
        Chrome {
            title,
            tabs: &[],
            width,
            height,
            active_tab: None,
        }
    }

    pub const fn tabs(
        title: &'a str,
        width: u16,
        height: u16,
        tabs: &'a [(&'a str, &'a str)],
    ) -> Chrome<'a> {
        Chrome {
            title,
            tabs,
            width,
            height,
            active_tab: None,
        }
    }

    pub const fn with_active(mut self, index: usize) -> Chrome<'a> {
        self.active_tab = Some(index);
        self
    }
}

/// Draw the centered chrome and return the content area (excluding the tab
/// strip, when one was requested).
pub fn chrome(frame: &mut Frame, area: Rect, c: &Chrome<'_>) -> Rect {
    let rect = centered(area, c.width, c.height);
    frame.render_widget(Clear, rect);
    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(ACCENT))
        .title(Span::styled(
            format!(" {} ", c.title),
            Style::default().fg(ACCENT).add_modifier(Modifier::BOLD),
        ))
        .style(Style::default());
    let inner = block.inner(rect);
    frame.render_widget(block, rect);
    if c.tabs.is_empty() || inner.height < 2 {
        return inner;
    }
    let mut spans = vec![Span::raw(" ")];
    for (index, (key, label)) in c.tabs.iter().enumerate() {
        let active = c.active_tab == Some(index);
        spans.push(Span::styled(
            format!(" {key} {label} "),
            if active {
                Style::default()
                    .fg(ON_ACCENT)
                    .bg(ACCENT)
                    .add_modifier(Modifier::BOLD)
            } else {
                Style::default().fg(MUTED)
            },
        ));
        spans.push(Span::raw(" "));
    }
    frame.render_widget(
        Paragraph::new(fit_line(
            Line::from(spans),
            inner.width.saturating_sub(1) as usize,
        )),
        Rect { height: 1, ..inner },
    );
    Rect {
        y: inner.y + 2,
        height: inner.height.saturating_sub(2),
        ..inner
    }
}

/// Draw a labelled field at `row` (relative to `inner`), with an optional hint
/// line directly underneath. Returns the field/hint rectangle for tests and
/// future click handling.
pub fn field(
    frame: &mut Frame,
    inner: Rect,
    row: u16,
    label: &str,
    value: &str,
    focused: bool,
    hint: &str,
) -> Rect {
    // No click handler: callers that need one use [`field_hit`] instead.
    let (rect, _) = field_hit(frame, inner, row, label, value, focused, hint, 0);
    rect
}

/// Draw a labelled field like [`field`] and also return its clickable row, so
/// forms can register mouse hits without recomputing the geometry.
// Eight arguments mirror [`field`] plus the row index the caller wants back.
#[allow(clippy::too_many_arguments)]
pub fn field_hit(
    frame: &mut Frame,
    inner: Rect,
    row: u16,
    label: &str,
    value: &str,
    focused: bool,
    hint: &str,
    index: usize,
) -> (Rect, RowHit) {
    let rect = draw_field(frame, inner, row, label, value, focused, hint);
    let hit = RowHit {
        rect: Rect { height: 1, ..rect },
        index,
    };
    (rect, hit)
}

fn draw_field(
    frame: &mut Frame,
    inner: Rect,
    row: u16,
    label: &str,
    value: &str,
    focused: bool,
    hint: &str,
) -> Rect {
    if row >= inner.height {
        return Rect::default();
    }
    let y = inner.y + row;
    let width = inner.width.saturating_sub(1) as usize;
    let field_style = if focused {
        Style::default()
            .fg(CYAN)
            .bg(FOCUS_BG)
            .add_modifier(Modifier::BOLD)
    } else {
        Style::default().fg(TEXT)
    };
    let label_style = if focused {
        Style::default().fg(MUTED).bg(FOCUS_BG)
    } else {
        Style::default().fg(MUTED)
    };
    let mut spans = vec![
        Span::styled(format!(" {label:<10}"), label_style),
        Span::styled(value.to_string(), field_style),
        Span::styled(
            if focused { "▌" } else { "" },
            Style::default().fg(CYAN).bg(FOCUS_BG),
        ),
    ];
    if focused {
        // Fill the rest of the content row so the highlight spans the field.
        let used = format!(" {label:<10}").width() + value.width() + 1;
        if used < width {
            spans.push(Span::styled(
                " ".repeat(width - used),
                Style::default().bg(FOCUS_BG),
            ));
        }
    }
    let line = Line::from(spans);
    frame.render_widget(
        Paragraph::new(fit_line(line, width)),
        Rect {
            x: inner.x,
            y,
            width: inner.width,
            height: 1,
        },
    );
    if hint.is_empty() || row + 1 >= inner.height {
        return Rect {
            x: inner.x,
            y,
            width: inner.width,
            height: 1,
        };
    }
    frame.render_widget(
        Paragraph::new(Span::styled(
            format!(
                " {:<10}{}",
                "",
                truncate(hint, inner.width.saturating_sub(12) as usize)
            ),
            Style::default().fg(MUTED),
        )),
        Rect {
            x: inner.x,
            y: y + 1,
            width: inner.width,
            height: 1,
        },
    );
    Rect {
        x: inner.x,
        y,
        width: inner.width,
        height: 2,
    }
}

/// Draw a single bottom hint line with clickable chips.
pub fn hint_line(frame: &mut Frame, app: &App, area: Rect, hints: &[Hint<'_>]) -> Vec<FooterHit> {
    hint_bar(frame, area, hints, app.hovered)
}
