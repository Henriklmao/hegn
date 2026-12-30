//! Searchable keybinding help grouped by context. Each row documents the key,
//! the mouse gesture, the action and its non-interactive CLI equivalent.

use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};

use hegn_tui_app::app::{ActionId, App, HelpState};

use super::super::ModalHits;
use super::super::text::{fit_line, truncate};
use super::super::theme::{ACCENT, CYAN, MUTED, TEXT};
use super::super::widgets::{
    Chrome, Hint, chrome, field_hit, hint_line, render_scrolled, scroll_pane,
};

/// One row of the help table. `cli` is the non-interactive equivalent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HelpRow {
    pub keys: &'static str,
    pub mouse: &'static str,
    pub action: &'static str,
    pub cli: &'static str,
}

#[derive(Debug, Clone, Copy)]
pub struct HelpSection {
    pub title: &'static str,
    pub rows: &'static [HelpRow],
}

/// Below this body width the CLI column is hidden.
pub(crate) const HELP_HIDE_CLI_WIDTH: u16 = 72;
/// Below this body width the mouse column is hidden too.
pub(crate) const HELP_HIDE_MOUSE_WIDTH: u16 = 56;

pub(crate) const HELP_SECTIONS: &[HelpSection] = &[
    HelpSection {
        title: "Dashboard",
        rows: &[
            HelpRow {
                keys: "↑/↓ j/k",
                mouse: "click row",
                action: "Move the selection",
                cli: "hegn projects",
            },
            HelpRow {
                keys: "Enter",
                mouse: "double-click",
                action: "Open the project and attach",
                cli: "hegn open <project>",
            },
            HelpRow {
                keys: "/",
                mouse: "click filter",
                action: "Filter projects",
                cli: "hegn projects --query <term>",
            },
            HelpRow {
                keys: "1 / 2 / 3 / 4",
                mouse: "click pane title",
                action: "Focus projects / VMs / details / preview",
                cli: "hegn dashboard",
            },
            HelpRow {
                keys: "c",
                mouse: "click “new”",
                action: "New project",
                cli: "hegn project create",
            },
            HelpRow {
                keys: "h",
                mouse: "click “link”",
                action: "Link an existing directory",
                cli: "hegn project import",
            },
            HelpRow {
                keys: "c → 3",
                mouse: "click “clone” tab",
                action: "Clone a repository",
                cli: "hegn project clone",
            },
            HelpRow {
                keys: "a",
                mouse: "click “assign”",
                action: "Assign the project to a VM",
                cli: "hegn project assign",
            },
            HelpRow {
                keys: "v",
                mouse: "click the VM row",
                action: "Open the VM screen",
                cli: "hegn vm show <vm>",
            },
            HelpRow {
                keys: "n",
                mouse: "click “new”",
                action: "New VM",
                cli: "hegn vm create",
            },
            HelpRow {
                keys: "f",
                mouse: "click “fork”",
                action: "Fork the project",
                cli: "hegn project fork",
            },
            HelpRow {
                keys: "D",
                mouse: "click “detach”",
                action: "Detach the project from its VM",
                cli: "hegn project unassign",
            },
            HelpRow {
                keys: "d",
                mouse: "click “delete”",
                action: "Delete the project",
                cli: "hegn project delete",
            },
            HelpRow {
                keys: "e / g",
                mouse: "click “editor”",
                action: "Editor / lazygit",
                cli: "hegn edit · hegn lazygit",
            },
            HelpRow {
                keys: "F",
                mouse: "click “files”",
                action: "Open the project's or selected VM's files",
                cli: "hegn vm files <vm>",
            },
        ],
    },
    HelpSection {
        title: "Project screen",
        rows: &[
            HelpRow {
                keys: "1 / 2 / 3 / 4",
                mouse: "click header",
                action: "Focus VM / snapshots / health / git",
                cli: "hegn project info",
            },
            HelpRow {
                keys: "Tab / S-Tab",
                mouse: "—",
                action: "Cycle sections",
                cli: "hegn project info",
            },
            HelpRow {
                keys: "Enter",
                mouse: "double-click section",
                action: "Attach the VM or restore a snapshot",
                cli: "hegn attach <project>",
            },
            HelpRow {
                keys: "i",
                mouse: "click terminal",
                action: "Focus the terminal (normal mode)",
                cli: "hegn attach --vm <vm>",
            },
            HelpRow {
                keys: "Esc",
                mouse: "—",
                action: "Focus → split, split → dashboard",
                cli: "—",
            },
            HelpRow {
                keys: "L",
                mouse: "click “launch”",
                action: "Launch the configured agent",
                cli: "hegn launch <project>",
            },
            HelpRow {
                keys: "n",
                mouse: "click “new”",
                action: "New snapshot",
                cli: "hegn snapshot create",
            },
            HelpRow {
                keys: "d",
                mouse: "click “delete”",
                action: "Delete a snapshot",
                cli: "hegn snapshot delete",
            },
            HelpRow {
                keys: "c",
                mouse: "click “checkpoint”",
                action: "Create a git checkpoint",
                cli: "hegn project checkpoint",
            },
            HelpRow {
                keys: "e",
                mouse: "click “vm.toml”",
                action: "Edit the VM config",
                cli: "hegn config edit vm <vm>",
            },
            HelpRow {
                keys: "S / A",
                mouse: "click chip",
                action: "Stop or apply the VM",
                cli: "hegn vm stop · hegn vm apply",
            },
            HelpRow {
                keys: "F",
                mouse: "click “files”",
                action: "Open the project's VM files",
                cli: "hegn vm files <vm>",
            },
        ],
    },
    HelpSection {
        title: "VM screen",
        rows: &[
            HelpRow {
                keys: "1 / 2 / 3 / 4",
                mouse: "click header",
                action: "Focus projects / snapshots / tools / health",
                cli: "hegn vm show <vm>",
            },
            HelpRow {
                keys: "Enter",
                mouse: "double-click row",
                action: "Open member · attach over SSH · restore",
                cli: "hegn open · hegn attach",
            },
            HelpRow {
                keys: "a / p",
                mouse: "click chip",
                action: "Assign a project / set primary",
                cli: "hegn project assign · hegn vm primary",
            },
            HelpRow {
                keys: "d / f",
                mouse: "click chip",
                action: "Detach / fork a member",
                cli: "hegn project unassign · hegn project fork",
            },
            HelpRow {
                keys: "s / S / A",
                mouse: "click chip",
                action: "Attach over SSH, stop or apply the VM",
                cli: "hegn attach · hegn vm stop · apply",
            },
            HelpRow {
                keys: "D",
                mouse: "click chip",
                action: "Delete the VM (members are unassigned)",
                cli: "hegn vm delete",
            },
            HelpRow {
                keys: "e",
                mouse: "click “vm.toml”",
                action: "Edit vm.toml",
                cli: "hegn config edit vm <vm>",
            },
            HelpRow {
                keys: "u",
                mouse: "click “updates”",
                action: "Check for guest updates",
                cli: "hegn update check --vm <vm>",
            },
            HelpRow {
                keys: "n",
                mouse: "click “new”",
                action: "New snapshot or VM",
                cli: "hegn snapshot create · hegn vm create",
            },
            HelpRow {
                keys: "F",
                mouse: "click “files”",
                action: "Open the VM's files",
                cli: "hegn vm files <vm>",
            },
        ],
    },
    HelpSection {
        title: "Dialogs",
        rows: &[
            HelpRow {
                keys: "Tab / S-Tab",
                mouse: "click field or tab",
                action: "Next field, tab or section",
                cli: "—",
            },
            HelpRow {
                keys: "Enter",
                mouse: "click primary",
                action: "Submit the form (never a destructive confirm)",
                cli: "hegn <command> --yes",
            },
            HelpRow {
                keys: "y",
                mouse: "click confirm",
                action: "Explicit destructive confirmation",
                cli: "hegn … --yes",
            },
            HelpRow {
                keys: "n / Esc",
                mouse: "click cancel",
                action: "Cancel",
                cli: "—",
            },
            HelpRow {
                keys: "↑/↓",
                mouse: "wheel",
                action: "Move in a candidate list",
                cli: "—",
            },
            HelpRow {
                keys: "↑/↓ Space m a",
                mouse: "click hint",
                action: "Update modal: select, toggle, major, apply",
                cli: "hegn update apply",
            },
        ],
    },
    HelpSection {
        title: "Global",
        rows: &[
            HelpRow {
                keys: "Space",
                mouse: "click “Actions”",
                action: "Action palette",
                cli: "hegn --help",
            },
            HelpRow {
                keys: "?",
                mouse: "click “Keys”",
                action: "This help",
                cli: "hegn --help",
            },
            HelpRow {
                keys: "F",
                mouse: "click “files”",
                action: "Open the selected VM in the file manager",
                cli: "hegn vm files <vm>",
            },
            HelpRow {
                keys: "q",
                mouse: "click “Quit” / “Back”",
                action: "Quit on the dashboard (prompts when a running VM is selected), otherwise back",
                cli: "—",
            },
            HelpRow {
                keys: "Tab / S-Tab",
                mouse: "—",
                action: "Cycle panes",
                cli: "—",
            },
            HelpRow {
                keys: "P",
                mouse: "click “settings”",
                action: "Edit the project settings",
                cli: "hegn config edit project <project>",
            },
            HelpRow {
                keys: "!",
                mouse: "click “doctor”",
                action: "Run host checks and setup",
                cli: "hegn doctor",
            },
            HelpRow {
                keys: ", → Settings",
                mouse: "click entry",
                action: "Edit the global config",
                cli: "hegn config edit",
            },
            HelpRow {
                keys: "1 / 2 / 3",
                mouse: "click tab",
                action: "Switch the settings page",
                cli: "—",
            },
            HelpRow {
                keys: "Space → Download images",
                mouse: "click entry",
                action: "Download pinned VM assets",
                cli: "hegn image download",
            },
            HelpRow {
                keys: "Space → VM config",
                mouse: "click entry",
                action: "Edit vm.toml",
                cli: "hegn config edit vm <vm>",
            },
            HelpRow {
                keys: "PgUp/PgDn",
                mouse: "scrollbar drag",
                action: "Scroll the focused list",
                cli: "—",
            },
            HelpRow {
                keys: "Ctrl-B / Ctrl-]",
                mouse: "—",
                action: "Back to the dashboard",
                cli: "—",
            },
        ],
    },
];

