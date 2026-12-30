//! Project screen: stacked sections beside the terminal (`Split`) or one
//! expanded section with collapsed sibling headers (`Focus`).

use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;

use crate::RenderHits;
use hegn_tui_app::app::{ActionId, App, ProjectSection, ProjectView, SectionHit};

use super::super::theme::{ACCENT, GREEN, MUTED, TEXT, YELLOW, tab_block};
use super::super::widgets::{Hint, hint_bar};
use super::git::render_git;
use super::health::render_health;
use super::project_vm::render_project_vm;
use super::projects::branch_color;
use super::snapshots::render_snapshots;
use super::terminal::{render_terminal_pane, render_terminal_strip};

/// Below this width the split view gives the terminal the full width.
const TERMINAL_ONLY_WIDTH: u16 = 80;
/// A pane needs this many rows before the hint row is drawn.
const MIN_HINT_HEIGHT: u16 = 6;

pub(crate) fn hints(section: ProjectSection) -> Vec<Hint<'static>> {
    match section {
        ProjectSection::Vm => vec![
            Hint::new(
                "Enter",
                "attach",
                ActionId::StartVm,
                "hegn attach --vm <vm>",
            ),
            Hint::new(
                "F",
                "files",
                ActionId::OpenFileManager,
                "hegn vm files <vm>",
            ),
            Hint::new("L", "launch", ActionId::Launch, "hegn launch <project>"),
            Hint::new(
                "e",
                "vm.toml",
                ActionId::VmConfig,
                "hegn config edit vm <vm>",
            ),
        ],
        ProjectSection::Snapshots => vec![
            Hint::new("n", "new", ActionId::NewSnapshot, "hegn snapshot create"),
            Hint::new(
                "Enter",
                "restore",
                ActionId::Restore,
                "hegn snapshot restore",
            ),
            Hint::new(
                "d",
                "delete",
                ActionId::DeleteSnapshot,
                "hegn snapshot delete",
            ),
        ],
        ProjectSection::Health => vec![Hint::new("r", "refresh", ActionId::Refresh, "hegn doctor")],
        ProjectSection::Git => vec![Hint::new(
            "c",
            "checkpoint",
            ActionId::GitCheckpoint,
            "hegn project checkpoint",
        )],
    }
}

pub(crate) fn render_project_panel(frame: &mut Frame, app: &App, area: Rect) {
    let block = tab_block(
        " details ".to_string(),
        3,
        app.focus == hegn_tui_app::app::Focus::Details,
    );
    let inner = block.inner(area);
    frame.render_widget(block, area);

    let Some(project) = app.selected_project() else {
        frame.render_widget(
            Paragraph::new(Line::from(Span::styled(
                "Select a project.",
                Style::default().fg(MUTED),
            ))),
            inner,
        );
        return;
    };

    let vm = app.project_vm_name(&project.path).unwrap_or("unassigned");
    let harness = app
        .project_vm(&project.path)
        .map(|summary| summary.harness.label().to_string())
        .unwrap_or_else(|| "—".to_string());
    let configs = app
        .project_vm(&project.path)
        .and_then(|summary| app.vm_profiles.get(&summary.name))
        .map(|profiles| {
            if profiles.is_empty() {
                "harness preset only".to_string()
            } else {
                profiles.join(", ")
            }
        })
        .unwrap_or_else(|| "—".to_string());
    let lines = vec![
        Line::from(vec![
            Span::styled(" project   ", Style::default().fg(MUTED)),
            Span::styled(
                project.name.clone(),
                Style::default().fg(ACCENT).add_modifier(Modifier::BOLD),
            ),
        ]),
        Line::from(vec![
            Span::styled(" vm        ", Style::default().fg(MUTED)),
            Span::styled(
                format!("⬢ {vm}"),
                Style::default().fg(if vm == "unassigned" { YELLOW } else { TEXT }),
            ),
        ]),
        Line::from(vec![
            Span::styled(" harness   ", Style::default().fg(MUTED)),
            Span::styled(harness, Style::default().fg(TEXT)),
        ]),
        Line::from(vec![
            Span::styled(" configs   ", Style::default().fg(MUTED)),
            Span::styled(configs, Style::default().fg(TEXT)),
        ]),
        Line::from(vec![
            Span::styled(" git       ", Style::default().fg(MUTED)),
            Span::styled(
                project.git.badge(),
                Style::default().fg(branch_color(&project.git)),
            ),
        ]),
        Line::from(Span::styled(
            " e Editor · g Lazygit · F Files · Enter open + attach",
            Style::default().fg(MUTED),
        )),
    ];
    frame.render_widget(Paragraph::new(lines), inner);
}

