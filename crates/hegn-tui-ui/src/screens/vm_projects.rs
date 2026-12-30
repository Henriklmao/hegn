//! VM screen `1 Projects`: member list with primary and read-only markers.

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span, Text};
use ratatui::widgets::Paragraph;

use hegn_project::ProjectKind;
use hegn_tui_app::app::{App, Focus, RowHit};

use super::super::text::truncate;
use super::super::theme::{ACCENT, CYAN, MUTED, ON_ACCENT, TEXT, YELLOW, tab_block};

pub(crate) fn render_vm_projects(
    frame: &mut Frame,
    app: &App,
    area: Rect,
    number: usize,
) -> Vec<RowHit> {
    let active = app.focus == Focus::Projects;
    let block = tab_block(
        format!(" projects ({}) ", app.vm_members.len()),
        number,
        active,
    );
    let inner = block.inner(area);
    frame.render_widget(block, area);

    let mut hits = Vec::new();
    if app.vm_members.is_empty() {
        frame.render_widget(
            Paragraph::new(Text::from(vec![
                Line::from(Span::styled(
                    " no projects assigned",
                    Style::default().fg(MUTED),
                )),
                Line::from(Span::styled(
                    " press a to assign one · f to fork the selected project",
                    Style::default().fg(MUTED),
                )),
            ])),
            inner,
        );
        return hits;
    }

    let visible_rows = inner.height as usize;
    let offset = app
        .vm_member_selected
        .saturating_sub(visible_rows.saturating_sub(1));
    let mut lines = Vec::new();
    for (row, member) in app
        .vm_members
        .iter()
        .enumerate()
        .skip(offset)
        .take(visible_rows)
    {
        let selected = row == app.vm_member_selected && active;
        let base = if selected {
            Style::default()
                .fg(ON_ACCENT)
                .bg(CYAN)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(TEXT)
        };
        let muted = if selected {
            Style::default().fg(ON_ACCENT).bg(CYAN)
        } else {
            Style::default().fg(MUTED)
        };
        let kind = match member.kind {
            ProjectKind::External => "external",
            ProjectKind::Clone => "clone",
            ProjectKind::Worktree => "worktree",
        };
        let primary = app
            .active_vm_summary()
            .and_then(|summary| summary.primary.as_deref())
            == Some(member.name.as_str());
        // The registry keeps the canonical name; the picker may expose the
        // same directory through a differently named symlink.
        let display_name = app.project_alias(&member.path).unwrap_or(&member.name);
        let marker = if primary { "★" } else { "◇" };
        lines.push(Line::from(vec![
            Span::styled(
                format!(" {marker} "),
                if selected {
                    Style::default().fg(ON_ACCENT).bg(CYAN)
                } else {
                    Style::default().fg(if primary { YELLOW } else { ACCENT })
                },
            ),
            Span::styled(truncate(display_name, 26), base),
            Span::styled(format!("  {kind}"), muted),
            Span::styled(
                if member.read_only {
                    "  ro".to_string()
                } else {
                    String::new()
                },
                muted,
            ),
            Span::styled(
                if primary {
                    "  primary".to_string()
                } else {
                    String::new()
                },
                muted,
            ),
        ]));
        hits.push(RowHit {
            rect: Rect {
                x: inner.x,
                y: inner.y + (row - offset) as u16,
                width: inner.width,
                height: 1,
            },
            index: row,
        });
    }
    frame.render_widget(
        Paragraph::new(Text::from(lines)).style(Style::default()),
        inner,
    );
    hits
}

#[cfg(test)]
mod tests {
    use crate::test_support::*;
    use hegn_project::{GitSummary, Project, ProjectEntry, ProjectRegistry};
    use hegn_tui_app::app::Screen;

    #[cfg(unix)]
    #[test]
    fn vm_member_rows_show_the_picker_alias_but_keep_registry_identity() {
        use hegn_project::ProjectKind;
        use hegn_vm::registry::VmSummary;

        let (dir, mut app) = app();
        let canonical = dir.path().join("disp");
        std::fs::create_dir_all(&canonical).unwrap();
        let canonical = canonical.canonicalize().unwrap();
        let alias = app.config.projects_root.join("display-tui");
        std::os::unix::fs::symlink(&canonical, &alias).unwrap();

        let mut registry = ProjectRegistry::load(&app.config.state_dir).unwrap();
        registry
            .upsert(ProjectEntry {
                name: "disp".into(),
                path: canonical.clone(),
                vm: None,
                read_only: false,
                kind: ProjectKind::External,
                parent: None,
                managed: false,
                hidden: false,
                created_at: chrono::Utc::now(),
            })
            .unwrap();
        registry.assign("disp", "main", false).unwrap();
        app.refresh_project_entries();
        app.projects = vec![Project {
            name: "display-tui".into(),
            path: alias,
            git: GitSummary::default(),
            last_opened: None,
        }];
        app.vms = vec![VmSummary {
            name: "main".into(),
            harness: None,
            shell: hegn_config::Shell::Bash,
            primary: Some("disp".into()),
            members: 1,
            project: canonical.clone(),
            workspace: canonical,
            created_at: chrono::Utc::now(),
            state: "running".into(),
            vm_pid: None,
            serial_log: None,
            config_path: app.config.vms_dir.join("main/vm.toml"),
            vcpus: 2,
            memory_mib: 2048,
            error: None,
        }];
        app.open_vm_screen("main".into());
        assert_eq!(app.screen, Screen::Vm);

        let (text, _) = render(&app);
        assert!(text.contains("display-tui"), "{text}");
        assert!(
            !text.contains("◇ disp"),
            "the canonical registry name is only fallback display data:\n{text}"
        );
        assert!(text.contains("primary"), "{text}");
    }
}