fn row_matches(help: &HelpState, title: &str, row: &HelpRow) -> bool {
    help.matches_fields(&[title, row.keys, row.mouse, row.action, row.cli])
}

pub(crate) fn render_help(frame: &mut Frame, app: &App, help: &HelpState, area: Rect) -> ModalHits {
    let inner = chrome(frame, area, &Chrome::new("hegn help", 72, 90));
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(2),
            Constraint::Min(3),
            Constraint::Length(1),
        ])
        .split(inner);

    let (_, search_hit) = field_hit(
        frame,
        chunks[0],
        0,
        "Search",
        &help.query,
        help.searching,
        if help.searching {
            "type to filter all columns · Esc stops searching"
        } else {
            "press / to search keys, mouse, action and CLI"
        },
        0,
    );

    let width = chunks[1].width as usize;
    let hide_cli = chunks[1].width < HELP_HIDE_CLI_WIDTH;
    let hide_mouse = chunks[1].width < HELP_HIDE_MOUSE_WIDTH;
    let mut lines: Vec<Line<'static>> = Vec::new();
    let mut shown = 0usize;
    for section in HELP_SECTIONS {
        let matches: Vec<&HelpRow> = section
            .rows
            .iter()
            .filter(|row| row_matches(help, section.title, row))
            .collect();
        if matches.is_empty() {
            continue;
        }
        shown += matches.len();
        if !lines.is_empty() {
            lines.push(Line::default());
        }
        lines.push(Line::from(Span::styled(
            section.title,
            Style::default().fg(CYAN).add_modifier(Modifier::BOLD),
        )));
        lines.push(header_line(width, hide_mouse, hide_cli));
        for row in matches {
            lines.push(row_line(row, width, hide_mouse, hide_cli));
        }
    }
    if shown == 0 {
        lines.push(Line::from(Span::styled(
            truncate(
                &format!(" no keybindings match \"{}\"", help.query.trim()),
                width,
            ),
            Style::default().fg(MUTED),
        )));
        lines.push(Line::from(Span::styled(
            " Esc clears the search",
            Style::default().fg(MUTED),
        )));
    }

    let pane = scroll_pane(chunks[1], lines.len(), help.scroll);
    render_scrolled(frame, app, &pane, lines);

    let hints = if help.searching {
        vec![Hint::new(
            "Esc",
            "stop search",
            ActionId::HelpSearchStop,
            "hegn --help",
        )]
    } else {
        vec![
            Hint::new("/", "search", ActionId::HelpSearch, "hegn --help"),
            Hint::new("Esc", "close", ActionId::Close, "hegn --help"),
        ]
    };
    let footer = hint_line(frame, app, chunks[2], &hints);
    ModalHits {
        footer,
        fields: vec![search_hit],
        scroll: pane.hit,
        ..ModalHits::default()
    }
}