pub(crate) fn render_project(frame: &mut Frame, app: &App, area: Rect) -> RenderHits {
    match app.project_view {
        ProjectView::Split => render_project_split(frame, app, area),
        ProjectView::Focus => render_project_focus(frame, app, area),
    }
}

fn render_project_split(frame: &mut Frame, app: &App, area: Rect) -> RenderHits {
    if area.width < TERMINAL_ONLY_WIDTH {
        let mut hits = RenderHits::default();
        render_terminal_pane(frame, app, area);
        hits.terminal = Some(area);
        return hits;
    }
    let columns = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Percentage(45), Constraint::Percentage(55)])
        .split(area);
    let rows = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Percentage(25),
            Constraint::Percentage(25),
            Constraint::Percentage(25),
            Constraint::Percentage(25),
        ])
        .split(columns[0]);

    let mut hits = RenderHits::default();
    for (index, section) in ProjectSection::ALL.iter().copied().enumerate() {
        let section_hits = render_section(frame, app, rows[index], section);
        merge(&mut hits, section_hits);
    }
    render_terminal_pane(frame, app, columns[1]);
    hits.terminal = Some(columns[1]);
    hits
}

fn render_project_focus(frame: &mut Frame, app: &App, area: Rect) -> RenderHits {
    if area.height < 2 {
        return RenderHits::default();
    }
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Min(1), Constraint::Length(1)])
        .split(area);
    let body_height = chunks[0].height as usize;
    let active = app.project_section();
    // Four headers need at least one row each plus one readable section.
    if body_height < ProjectSection::ALL.len() + 2 {
        return render_project_split(frame, app, area);
    }
    let constraints: Vec<Constraint> = ProjectSection::ALL
        .iter()
        .map(|section| {
            if *section == active {
                Constraint::Min(4)
            } else {
                Constraint::Length(1)
            }
        })
        .collect();
    let rows = Layout::default()
        .direction(Direction::Vertical)
        .constraints(constraints)
        .split(chunks[0]);

    let mut hits = RenderHits::default();
    for (index, section) in ProjectSection::ALL.iter().copied().enumerate() {
        if section == active {
            let section_hits = render_section(frame, app, rows[index], section);
            merge(&mut hits, section_hits);
        } else {
            let rect = render_header(frame, app, rows[index], section);
            hits.sections.push(SectionHit { rect, section });
        }
    }
    hits.terminal_strip = render_terminal_strip(frame, app, chunks[1]);
    hits
}

