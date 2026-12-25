//! Clickable hint chips: `key label · key label` directly at the action.
//!
//! Every pane and modal defines its chips beside its renderer, so a shortcut
//! and its visible hint cannot drift apart. The API is deliberately small: the
//! caller passes a list and gets the hit rectangles for mouse dispatch.

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;
use unicode_width::UnicodeWidthStr;

use hegn_tui_app::app::{ActionId, FooterHit};

use super::super::theme::{ACCENT, ON_ACCENT};

/// One visible action: the key, its label, the dispatched action and the CLI
/// equivalent shown in the help modal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Hint<'a> {
    pub key: &'a str,
    pub label: &'a str,
    pub action: ActionId,
    pub cli: &'a str,
}

impl<'a> Hint<'a> {
    pub const fn new(key: &'a str, label: &'a str, action: ActionId, cli: &'a str) -> Hint<'a> {
        Hint {
            key,
            label,
            action,
            cli,
        }
    }
}

fn chip_width(hint: &Hint<'_>) -> u16 {
    format!(" <{}> {} ", hint.key, hint.label).width() as u16
}

/// Draw the chips left-aligned, wrapping onto following rows. Chips hidden by
/// a missing row are not returned, so a click can never dispatch an invisible
/// action. The hovered chip inverts.
pub fn hint_bar(
    frame: &mut Frame,
    area: Rect,
    hints: &[Hint<'_>],
    hovered: Option<ActionId>,
) -> Vec<FooterHit> {
    if area.width == 0 || area.height == 0 {
        return Vec::new();
    }
    let mut x = area.x;
    let mut y = area.y;
    let mut hits = Vec::new();
    for hint in hints {
        let width = chip_width(hint);
        if width == 0 {
            continue;
        }
        if x.saturating_add(width) > area.x + area.width {
            if y + 1 >= area.y + area.height {
                break;
            }
            y += 1;
            x = area.x;
            if width > area.width {
                continue;
            }
        }
        let style = if hovered == Some(hint.action) {
            Style::default()
                .fg(ACCENT)
                .bg(ON_ACCENT)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default()
                .fg(ON_ACCENT)
                .bg(ACCENT)
                .add_modifier(Modifier::BOLD)
        };
        let rect = Rect {
            x,
            y,
            width,
            height: 1,
        };
        frame.render_widget(
            Paragraph::new(Line::from(Span::styled(
                format!(" <{}> {} ", hint.key, hint.label),
                style,
            ))),
            rect,
        );
        hits.push(FooterHit {
            rect,
            action: hint.action,
        });
        x += width + 1;
    }
    hits
}

#[cfg(test)]
mod tests {
    use hegn_tui_app::app::ActionId;

    #[test]
    fn hint_bar_wraps_and_returns_clickable_hits() {
        let hints = [
            super::Hint::new("c", "create", ActionId::Create, "hegn project create"),
            super::Hint::new("h", "import", ActionId::Import, "hegn project import"),
        ];
        let backend = ratatui::backend::TestBackend::new(20, 4);
        let mut terminal = ratatui::Terminal::new(backend).unwrap();
        let mut hits = Vec::new();
        terminal
            .draw(|frame| {
                hits = super::hint_bar(
                    frame,
                    ratatui::layout::Rect::new(0, 0, 20, 4),
                    &hints,
                    Some(ActionId::Import),
                );
            })
            .unwrap();
        assert_eq!(hits.len(), 2);
        assert_eq!(hits[0].action, ActionId::Create);
        assert_eq!(hits[1].rect.y, 1, "the second chip wraps");
    }
}