fn header_line(width: usize, hide_mouse: bool, hide_cli: bool) -> Line<'static> {
    let text = if hide_mouse {
        format!(" {:<14}{}", "Keys", "Action")
    } else if hide_cli {
        format!(" {:<14}{:<18}{}", "Keys", "Mouse", "Action")
    } else {
        format!(" {:<14}{:<18}{:<26}{}", "Keys", "Mouse", "Action", "CLI")
    };
    Line::from(Span::styled(
        truncate(&text, width),
        Style::default().fg(MUTED).add_modifier(Modifier::BOLD),
    ))
}

fn row_line(row: &HelpRow, width: usize, hide_mouse: bool, hide_cli: bool) -> Line<'static> {
    let spans = if hide_mouse {
        vec![
            Span::styled(format!(" {:<14}", row.keys), Style::default().fg(ACCENT)),
            Span::styled(row.action.to_string(), Style::default().fg(TEXT)),
        ]
    } else if hide_cli {
        vec![
            Span::styled(format!(" {:<14}", row.keys), Style::default().fg(ACCENT)),
            Span::styled(format!("{:<18}", row.mouse), Style::default().fg(MUTED)),
            Span::styled(row.action.to_string(), Style::default().fg(TEXT)),
        ]
    } else {
        vec![
            Span::styled(format!(" {:<14}", row.keys), Style::default().fg(ACCENT)),
            Span::styled(format!("{:<18}", row.mouse), Style::default().fg(MUTED)),
            Span::styled(format!("{:<26}", row.action), Style::default().fg(TEXT)),
            Span::styled(row.cli.to_string(), Style::default().fg(MUTED)),
        ]
    };
    fit_line(Line::from(spans), width)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::*;
    use hegn_tui_app::app::Modal;

    #[test]
    fn help_modal_groups_contexts_without_duplicates() {
        let (_dir, mut app) = app();
        app.modal = Some(Modal::Help(HelpState::default()));
        let (text, hits) = render_sized(&app, 120, 70);
        assert!(text.contains("hegn help"), "{text}");
        for section in [
            "Dashboard",
            "Project screen",
            "VM screen",
            "Dialogs",
            "Global",
        ] {
            assert!(text.contains(section), "missing {section}:\n{text}");
        }
        assert!(
            !text.contains("Projects\n"),
            "no duplicate Projects section"
        );
        assert!(!text.contains("Project\n"), "no duplicate Project section");
        assert!(text.contains("VM screen"), "{text}");
        assert!(
            !text.contains("VM-Screen"),
            "the section title is English:\n{text}"
        );
        assert!(text.contains("hegn project create"), "{text}");
        assert!(text.contains("Attach over SSH"), "{text}");
        assert!(
            hits.footer
                .iter()
                .any(|hit| hit.action == ActionId::HelpSearch)
        );
        assert_eq!(
            hits.fields.iter().map(|hit| hit.index).collect::<Vec<_>>(),
            vec![0],
            "the search field is clickable"
        );
        assert!(hits.fields[0].rect.width > 0);
    }

    #[test]
    fn help_documents_the_file_manager_shortcut() {
        let rows = HELP_SECTIONS
            .iter()
            .flat_map(|section| section.rows.iter())
            .filter(|row| row.keys == "F" && row.cli == "hegn vm files <vm>")
            .count();
        assert!(rows >= 3, "expected F file manager rows, found {rows}");
    }

    #[test]
    fn help_search_filters_every_column_and_hides_empty_sections() {
        let (_dir, mut app) = app();
        app.modal = Some(Modal::Help(HelpState {
            query: "hegn snapshot create".into(),
            searching: true,
            ..HelpState::default()
        }));
        let (text, hits) = render(&app);
        assert!(text.contains("New snapshot"), "{text}");
        assert!(
            !text.contains("Action palette"),
            "empty sections are hidden:\n{text}"
        );
        assert!(!text.contains("Quit on the dashboard"), "{text}");
        assert!(text.contains("stop search"), "{text}");
        assert!(
            hits.footer
                .iter()
                .any(|hit| hit.action == ActionId::HelpSearchStop)
        );
    }

    #[test]
    fn help_hides_the_cli_and_mouse_columns_on_narrow_terminals() {
        let (_dir, mut app) = app();
        app.modal = Some(Modal::Help(HelpState::default()));
        let (wide, _) = render_sized(&app, 120, 40);
        assert!(wide.contains("hegn project create"), "{wide}");
        let (medium, _) = render_sized(&app, 64, 30);
        assert!(
            !medium.contains("hegn project create"),
            "CLI is hidden below 72 columns:\n{medium}"
        );
        let (narrow, _) = render_sized(&app, 48, 30);
        assert!(
            !narrow.contains("double-click"),
            "mouse is hidden below 56:\n{narrow}"
        );
        assert!(narrow.contains("Keys"), "{narrow}");
    }

    #[test]
    fn help_never_mentions_function_keys() {
        let (_dir, mut app) = app();
        app.modal = Some(Modal::Help(HelpState::default()));
        let (text, _) = render(&app);
        for key in ["F1", "F2", "F3", "F4", "F5", "F6"] {
            assert!(!text.contains(key), "{key} still appears in help:\n{text}");
        }
    }

    #[test]
    fn help_scrollbar_survives_the_table_layout() {
        let (_dir, mut app) = app();
        app.modal = Some(Modal::Help(HelpState::default()));
        let (_, hits) = render_sized(&app, 100, 24);
        let scroll = hits.modal_scroll.expect("help overflows");
        assert!(scroll.max > 0);
    }
}
