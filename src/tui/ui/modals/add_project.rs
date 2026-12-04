//! Unified add-project modal (New | Link | Clone) and the clone report.

use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;

use crate::security::Severity;
use crate::tui::app::{
    ActionId, AddFocus, AddProjectForm, AddTab, App, CloneReportModal, FooterHit, RowHit,
};

use super::super::ModalHits;
use super::super::theme::{CYAN, GREEN, MUTED, ON_ACCENT, RED, TEXT, YELLOW, spinner};
use super::super::widgets::{
    Chrome, Hint, chrome, field_hit, hint_line, render_scrolled, scroll_pane,
};

pub(crate) fn render_add_project(
    frame: &mut Frame,
    app: &App,
    form: &AddProjectForm,
    area: Rect,
) -> ModalHits {
    let tabs = [("1", "New"), ("2", "Link"), ("3", "Clone")];
    let active = match form.tab {
        AddTab::New => 0,
        AddTab::Link => 1,
        AddTab::Clone => 2,
    };
    let inner = chrome(
        frame,
        area,
        &Chrome::tabs("add project", 82, 72, &tabs).with_active(active),
    );

    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Min(6), Constraint::Length(1)])
        .split(inner);

    let focused = |focus: AddFocus| form.focus == focus;
    // Row indexes follow `form.fields()` so a click maps straight back to the
    // focus value; Submit is never a clickable row.
    let field_index = |focus: AddFocus| {
        form.fields()
            .iter()
            .position(|field| *field == focus)
            .unwrap_or(0)
    };
    let mut fields = Vec::new();
    let mut next_row = 2u16;
    match form.tab {
        AddTab::New => {
            let hint = format!("directory under {}", app.config.projects_root.display());
            let (_, hit) = field_hit(
                frame,
                chunks[0],
                next_row,
                "Name",
                &form.name,
                focused(AddFocus::Name),
                &hint,
                field_index(AddFocus::Name),
            );
            fields.push(hit);
            next_row += 3;
        }
        AddTab::Link => {
            let (_, hit) = field_hit(
                frame,
                chunks[0],
                next_row,
                "Path",
                &form.path,
                focused(AddFocus::Path),
                "Ctrl-Space complete · Ctrl-Z zoxide · creates a symlink",
                field_index(AddFocus::Path),
            );
            fields.push(hit);
            next_row += 3;
            let (_, hit) = field_hit(
                frame,
                chunks[0],
                next_row,
                "Name",
                &form.name,
                focused(AddFocus::Name),
                "",
                field_index(AddFocus::Name),
            );
            fields.push(hit);
            next_row += 2;
        }
        AddTab::Clone => {
            let (_, hit) = field_hit(
                frame,
                chunks[0],
                next_row,
                "URL",
                &form.url,
                focused(AddFocus::Url),
                "https:// or ssh; name is filled from the URL",
                field_index(AddFocus::Url),
            );
            fields.push(hit);
            next_row += 3;
            let (_, hit) = field_hit(
                frame,
                chunks[0],
                next_row,
                "Name",
                &form.name,
                focused(AddFocus::Name),
                "",
                field_index(AddFocus::Name),
            );
            fields.push(hit);
            next_row += 2;
        }
    }
    let vm = form.vm.as_deref().unwrap_or("-");
    let (_, hit) = field_hit(
        frame,
        chunks[0],
        next_row,
        "VM",
        &format!("◀ {vm} ▶"),
        focused(AddFocus::Vm),
        "(unassigned when -)",
        field_index(AddFocus::Vm),
    );
    fields.push(hit);
    next_row += 2;
    fields.retain(|hit| hit.rect.height > 0);

    let notes = Rect {
        y: chunks[0].y + next_row.min(chunks[0].height),
        height: chunks[0].height.saturating_sub(next_row),
        ..chunks[0]
    };
    let mut rows = Vec::new();
    let mut lines = Vec::new();
    if form.tab == AddTab::Link && !form.suggestions.is_empty() {
        lines.push(Line::from(Span::styled(
            " suggestions (↑↓ select, Enter takes)",
            Style::default().fg(MUTED),
        )));
        for (index, path) in form.suggestions.iter().take(8).enumerate() {
            let selected = form.suggestion_cursor == Some(index);
            let style = if selected {
                Style::default().fg(ON_ACCENT).bg(CYAN)
            } else {
                Style::default().fg(TEXT)
            };
            lines.push(Line::from(Span::styled(
                format!("  {}", path.display()),
                style,
            )));
            // The header occupies the first note row, suggestions follow.
            if 1 + index < notes.height as usize {
                rows.push(RowHit {
                    rect: Rect {
                        x: notes.x,
                        y: notes.y + 1 + index as u16,
                        width: notes.width,
                        height: 1,
                    },
                    index,
                });
            }
        }
        lines.push(Line::default());
    }

    match form.tab {
        AddTab::New => lines.push(Line::from(Span::styled(
            format!(
                " template: {}",
                if app.config.templates_dir.join("AGENTS.md").is_file() {
                    app.config
                        .templates_dir
                        .join("AGENTS.md")
                        .display()
                        .to_string()
                } else {
                    "built-in AGENTS.md".to_string()
                }
            ),
            Style::default().fg(MUTED),
        ))),
        AddTab::Link => lines.push(Line::from(Span::styled(
            " The directory is not moved or copied; its files stay where they are.",
            Style::default().fg(MUTED),
        ))),
        AddTab::Clone => lines.push(Line::from(Span::styled(
            " Hooks, fsmonitor, LFS smudging and local protocol access stay disabled.",
            Style::default().fg(MUTED),
        ))),
    }
    if let Some(busy) = &form.busy {
        lines.push(Line::from(Span::styled(
            format!(" {} {busy} in progress…", spinner(app.tick())),
            Style::default().fg(YELLOW).add_modifier(Modifier::BOLD),
        )));
    }
    if let Some(error) = &form.error {
        lines.push(Line::from(Span::styled(
            format!(" error: {error}"),
            Style::default().fg(RED),
        )));
    }
    frame.render_widget(Paragraph::new(lines), notes);
    let submit = if form.busy.is_some() {
        "Working"
    } else {
        match form.tab {
            AddTab::New => "Create",
            AddTab::Link => "Link",
            AddTab::Clone => "Clone",
        }
    };
    // The tab strip is drawn by the shared chrome; record its cells so a
    // click on "2 Link" switches tabs just like the footer chip.
    let mut footer = Vec::new();
    let mut x = chunks[0].x + 1;
    let y = chunks[0].y.saturating_sub(2);
    for (index, (key, label)) in tabs.iter().enumerate() {
        let width =
            unicode_width::UnicodeWidthStr::width(format!(" {key} {label} ").as_str()) as u16;
        footer.push(FooterHit {
            rect: Rect {
                x,
                y,
                width,
                height: 1,
            },
            action: match index {
                0 => ActionId::AddTabNew,
                1 => ActionId::AddTabLink,
                _ => ActionId::AddTabClone,
            },
        });
        x += width + 1;
    }
    footer.extend(hint_line(
        frame,
        app,
        chunks[1],
        &[
            Hint::new("Tab", "field", ActionId::NextField, "—"),
            Hint::new("Enter", submit, ActionId::SubmitAdd, "hegn project add"),
            Hint::new("Esc", "cancel", ActionId::Close, "—"),
        ],
    ));
    ModalHits {
        footer,
        fields,
        rows,
        ..ModalHits::default()
    }
}

