//! Unified add-project modal (New | Link | Clone) and the clone report.

use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;

use crate::security::Severity;
use crate::tui::app::{
    ActionId, AddFocus, AddProjectForm, AddTab, App, CloneReportModal, FooterHit,
};

use super::super::theme::{ACCENT, CYAN, GREEN, MUTED, ON_ACCENT, RED, TEXT, YELLOW};
use super::super::widgets::{Chrome, Hint, chrome, field, hint_line};

pub(crate) fn render_add_project(
    frame: &mut Frame,
    app: &App,
    form: &AddProjectForm,
    area: Rect,
) -> Vec<FooterHit> {
    let inner = chrome(frame, area, &Chrome::tabs("add project", 82, 72, &[]));

    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Min(6), Constraint::Length(1)])
        .split(inner);

    let mut tabs = vec![Span::raw(" ")];
    for tab in AddTab::ALL {
        let active = tab == form.tab;
        let label = format!(" {} {} ", tab.number(), tab.label());
        let style = if active {
            Style::default()
                .fg(ON_ACCENT)
                .bg(ACCENT)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(MUTED)
        };
        tabs.push(Span::styled(label, style));
        tabs.push(Span::raw(" "));
    }
    frame.render_widget(
        Paragraph::new(Line::from(tabs)),
        Rect {
            height: 1,
            ..chunks[0]
        },
    );

    let focused = |focus: AddFocus| form.focus == focus;
    let mut next_row = 2u16;
    match form.tab {
        AddTab::New => {
            let hint = format!("directory under {}", app.config.projects_root.display());
            field(
                frame,
                chunks[0],
                next_row,
                "Name",
                &form.name,
                focused(AddFocus::Name),
                &hint,
            );
            next_row += 3;
        }
        AddTab::Link => {
            field(
                frame,
                chunks[0],
                next_row,
                "Path",
                &form.path,
                focused(AddFocus::Path),
                "Ctrl-Space complete · Ctrl-Z zoxide · creates a symlink",
            );
            next_row += 3;
            field(
                frame,
                chunks[0],
                next_row,
                "Name",
                &form.name,
                focused(AddFocus::Name),
                "",
            );
            next_row += 2;
        }
        AddTab::Clone => {
            field(
                frame,
                chunks[0],
                next_row,
                "URL",
                &form.url,
                focused(AddFocus::Url),
                "https:// or ssh; name is filled from the URL",
            );
            next_row += 3;
            field(
                frame,
                chunks[0],
                next_row,
                "Name",
                &form.name,
                focused(AddFocus::Name),
                "",
            );
            next_row += 2;
        }
    }
    let vm = form.vm.as_deref().unwrap_or("-");
    field(
        frame,
        chunks[0],
        next_row,
        "VM",
        &format!("◀ {vm} ▶"),
        focused(AddFocus::Vm),
        "(unassigned when -)",
    );
    next_row += 2;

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
            format!(" {busy} in progress…"),
            Style::default().fg(YELLOW).add_modifier(Modifier::BOLD),
        )));
    }
    if let Some(error) = &form.error {
        lines.push(Line::from(Span::styled(
            format!(" error: {error}"),
            Style::default().fg(RED),
        )));
    }
    let notes = Rect {
        y: chunks[0].y + next_row.min(chunks[0].height),
        height: chunks[0].height.saturating_sub(next_row),
        ..chunks[0]
    };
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
    hint_line(
        frame,
        app,
        chunks[1],
        &[
            Hint::new("Tab", "field", ActionId::NextField, "—"),
            Hint::new("1", "new", ActionId::AddTabNew, "hegn project create"),
            Hint::new("2", "link", ActionId::AddTabLink, "hegn project import"),
            Hint::new("3", "clone", ActionId::AddTabClone, "hegn project clone"),
            Hint::new("Enter", submit, ActionId::SubmitAdd, "hegn project add"),
            Hint::new("Esc", "cancel", ActionId::Close, "—"),
        ],
    )
}

pub(crate) fn render_clone_report(
    frame: &mut Frame,
    app: &App,
    modal: &CloneReportModal,
    area: Rect,
) -> Vec<FooterHit> {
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
    if modal.report.findings.is_empty() {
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
    let body = Paragraph::new(lines).scroll((modal.scroll.min(u16::MAX as usize) as u16, 0));
    frame.render_widget(body, chunks[0]);

    hint_line(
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
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::project::{RepoReport, ScanFinding};
    use crate::tui::app::{AddProjectForm, AddTab, CloneReportModal, Modal};
    use crate::tui::ui::test_support::*;
    use std::path::PathBuf;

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
