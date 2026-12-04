//! Quit prompt: leave the target VM running or stop it with a snapshot.

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;

use crate::tui::app::{ActionId, App, QuitChoice, QuitPrompt, RowHit};

use super::super::ModalHits;
use super::super::theme::{CYAN, GREEN, MUTED, ON_ACCENT, TEXT, YELLOW};
use super::super::widgets::{Chrome, Hint, chrome, hint_line};

fn action_line(selected: bool, label: &str, detail: &str) -> Line<'static> {
    let marker = if selected { " ▸ " } else { "   " };
    let style = if selected {
        Style::default()
            .fg(ON_ACCENT)
            .bg(CYAN)
            .add_modifier(Modifier::BOLD)
    } else {
        Style::default().fg(TEXT)
    };
    Line::from(vec![
        Span::styled(marker, Style::default().fg(CYAN)),
        Span::styled(format!("{label} "), style),
        Span::styled(detail.to_string(), Style::default().fg(MUTED)),
    ])
}

pub(crate) fn render_quit(
    frame: &mut Frame,
    app: &App,
    prompt: &QuitPrompt,
    area: Rect,
) -> ModalHits {
    let title = format!("Quit hegn — VM {}", prompt.vm);
    let inner = chrome(frame, area, &Chrome::new(&title, 74, 46));
    let body = Rect {
        height: inner.height.saturating_sub(1),
        ..inner
    };
    let lines = vec![
        Line::from(vec![
            Span::styled(" VM ", Style::default().fg(MUTED)),
            Span::styled(
                prompt.vm.clone(),
                Style::default().fg(YELLOW).add_modifier(Modifier::BOLD),
            ),
            Span::styled(" is still running.", Style::default().fg(TEXT)),
        ]),
        Line::default(),
        action_line(
            prompt.choice == QuitChoice::LeaveRunning,
            "Leave running",
            "— keep it running in the background",
        ),
        action_line(
            prompt.choice == QuitChoice::StopWithSnapshot,
            "Stop with snapshot",
            "— suspend it, restore later",
        ),
        Line::default(),
        Line::from(vec![
            Span::styled(
                if prompt.remember { " [x] " } else { " [ ] " },
                Style::default().fg(if prompt.remember { GREEN } else { MUTED }),
            ),
            Span::styled(
                "Remember for this VM",
                if prompt.remember {
                    Style::default().fg(GREEN).add_modifier(Modifier::BOLD)
                } else {
                    Style::default().fg(TEXT)
                },
            ),
        ]),
        Line::default(),
        Line::from(Span::styled(
            format!(
                " Only {} is affected; other running VMs keep running.",
                prompt.vm
            ),
            Style::default().fg(MUTED),
        )),
    ];
    frame.render_widget(Paragraph::new(lines), body);

    let mut rows = Vec::new();
    for (index, line) in [(0usize, 2u16), (1, 3), (2, 5)] {
        if line < body.height {
            rows.push(RowHit {
                rect: Rect {
                    x: inner.x,
                    y: inner.y + line,
                    width: inner.width,
                    height: 1,
                },
                index,
            });
        }
    }

    let footer = hint_line(
        frame,
        app,
        Rect {
            y: inner.y + inner.height.saturating_sub(1),
            height: 1,
            ..inner
        },
        &[
            Hint::new("Enter", "confirm", ActionId::Confirm, "hegn --help"),
            Hint::new(
                "Space",
                "remember",
                ActionId::ToggleRemember,
                "hegn config edit vm",
            ),
            Hint::new("n", "leave", ActionId::QuitLeave, "hegn --help"),
            Hint::new("Esc", "cancel", ActionId::Cancel, "hegn --help"),
        ],
    );
    ModalHits {
        footer,
        rows,
        ..ModalHits::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tui::app::{Modal, QuitPrompt};
    use crate::tui::ui::test_support::*;

    #[test]
    fn quit_prompt_names_the_vm_and_offers_both_actions() {
        let (_dir, mut app) = app();
        app.modal = Some(Modal::Quit(QuitPrompt::new("rust")));
        let (text, hits) = render(&app);
        assert!(text.contains("VM rust"), "{text}");
        assert!(text.contains("Leave running"), "{text}");
        assert!(text.contains("Stop with snapshot"), "{text}");
        assert!(text.contains("Remember for this VM"), "{text}");
        assert!(text.contains("other running VMs keep running"), "{text}");
        assert_eq!(
            hits.rows.iter().map(|hit| hit.index).collect::<Vec<_>>(),
            vec![0, 1, 2],
            "both actions and the checkbox are clickable"
        );
        assert!(hits.footer.iter().any(|h| h.action == ActionId::Confirm));
        assert!(
            hits.footer
                .iter()
                .any(|h| h.action == ActionId::ToggleRemember)
        );
        assert!(hits.footer.iter().any(|h| h.action == ActionId::QuitLeave));
        assert!(hits.footer.iter().any(|h| h.action == ActionId::Cancel));
    }

    #[test]
    fn selected_action_and_checkbox_state_are_visible() {
        let (_dir, mut app) = app();
        let mut prompt = QuitPrompt::new("rust");
        prompt.choice = QuitChoice::StopWithSnapshot;
        prompt.toggle_remember();
        app.modal = Some(Modal::Quit(prompt));

        let (text, _) = render(&app);
        assert!(text.contains("▸ Stop with snapshot"), "{text}");
        assert!(text.contains("[x] Remember for this VM"), "{text}");
    }
}