pub(crate) fn render_clone_report(
    frame: &mut Frame,
    app: &App,
    modal: &CloneReportModal,
    area: Rect,
) -> ModalHits {
    let inner = chrome(
        frame,
        area,
        &Chrome::new(&format!("clone report — {}", modal.name), 90, 80),
    );

    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Min(4), Constraint::Length(1)])
        .split(inner);

    let mut lines = Vec::new();
    // A cut-short walk is the report's most important fact: entries beyond the
    // limit were never inspected, so findings may be hiding behind them. The
    // warning goes first and suppresses the reassuring "no findings" line.
    if let Some(warning) = modal.report.truncation_warning() {
        lines.push(Line::from(Span::styled(
            format!(" warning: {warning}"),
            Style::default().fg(YELLOW).add_modifier(Modifier::BOLD),
        )));
    }
    if modal.report.findings.is_empty() && !modal.report.truncated {
        lines.push(Line::from(Span::styled(
            " no findings; the repository looks ordinary",
            Style::default().fg(GREEN),
        )));
    }
    for finding in &modal.report.findings {
        let severity_color = match finding.severity {
            Severity::Critical | Severity::High => RED,
            Severity::Medium => YELLOW,
            Severity::Low | Severity::Info => CYAN,
        };
        lines.push(Line::from(vec![
            Span::styled(
                format!(" [{}] ", finding.severity.label()),
                Style::default()
                    .fg(ON_ACCENT)
                    .bg(severity_color)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(format!("{}  ", finding.rule), Style::default().fg(MUTED)),
            Span::styled(finding.title.clone(), Style::default().fg(TEXT)),
        ]));
        if !finding.detail.is_empty() {
            lines.push(Line::from(Span::styled(
                format!("   {}", finding.detail),
                Style::default().fg(MUTED),
            )));
        }
    }
    if !modal.report.large_files.is_empty() {
        lines.push(Line::default());
        lines.push(Line::from(Span::styled(
            " largest files",
            Style::default().fg(MUTED),
        )));
        for (path, size) in &modal.report.large_files {
            lines.push(Line::from(Span::styled(
                format!(
                    "   {} ({})",
                    path.display(),
                    crate::shared::text::human_bytes(*size)
                ),
                Style::default().fg(TEXT),
            )));
        }
    }
    lines.push(Line::default());
    lines.push(Line::from(Span::styled(
        format!(
            " Keep registers {}; Delete removes only this fresh clone.",
            modal.path.display()
        ),
        Style::default().fg(MUTED),
    )));
    let pane = scroll_pane(chunks[0], lines.len(), modal.scroll);
    render_scrolled(frame, app, &pane, lines);
    let footer = hint_line(
        frame,
        app,
        chunks[1],
        &[
            Hint::new(
                "d",
                "Delete clone",
                ActionId::CloneDelete,
                "hegn project delete --delete-files",
            ),
            Hint::new(
                "Esc/Enter",
                "Keep",
                ActionId::CloneKeep,
                "hegn project clone --yes",
            ),
        ],
    );
    ModalHits {
        footer,
        scroll: pane.hit,
        ..ModalHits::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::project::{RepoReport, ScanFinding};
    use crate::tui::app::{AddFocus, AddProjectForm, AddTab, CloneReportModal, Modal};
    use crate::tui::ui::test_support::*;
    use ratatui::style::Color;
    use std::path::PathBuf;

    fn left_click(app: &mut App, column: u16, row: u16) {
        app.handle_mouse(crossterm::event::MouseEvent {
            kind: crossterm::event::MouseEventKind::Down(crossterm::event::MouseButton::Left),
            column,
            row,
            modifiers: crossterm::event::KeyModifiers::NONE,
        });
    }

    #[test]
    fn add_project_fields_register_clickable_rows() {
        let (_dir, mut app) = app();
        app.modal = Some(Modal::AddProject(AddProjectForm::new(AddTab::Link)));
        let (_, hits) = render(&app);
        let indexes: Vec<usize> = hits.fields.iter().map(|hit| hit.index).collect();
        assert_eq!(indexes, vec![0, 1, 2], "Path, Name and VM are clickable");
        assert!(
            hits.fields
                .iter()
                .all(|hit| hit.rect.height == 1 && hit.rect.width > 0),
            "{:?}",
            hits.fields
        );
        assert!(
            hits.fields
                .windows(2)
                .all(|pair| pair[0].rect.y < pair[1].rect.y),
            "rows are stacked in visual order: {:?}",
            hits.fields
        );

        app.modal = Some(Modal::AddProject(AddProjectForm::new(AddTab::New)));
        let (_, hits) = render(&app);
        assert_eq!(
            hits.fields.iter().map(|hit| hit.index).collect::<Vec<_>>(),
            vec![0, 1],
            "the new tab has Name and VM, never Submit"
        );
    }

    #[test]
    fn clicking_an_add_project_field_row_focuses_it() {
        let (_dir, mut app) = app();
        let mut form = AddProjectForm::new(AddTab::Link);
        form.error = Some("stale".into());
        app.modal = Some(Modal::AddProject(form));
        let (_, hits) = render(&app);
        app.modal_fields = hits.fields.clone();

        let name = hits.fields.iter().find(|hit| hit.index == 1).unwrap();
        left_click(&mut app, name.rect.x + 2, name.rect.y);
        let Some(Modal::AddProject(form)) = &app.modal else {
            panic!("the modal stays open");
        };
        assert_eq!(form.focus, AddFocus::Name);
        assert!(form.error.is_none(), "a click clears the old error");

        let path = hits.fields.iter().find(|hit| hit.index == 0).unwrap();
        left_click(&mut app, path.rect.x + 2, path.rect.y);
        let Some(Modal::AddProject(form)) = &app.modal else {
            panic!("the modal stays open");
        };
        assert_eq!(form.focus, AddFocus::Path);
    }

    #[test]
    fn focused_add_project_row_is_highlighted_across_the_row() {
        let (_dir, mut app) = app();
        let mut form = AddProjectForm::new(AddTab::New);
        form.name = "demo".into();
        app.modal = Some(Modal::AddProject(form));
        let (_, hits, buffer) = render_buffer(&app, 120, 42);
        let name = hits
            .fields
            .iter()
            .find(|hit| hit.index == 0)
            .expect("the name row is clickable");
        let label = &buffer[(name.rect.x, name.rect.y)];
        let value = &buffer[(name.rect.x + 12, name.rect.y)];
        assert_eq!(
            label.bg, value.bg,
            "the label and value share the focus background"
        );
        assert_ne!(label.bg, Color::Reset, "the focused row is shaded");
        for x in name.rect.x..name.rect.x + name.rect.width - 1 {
            assert_eq!(
                buffer[(x, name.rect.y)].bg,
                label.bg,
                "the highlight spans the whole content row at {x}"
            );
        }

        let vm = hits
            .fields
            .iter()
            .find(|hit| hit.index == 1)
            .expect("the VM row is clickable");
        assert_eq!(
            buffer[(vm.rect.x, vm.rect.y)].bg,
            Color::Reset,
            "only the focused row is shaded"
        );
    }

    #[test]
    fn suggestions_register_clickable_rows() {
        let (_dir, mut app) = app();
        let mut form = AddProjectForm::new(AddTab::Link);
        form.suggestions = vec![
            PathBuf::from("/projects/alpha"),
            PathBuf::from("/projects/beta"),
        ];
        form.suggestion_cursor = Some(0);
        app.modal = Some(Modal::AddProject(form));
        let (text, hits) = render(&app);
        assert!(text.contains("/projects/alpha"), "{text}");
        assert_eq!(
            hits.rows.iter().map(|hit| hit.index).collect::<Vec<_>>(),
            vec![0, 1]
        );
        assert!(
            hits.rows[1].rect.y > hits.rows[0].rect.y,
            "suggestions stack downwards"
        );
    }

    #[test]
    fn add_project_modal_renders_all_three_tabs_and_the_link_hint() {
        let (_dir, mut app) = app();
        app.modal = Some(Modal::AddProject(AddProjectForm::new(AddTab::Link)));
        let (text, hits) = render(&app);
        assert!(text.contains("add project"), "{text}");
        assert!(text.contains("1 New"), "{text}");
        assert!(text.contains("2 Link"), "{text}");
        assert!(text.contains("3 Clone"), "{text}");
        assert!(text.contains("Ctrl-Space"), "{text}");
        assert!(
            hits.footer
                .iter()
                .any(|hit| hit.action == ActionId::SubmitAdd)
        );
    }

    #[test]
    fn add_project_footer_does_not_duplicate_the_tab_numbers() {
        let (_dir, mut app) = app();
        app.modal = Some(Modal::AddProject(AddProjectForm::new(AddTab::New)));
        let (text, hits) = render(&app);

        // The chrome tab strip already shows "1 New 2 Link 3 Clone".
        for duplicate in ["<1> new", "<2> link", "<3> clone"] {
            assert!(
                !text.contains(duplicate),
                "{duplicate} still rendered:\n{text}"
            );
        }
        for hint in ["<Tab> field", "<Enter>", "<Esc> cancel"] {
            assert!(text.contains(hint), "{hint} missing:\n{text}");
        }
        assert!(
            hits.footer
                .iter()
                .any(|hit| hit.action == ActionId::NextField)
        );
        assert!(
            hits.footer
                .iter()
                .any(|hit| hit.action == ActionId::SubmitAdd)
        );
        assert!(hits.footer.iter().any(|hit| hit.action == ActionId::Close));
        // The clickable tab strip cells are still recorded.
        assert!(
            hits.footer
                .iter()
                .any(|hit| hit.action == ActionId::AddTabClone)
        );
    }

    #[test]
    fn clicking_a_modal_tab_switches_the_add_project_tab() {
        let (_dir, mut app) = app();
        app.modal = Some(Modal::AddProject(AddProjectForm::new(AddTab::Link)));
        let (_, hits) = render(&app);
        let tab = hits
            .footer
            .iter()
            .find(|hit| hit.action == ActionId::AddTabClone)
            .copied()
            .expect("the clone tab is clickable");
        app.footer_hits = hits.footer;
        app.handle_mouse(crossterm::event::MouseEvent {
            kind: crossterm::event::MouseEventKind::Down(crossterm::event::MouseButton::Left),
            column: tab.rect.x,
            row: tab.rect.y,
            modifiers: crossterm::event::KeyModifiers::NONE,
        });
        assert!(matches!(
            app.modal,
            Some(Modal::AddProject(AddProjectForm {
                tab: AddTab::Clone,
                ..
            }))
        ));
    }

    #[test]
    fn clone_report_warns_when_the_scan_was_truncated() {
        let (_dir, mut app) = app();
        app.modal = Some(Modal::CloneReport(CloneReportModal {
            name: "demo".into(),
            path: PathBuf::from("/projects/demo"),
            vm: None,
            report: RepoReport {
                truncated: true,
                entries_scanned: 100_000,
                ..RepoReport::default()
            },
            scroll: 0,
        }));
        let (text, _, buffer) = render_buffer(&app, 120, 42);
        assert!(
            text.contains("scan stopped after 100000 entries; the list is incomplete"),
            "{text}"
        );
        assert!(
            !text.contains("the repository looks ordinary"),
            "a truncated scan must never look reassuring:\n{text}"
        );
        let row = text
            .lines()
            .position(|line| line.contains("scan stopped after"))
            .expect("the truncation warning is rendered") as u16;
        let column = (0..buffer.area.width)
            .find(|x| buffer[(*x, row)].symbol() == "w")
            .expect("the warning starts with its label");
        assert_eq!(
            buffer[(column, row)].fg,
            YELLOW,
            "the truncation warning uses the warning colour"
        );
    }

    #[test]
    fn clone_report_wheel_scrolls_long_finding_lists() {
        let (_dir, mut app) = app();
        app.modal = Some(Modal::CloneReport(CloneReportModal {
            name: "demo".into(),
            path: PathBuf::from("/projects/demo"),
            vm: None,
            report: RepoReport {
                findings: (0..40)
                    .map(|index| ScanFinding {
                        severity: Severity::Low,
                        rule: "rule",
                        title: format!("finding {index}"),
                        detail: String::new(),
                    })
                    .collect(),
                large_files: Vec::new(),
                ..RepoReport::default()
            },
            scroll: 0,
        }));
        let (_, hits) = render_sized(&app, 120, 24);
        let hit = hits
            .modal_scroll
            .expect("a long report exposes a scrollbar");
        app.modal_scroll = Some(hit);
        app.handle_mouse(crossterm::event::MouseEvent {
            kind: crossterm::event::MouseEventKind::ScrollDown,
            column: hit.rect.x,
            row: hit.rect.y,
            modifiers: crossterm::event::KeyModifiers::NONE,
        });
        let Some(Modal::CloneReport(modal)) = &app.modal else {
            panic!("the report stays open");
        };
        assert!(modal.scroll > 0, "the wheel scrolls the findings");
    }

    #[test]
    fn clone_report_lists_findings_with_explicit_delete_and_keep() {
        let (_dir, mut app) = app();
        app.modal = Some(Modal::CloneReport(CloneReportModal {
            name: "demo".into(),
            path: PathBuf::from("/projects/demo"),
            vm: None,
            report: RepoReport {
                findings: vec![ScanFinding {
                    severity: Severity::High,
                    rule: "git_hook",
                    title: ".git/hooks/post-checkout".into(),
                    detail: "Hook runs on git operations".into(),
                }],
                large_files: Vec::new(),
                ..RepoReport::default()
            },
            scroll: 0,
        }));
        let (text, hits) = render(&app);
        assert!(text.contains("clone report"), "{text}");
        assert!(text.contains("[HIGH]"), "{text}");
        assert!(text.contains(".git/hooks/post-checkout"), "{text}");
        assert!(text.contains("<d> Delete clone"), "{text}");
        assert!(text.contains("<Esc/Enter> Keep"), "{text}");
        assert!(
            hits.footer
                .iter()
                .any(|hit| hit.action == ActionId::CloneDelete)
        );
        assert!(
            hits.footer
                .iter()
                .any(|hit| hit.action == ActionId::CloneKeep)
        );
    }
}
