//! Adaptive one-line footer: clickable pane tabs on the left, the three global
//! actions on the right. Below 70 columns the two groups stack; below 50 only
//! `Space`, `?` and `q` remain.

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;
use unicode_width::UnicodeWidthStr;

use hegn_tui_app::app::{ActionId, App, Focus, FooterHit, Screen};

use super::theme::{ACCENT, MUTED, ON_ACCENT};

/// Below this width the footer wraps onto two rows.
pub(crate) const FOOTER_WRAP_WIDTH: u16 = 76;
/// Below this width only the global actions remain.
pub(crate) const FOOTER_GLOBAL_ONLY_WIDTH: u16 = 50;
/// Below this width the footer uses compact chips without `<key>` padding.
pub(crate) const FOOTER_PADDED_MIN_WIDTH: u16 = 100;

/// Height reserved for the footer at `width`.
pub(crate) fn footer_height(width: u16) -> u16 {
    if (FOOTER_GLOBAL_ONLY_WIDTH..FOOTER_WRAP_WIDTH).contains(&width) {
        2
    } else {
        1
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct PaneTab {
    /// Numeric shortcut prefix shown before the label. The Dashboard keeps its
    /// tabs unnumbered; the Project and VM screens still show them.
    pub number: Option<u8>,
    pub label: &'static str,
    pub action: ActionId,
    pub active: bool,
}

pub(crate) fn pane_tabs(app: &App) -> Vec<PaneTab> {
    let active = |focus: Focus| app.focus == focus;
    match app.screen {
        Screen::Dashboard => vec![
            PaneTab {
                number: None,
                label: "Projects",
                action: ActionId::Pane1,
                active: active(Focus::Projects),
            },
            PaneTab {
                number: None,
                label: "VMs",
                action: ActionId::Pane2,
                active: active(Focus::Vms),
            },
            PaneTab {
                number: None,
                label: "Details",
                action: ActionId::Pane3,
                active: active(Focus::Details),
            },
            PaneTab {
                number: None,
                label: "Preview",
                action: ActionId::Pane4,
                active: active(Focus::Preview),
            },
        ],
        Screen::Project => vec![
            PaneTab {
                number: Some(1),
                label: "VM",
                action: ActionId::Pane1,
                active: active(Focus::Vm),
            },
            PaneTab {
                number: Some(2),
                label: "Snapshots",
                action: ActionId::Pane2,
                active: active(Focus::Snapshots),
            },
            PaneTab {
                number: Some(3),
                label: "Health",
                action: ActionId::Pane3,
                active: active(Focus::Health),
            },
            PaneTab {
                number: Some(4),
                label: "Git",
                action: ActionId::Pane4,
                active: active(Focus::Git),
            },
        ],
        Screen::Vm => vec![
            PaneTab {
                number: Some(1),
                label: "Projects",
                action: ActionId::Pane1,
                active: active(Focus::Projects),
            },
            PaneTab {
                number: Some(2),
                label: "Snapshots",
                action: ActionId::Pane2,
                active: active(Focus::Snapshots),
            },
            PaneTab {
                number: Some(3),
                label: "Tools",
                action: ActionId::Pane3,
                active: active(Focus::Tools),
            },
            PaneTab {
                number: Some(4),
                label: "Health",
                action: ActionId::Pane4,
                active: active(Focus::Health),
            },
        ],
    }
}

fn global_actions(app: &App) -> Vec<(&'static str, &'static str, ActionId)> {
    let back: (&'static str, &'static str, ActionId) = match app.screen {
        Screen::Dashboard => ("q", "Quit…", ActionId::Quit),
        Screen::Project | Screen::Vm => ("q", "Back", ActionId::Back),
    };
    vec![
        ("Space", "Actions", ActionId::Palette),
        ("F", "files", ActionId::OpenFileManager),
        ("?", "Keys", ActionId::Help),
        back,
    ]
}

pub(crate) fn render_footer(frame: &mut Frame, app: &App, area: Rect) -> Vec<FooterHit> {
    if area.width == 0 || area.height == 0 {
        return Vec::new();
    }
    let mut hits = Vec::new();
    let globals = global_actions(app);
    // The padded chips need up to 100 columns on the VM screen; below that the
    // compact form keeps every action visible on one line down to the wrap
    // width, and wraps onto two rows below it.
    let compact = area.width < FOOTER_PADDED_MIN_WIDTH;
    if area.width < FOOTER_GLOBAL_ONLY_WIDTH {
        let mut spans = Vec::new();
        let mut x = area.x;
        for (key, label, action) in globals {
            push_chip(
                frame, app, &mut spans, &mut hits, area, &mut x, area.y, key, label, action, false,
                compact,
            );
        }
        frame.render_widget(Paragraph::new(Line::from(spans)), area);
        return hits;
    }

    let tabs = pane_tabs(app);
    let wrap = area.width < FOOTER_WRAP_WIDTH;
    let mut tab_spans = Vec::new();
    let mut x = area.x;
    for tab in &tabs {
        let label = match tab.number {
            Some(number) => format!("{number} {}", tab.label),
            None => tab.label.to_string(),
        };
        push_chip(
            frame,
            app,
            &mut tab_spans,
            &mut hits,
            area,
            &mut x,
            area.y,
            "",
            &label,
            tab.action,
            tab.active,
            compact,
        );
    }

    let mut global_spans = Vec::new();
    let global_row = if wrap { area.y + 1 } else { area.y };
    if wrap {
        // Tabs get the first row, the global actions the second.
        frame.render_widget(Paragraph::new(Line::from(tab_spans)), area);
        let mut gx = area.x;
        for (key, label, action) in globals {
            push_chip(
                frame,
                app,
                &mut global_spans,
                &mut hits,
                area,
                &mut gx,
                global_row,
                key,
                label,
                action,
                false,
                compact,
            );
        }
        frame.render_widget(
            Paragraph::new(Line::from(global_spans)),
            Rect {
                y: global_row,
                height: 1,
                ..area
            },
        );
    } else {
        // Right-align the globals; keep a gap before the tabs.
        let widths: Vec<u16> = globals
            .iter()
            .map(|(key, label, _)| chip_text(key, label, compact).width() as u16 + 1)
            .collect();
        let total: u16 = widths.iter().sum();
        let mut gx = (area.x + area.width).saturating_sub(total).max(x + 1);
        let global_start = gx;
        for (key, label, action) in globals {
            push_chip(
                frame,
                app,
                &mut global_spans,
                &mut hits,
                area,
                &mut gx,
                global_row,
                key,
                label,
                action,
                false,
                compact,
            );
        }
        let mut spans = tab_spans;
        if global_start > x {
            spans.push(Span::raw(" ".repeat((global_start - x) as usize)));
        }
        spans.extend(global_spans);
        frame.render_widget(Paragraph::new(Line::from(spans)), area);
    }
    hits
}

fn chip_text(key: &str, label: &str, compact: bool) -> String {
    if compact {
        if key.is_empty() {
            label.to_string()
        } else {
            format!("{key} {label}")
        }
    } else if key.is_empty() {
        format!(" {label} ")
    } else {
        format!(" <{key}> {label} ")
    }
}

#[allow(clippy::too_many_arguments)]
fn push_chip(
    _frame: &mut Frame,
    app: &App,
    spans: &mut Vec<Span<'static>>,
    hits: &mut Vec<FooterHit>,
    area: Rect,
    x: &mut u16,
    y: u16,
    key: &str,
    label: &str,
    action: ActionId,
    active: bool,
    compact: bool,
) {
    let text = chip_text(key, label, compact);
    let width = text.width() as u16;
    if x.saturating_add(width) > area.x + area.width {
        return;
    }
    let style = if app.hovered == Some(action) || active {
        Style::default()
            .fg(ON_ACCENT)
            .bg(ACCENT)
            .add_modifier(Modifier::BOLD)
    } else if key.is_empty() {
        Style::default().fg(MUTED).add_modifier(Modifier::BOLD)
    } else {
        Style::default()
            .fg(ON_ACCENT)
            .bg(ACCENT)
            .add_modifier(Modifier::BOLD)
    };
    spans.push(Span::styled(text, style));
    spans.push(Span::raw(" "));
    hits.push(FooterHit {
        rect: Rect {
            x: *x,
            y,
            width,
            height: 1,
        },
        action,
    });
    *x += width + 1;
}

#[cfg(test)]
mod tests {
    use crate::test_support::*;
    use hegn_tui_app::app::{ActionId, Screen};

    #[test]
    fn dashboard_footer_tabs_have_no_numeric_prefix() {
        let (_dir, app) = app();
        let (text, hits) = render_sized(&app, 120, 24);
        for (label, action) in [
            ("Projects", ActionId::Pane1),
            ("VMs", ActionId::Pane2),
            ("Details", ActionId::Pane3),
            ("Preview", ActionId::Pane4),
        ] {
            let hit = hits
                .footer
                .iter()
                .find(|hit| hit.action == action)
                .unwrap_or_else(|| panic!("missing {action:?}"));
            let line = text
                .lines()
                .nth(hit.rect.y as usize)
                .unwrap_or_else(|| panic!("missing footer row {}", hit.rect.y));
            let rendered: String = line
                .chars()
                .skip(hit.rect.x as usize)
                .take(hit.rect.width as usize)
                .collect();
            assert_eq!(
                rendered,
                format!(" {label} "),
                "{action:?} should be unnumbered on the Dashboard:\n{line}"
            );
            assert!(!rendered.contains(char::is_numeric), "{rendered}");
        }
        for action in [
            ActionId::Pane1,
            ActionId::Pane2,
            ActionId::Pane3,
            ActionId::Pane4,
            ActionId::Palette,
            ActionId::Help,
            ActionId::Quit,
        ] {
            assert!(
                hits.footer.iter().any(|hit| hit.action == action),
                "missing {action:?}"
            );
        }
        assert!(!hits.footer.is_empty());
    }

    #[test]
    fn project_and_vm_footers_keep_numeric_tab_prefixes() {
        let (_dir, mut app) = app();
        for (screen, labels) in [
            (
                Screen::Project,
                ["1 VM", "2 Snapshots", "3 Health", "4 Git"],
            ),
            (
                Screen::Vm,
                ["1 Projects", "2 Snapshots", "3 Tools", "4 Health"],
            ),
        ] {
            app.screen = screen;
            let (text, hits) = render_sized(&app, 120, 24);
            let actions = [
                ActionId::Pane1,
                ActionId::Pane2,
                ActionId::Pane3,
                ActionId::Pane4,
            ];
            for (label, action) in labels.into_iter().zip(actions) {
                let hit = hits
                    .footer
                    .iter()
                    .find(|hit| hit.action == action)
                    .unwrap_or_else(|| panic!("missing {action:?} on {screen:?}"));
                let line = text
                    .lines()
                    .nth(hit.rect.y as usize)
                    .unwrap_or_else(|| panic!("missing footer row {}", hit.rect.y));
                let rendered: String = line
                    .chars()
                    .skip(hit.rect.x as usize)
                    .take(hit.rect.width as usize)
                    .collect();
                assert_eq!(
                    rendered,
                    format!(" {label} "),
                    "{action:?} on {screen:?}:\n{line}"
                );
            }
        }
    }

    #[test]
    fn global_footer_hits_line_up_with_the_rendered_chips() {
        let (_dir, app) = app();
        let (text, hits) = render_sized(&app, 120, 24);
        for (key, label, action) in [
            ("Space", "Actions", ActionId::Palette),
            ("?", "Keys", ActionId::Help),
            ("q", "Quit…", ActionId::Quit),
        ] {
            let hit = hits
                .footer
                .iter()
                .find(|hit| hit.action == action)
                .unwrap_or_else(|| panic!("missing {action:?} hit"));
            let line = text
                .lines()
                .nth(hit.rect.y as usize)
                .unwrap_or_else(|| panic!("missing footer row {}", hit.rect.y));
            let rendered: String = line
                .chars()
                .skip(hit.rect.x as usize)
                .take(hit.rect.width as usize)
                .collect();
            assert_eq!(
                rendered,
                format!(" <{key}> {label} "),
                "{action:?} hit does not match the rendered chip:\n{line}"
            );
        }
    }

    #[test]
    fn footer_keeps_every_chip_visible_at_seventy_and_eighty_columns() {
        let (_dir, app) = app();
        for width in [70, 80] {
            let (text, hits) = render_sized(&app, width, 24);
            for (key, label, action) in [
                ("", "Projects", ActionId::Pane1),
                ("", "VMs", ActionId::Pane2),
                ("", "Details", ActionId::Pane3),
                ("", "Preview", ActionId::Pane4),
                ("Space", "Actions", ActionId::Palette),
                ("?", "Keys", ActionId::Help),
                ("q", "Quit…", ActionId::Quit),
            ] {
                let hit = hits
                    .footer
                    .iter()
                    .find(|hit| hit.action == action)
                    .unwrap_or_else(|| panic!("missing {action:?} at {width} cols"));
                let line = text
                    .lines()
                    .nth(hit.rect.y as usize)
                    .unwrap_or_else(|| panic!("missing footer row {}", hit.rect.y));
                let rendered: String = line
                    .chars()
                    .skip(hit.rect.x as usize)
                    .take(hit.rect.width as usize)
                    .collect();
                let expected = if key.is_empty() {
                    label.to_string()
                } else {
                    format!("{key} {label}")
                };
                assert_eq!(rendered, expected, "{action:?} at {width} cols:\n{line}");
            }
        }
    }

    #[test]
    fn footer_stays_one_line_at_one_hundred_twenty_columns() {
        let (_dir, app) = app();
        let (_, hits) = render_sized(&app, 120, 40);
        let rows: std::collections::BTreeSet<u16> =
            hits.footer.iter().map(|hit| hit.rect.y).collect();
        assert_eq!(rows.len(), 1);
    }

    #[test]
    fn footer_height_follows_the_rendered_rows() {
        assert_eq!(super::footer_height(44), 1, "global-only rows fit one line");
        assert_eq!(super::footer_height(60), 2, "tabs and globals wrap");
        assert_eq!(super::footer_height(120), 1);
    }

    #[test]
    fn footer_drops_the_tabs_below_fifty_columns() {
        let (_dir, app) = app();
        let (_text, hits) = render_sized(&app, 44, 20);
        for action in [
            ActionId::Pane1,
            ActionId::Pane2,
            ActionId::Pane3,
            ActionId::Pane4,
        ] {
            assert!(
                !hits.footer.iter().any(|hit| hit.action == action),
                "{action:?} should be dropped at 44 cols"
            );
        }
        assert!(
            hits.footer
                .iter()
                .any(|hit| hit.action == ActionId::Palette)
        );
        assert!(hits.footer.iter().any(|hit| hit.action == ActionId::Help));
        assert!(hits.footer.iter().any(|hit| hit.action == ActionId::Quit));
    }

    #[test]
    fn footer_wraps_onto_two_rows_below_the_wrap_width() {
        let (_dir, app) = app();
        let (text, hits) = render_sized(&app, 60, 20);
        let rows: std::collections::BTreeSet<u16> =
            hits.footer.iter().map(|hit| hit.rect.y).collect();
        assert_eq!(rows.len(), 2, "tabs and globals use separate rows:\n{text}");
    }

    #[test]
    fn footer_keeps_every_global_action_visible_on_every_screen() {
        let (_dir, mut app) = app();
        let widths = [40, 44, 50, 60, 70, 75, 76, 80, 89, 99, 100, 120];
        for screen in [Screen::Dashboard, Screen::Project, Screen::Vm] {
            app.screen = screen;
            for width in widths {
                let (text, hits) = render_sized(&app, width, 24);
                let globals = match screen {
                    Screen::Dashboard => ("Quit", ActionId::Quit),
                    Screen::Project | Screen::Vm => ("Back", ActionId::Back),
                };
                for action in [
                    ActionId::Palette,
                    ActionId::OpenFileManager,
                    ActionId::Help,
                    globals.1,
                ] {
                    assert!(
                        hits.footer.iter().any(|hit| hit.action == action),
                        "missing {action:?} on {screen:?} at {width} cols:\n{text}"
                    );
                }
                assert!(
                    text.contains("files"),
                    "{screen:?} at {width} cols:\n{text}"
                );
                if width >= 50 {
                    for action in [
                        ActionId::Pane1,
                        ActionId::Pane2,
                        ActionId::Pane3,
                        ActionId::Pane4,
                    ] {
                        assert!(
                            hits.footer.iter().any(|hit| hit.action == action),
                            "missing {action:?} on {screen:?} at {width} cols:\n{text}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn footer_stays_one_line_at_eighty_by_twentyfour() {
        let (_dir, app) = app();
        let (_, hits) = render_sized(&app, 80, 24);
        let rows: std::collections::BTreeSet<u16> =
            hits.footer.iter().map(|hit| hit.rect.y).collect();
        assert_eq!(rows.len(), 1);
        assert!(hits.footer.iter().any(|hit| hit.action == ActionId::Pane4));
    }

    #[test]
    fn footer_exposes_the_file_manager_action() {
        let (_dir, app) = app();
        for width in [44, 70, 120] {
            let (text, hits) = render_sized(&app, width, 24);
            assert!(
                hits.footer
                    .iter()
                    .any(|hit| hit.action == ActionId::OpenFileManager),
                "missing file manager footer hit at {width} cols:\n{text}"
            );
            assert!(text.contains("files"), "{text}");
        }
    }

    #[test]
    fn project_footer_says_back_instead_of_quit() {
        let (_dir, mut app) = app();
        app.screen = Screen::Project;
        let (text, _) = render_sized(&app, 100, 24);
        assert!(text.contains("<q> Back"), "{text}");
        assert!(!text.contains("<q> Quit"), "{text}");
    }
}