fn render_header(frame: &mut Frame, app: &App, area: Rect, section: ProjectSection) -> Rect {
    if area.height == 0 {
        return area;
    }
    let rect = Rect { height: 1, ..area };
    let active = app.focus == section.focus();
    frame.render_widget(
        Paragraph::new(Line::from(vec![
            Span::styled(
                format!(" [{}] ", section.number()),
                Style::default()
                    .fg(if active { GREEN } else { YELLOW })
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                section.label(),
                Style::default()
                    .fg(if active { ACCENT } else { TEXT })
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled("  Enter to expand", Style::default().fg(MUTED)),
        ])),
        rect,
    );
    rect
}

fn render_section(frame: &mut Frame, app: &App, area: Rect, section: ProjectSection) -> RenderHits {
    if area.height == 0 || area.width == 0 {
        return RenderHits::default();
    }
    let section_hints = if section == app.project_section() && !app.terminal_focus {
        hints(section)
    } else {
        Vec::new()
    };
    let hint_rows = u16::from(!section_hints.is_empty() && area.height >= MIN_HINT_HEIGHT);
    let content = Rect {
        height: area.height.saturating_sub(hint_rows),
        ..area
    };
    let mut hits = RenderHits::default();
    match section {
        ProjectSection::Vm => {
            render_full(frame, app, content, section, &mut hits);
        }
        ProjectSection::Snapshots => {
            hits.snapshots = render_snapshots(frame, app, content, section.number());
        }
        ProjectSection::Health => render_full(frame, app, content, section, &mut hits),
        ProjectSection::Git => render_full(frame, app, content, section, &mut hits),
    }
    if hint_rows == 1 {
        let hint_area = Rect {
            y: area.y + area.height - 1,
            height: 1,
            ..area
        };
        hits.hints
            .extend(hint_bar(frame, hint_area, &section_hints, app.hovered));
    }
    hits.sections.push(SectionHit {
        rect: area,
        section,
    });
    hits
}

fn render_full(
    frame: &mut Frame,
    app: &App,
    area: Rect,
    section: ProjectSection,
    _hits: &mut RenderHits,
) {
    match section {
        ProjectSection::Vm => render_project_vm(frame, app, area, section.number()),
        ProjectSection::Snapshots => {
            render_snapshots(frame, app, area, section.number());
        }
        ProjectSection::Health => render_health(frame, app, area, section.number()),
        ProjectSection::Git => render_git(frame, app, area, section.number()),
    }
}

fn merge(into: &mut RenderHits, from: RenderHits) {
    into.snapshots.extend(from.snapshots);
    into.sections.extend(from.sections);
    into.hints.extend(from.hints);
    into.terminal = into.terminal.or(from.terminal);
    into.terminal_strip = into.terminal_strip.or(from.terminal_strip);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::*;
    use hegn_tui_app::app::{ActionId, Focus, Screen};
    use std::path::PathBuf;

    fn project_app() -> (tempfile::TempDir, App) {
        let (dir, mut app) = app();
        app.screen = Screen::Project;
        app.open_project = Some(PathBuf::from("/projects/demo"));
        app.project_view = ProjectView::Split;
        (dir, app)
    }

    #[test]
    fn split_view_renders_sections_beside_the_terminal() {
        let (_dir, app) = project_app();
        let (text, hits) = render(&app);
        for needle in ["vm", "snapshots", "health", "git", "terminal"] {
            assert!(text.contains(needle), "missing {needle} in:\n{text}");
        }
        assert_eq!(hits.sections.len(), 4);
        assert!(hits.terminal.is_some());
        assert!(hits.terminal_strip.is_none());
        assert!(!hits.hints.is_empty(), "sections carry hint chips");
    }

    #[test]
    fn project_screen_exposes_the_file_manager_hint() {
        let (_dir, mut app) = project_app();
        app.focus = Focus::Vm;
        let vm_hints = hints(ProjectSection::Vm);
        assert!(
            vm_hints.iter().any(|hint| hint.key == "F"
                && hint.label == "files"
                && hint.action == ActionId::OpenFileManager),
            "{vm_hints:?}"
        );
        let (text, hits) = render(&app);
        assert!(text.contains("<F> files"), "{text}");
        assert!(
            hits.hints
                .iter()
                .any(|hit| hit.action == ActionId::OpenFileManager)
        );
    }

    #[test]
    fn focus_view_expands_the_active_section_and_collapses_siblings() {
        let (_dir, mut app) = project_app();
        app.project_view = ProjectView::Focus;
        app.focus = Focus::Snapshots;
        let (text, hits) = render(&app);
        for needle in ["[1]", "[2]", "[3]", "[4]", "snapshots", "Enter to expand"] {
            assert!(text.contains(needle), "missing {needle} in:\n{text}");
        }
        assert_eq!(hits.sections.len(), 4);
        assert!(hits.terminal_strip.is_some());
    }

    #[test]
    fn tiny_project_panes_hide_the_hint_row() {
        let (_dir, app) = project_app();
        let (_, hits) = render_sized(&app, 40, 12);
        assert!(hits.hints.is_empty(), "40x12 has no room for chips");
    }

    #[test]
    fn only_the_active_section_renders_hints() {
        let (_dir, mut app) = project_app();
        app.focus = Focus::Snapshots;
        let (text, hits) = render(&app);
        assert!(text.contains("<n> new"), "missing snapshot hints:\n{text}");
        assert!(
            !text.contains("<L> launch"),
            "VM hints leaked while Snapshots is focused:\n{text}"
        );
        assert!(
            !hits.hints.iter().any(|hit| hit.action == ActionId::Launch),
            "inactive sections must not register hint hits"
        );
        assert!(
            hits.hints
                .iter()
                .any(|hit| hit.action == ActionId::NewSnapshot),
            "the active section carries its hint hits"
        );
    }

    #[test]
    fn terminal_focus_hides_every_section_hint() {
        let (_dir, mut app) = project_app();
        app.terminal_focus = true;
        let (text, hits) = render(&app);
        assert!(
            hits.hints.is_empty(),
            "terminal focus must hide section hints:\n{text}"
        );
        assert!(!text.contains("<L> launch"), "{text}");
        assert!(!text.contains("<n> new"), "{text}");
    }
}
