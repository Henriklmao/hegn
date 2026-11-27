//! Unified add-project modal (New | Link | Clone) and the clone report.

use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Borders, Clear, Paragraph};

use crate::security::Severity;
use crate::tui::app::{
    ActionId, AddFocus, AddProjectForm, AddTab, App, CloneReportModal, FooterHit,
};

use super::super::screens::footer::{FooterDef, hint_buttons};
use super::super::theme::{ACCENT, CYAN, GREEN, MUTED, ON_ACCENT, RED, TEXT, YELLOW, centered};

pub(crate) fn render_add_project(
    frame: &mut Frame,
    app: &App,
    form: &AddProjectForm,
    area: Rect,
) -> Vec<FooterHit> {
    let rect = centered(area, 82, 72);
    frame.render_widget(Clear, rect);
    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(ACCENT))
        .title(Span::styled(
            " add project ",
            Style::default().fg(ACCENT).add_modifier(Modifier::BOLD),
        ))
        .style(Style::default());
    let inner = block.inner(rect);
    frame.render_widget(block, rect);

    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Min(6), Constraint::Length(2)])
        .split(inner);

    let mut lines = Vec::new();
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
    lines.push(Line::from(tabs));
    lines.push(Line::default());

    let focused = |field: AddFocus| form.focus == field;
    match form.tab {
        AddTab::New => {
            lines.push(field_line("Name", &form.name, focused(AddFocus::Name)));
            lines.push(Line::from(Span::styled(
                format!(
                    "       directory under {}",
                    app.config.projects_root.display()
                ),
                Style::default().fg(MUTED),
            )));
        }
        AddTab::Link => {
            lines.push(field_line("Path", &form.path, focused(AddFocus::Path)));
            lines.push(Line::from(Span::styled(
                "       Ctrl-Space complete · Ctrl-Z zoxide · creates a symlink",
                Style::default().fg(MUTED),
            )));
            lines.push(field_line("Name", &form.name, focused(AddFocus::Name)));
        }
        AddTab::Clone => {
            lines.push(field_line("URL", &form.url, focused(AddFocus::Url)));
            lines.push(Line::from(Span::styled(
                "       https:// or ssh; name is filled from the URL",
                Style::default().fg(MUTED),
            )));
            lines.push(field_line("Name", &form.name, focused(AddFocus::Name)));
        }
    }

    let vm = form.vm.as_deref().unwrap_or("-");
    let vm_style = if focused(AddFocus::Vm) {
        Style::default().fg(CYAN).add_modifier(Modifier::BOLD)
    } else {
        Style::default().fg(TEXT)
    };
    lines.push(Line::from(vec![
        Span::styled("VM     ", Style::default().fg(MUTED)),
        Span::styled("◀ ", Style::default().fg(MUTED)),
        Span::styled(vm.to_string(), vm_style),
        Span::styled(" ▶  (unassigned when -)", Style::default().fg(MUTED)),
    ]));
    lines.push(Line::default());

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
    frame.render_widget(Paragraph::new(lines), chunks[0]);

    let submit = if form.busy.is_some() {
        "Working"
    } else {
        match form.tab {
            AddTab::New => "Create",
            AddTab::Link => "Link",
            AddTab::Clone => "Clone",
        }
    };
    hint_buttons(
        frame,
        app,
        chunks[1],
        &[
            FooterDef {
                key: "Tab",
                label: "Field",
                action: ActionId::NextField,
            },
            FooterDef {
                key: "1",
                label: "New",
                action: ActionId::AddTabNew,
            },
            FooterDef {
                key: "2",
                label: "Link",
                action: ActionId::AddTabLink,
            },
            FooterDef {
                key: "3",
                label: "Clone",
                action: ActionId::AddTabClone,
            },
            FooterDef {
                key: "Enter",
                label: submit,
                action: ActionId::SubmitAdd,
            },
            FooterDef {
                key: "Esc",
                label: "Cancel",
                action: ActionId::Close,
            },
        ],
    )
}

fn field_line(label: &str, value: &str, focused: bool) -> Line<'static> {
    let marker = if focused { "▌" } else { "" };
    let style = if focused {
        Style::default().fg(CYAN).add_modifier(Modifier::BOLD)
    } else {
        Style::default().fg(TEXT)
    };
    Line::from(vec![
        Span::styled(format!("{label:<6} "), Style::default().fg(MUTED)),
        Span::styled(value.to_string(), style),
        Span::styled(marker.to_string(), Style::default().fg(CYAN)),
    ])
}

pub(crate) fn render_clone_report(
    frame: &mut Frame,
    app: &App,
    modal: &CloneReportModal,
    area: Rect,
) -> Vec<FooterHit> {
    let rect = centered(area, 90, 80);
    frame.render_widget(Clear, rect);
    let color = if modal.report.has_high_findings() {
        RED
    } else {
        YELLOW
    };
    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(color))
        .title(Span::styled(
            format!(" clone report — {} ", modal.name),
            Style::default().fg(color).add_modifier(Modifier::BOLD),
        ))
        .style(Style::default());
    let inner = block.inner(rect);
    frame.render_widget(block, rect);

    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Min(4), Constraint::Length(2)])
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

    hint_buttons(
        frame,
        app,
        chunks[1],
        &[
            FooterDef {
                key: "d",
                label: "Delete clone",
                action: ActionId::CloneDelete,
            },
            FooterDef {
                key: "Esc/Enter",
                label: "Keep",
                action: ActionId::CloneKeep,
            },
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
