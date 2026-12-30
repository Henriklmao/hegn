//! Dashboard: projects and all VMs on the left, details and preview on the
//! right.

use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span, Text};
use ratatui::widgets::Paragraph;

use crate::RenderHits;
use hegn_tui_app::app::{ActionId, App, Focus, RowHit};

use super::super::theme::{ACCENT, GREEN, MUTED, ON_ACCENT, TEXT, YELLOW, tab_block};
use super::super::widgets::{Hint, hint_bar};
use super::project::render_project_panel;
use super::projects::render_projects;

const MIN_HINT_HEIGHT: u16 = 6;

pub(crate) fn project_hints(app: &App) -> Vec<Hint<'static>> {
    if app.searching {
        return vec![
            Hint::new("Enter", "open", ActionId::Open, "hegn open <project>"),
            Hint::new("Esc", "stop", ActionId::FilterStop, "hegn projects"),
        ];
    }
    if app.visible.is_empty() {
        return vec![Hint::new(
            "c",
            "new project",
            ActionId::Create,
            "hegn project create",
        )];
    }
    vec![
        Hint::new("c", "new", ActionId::Create, "hegn project create"),
        Hint::new("h", "link", ActionId::Import, "hegn project import"),
        Hint::new("/", "filter", ActionId::Filter, "hegn projects"),
        Hint::new(
            "F",
            "files",
            ActionId::OpenFileManager,
            "hegn vm files <vm>",
        ),
    ]
}

pub(crate) fn vm_hints(app: &App) -> Vec<Hint<'static>> {
    if app.vms.is_empty() {
        return vec![Hint::new("n", "new VM", ActionId::NewVm, "hegn vm create")];
    }
    vec![
        Hint::new("n", "new", ActionId::NewVm, "hegn vm create"),
        Hint::new(
            "a",
            "assign",
            ActionId::AssignProject,
            "hegn project assign",
        ),
        Hint::new(
            "F",
            "files",
            ActionId::OpenFileManager,
            "hegn vm files <vm>",
        ),
        Hint::new("S", "stop", ActionId::StopVm, "hegn vm stop"),
        Hint::new("s", "attach", ActionId::StartVm, "hegn attach --vm <vm>"),
    ]
}

pub(crate) fn details_hints(app: &App) -> Vec<Hint<'static>> {
    if app.active_project().is_none() {
        return Vec::new();
    }
    vec![
        Hint::new(
            "Enter",
            "open + attach",
            ActionId::Open,
            "hegn open <project>",
        ),
        Hint::new("e", "editor", ActionId::Edit, "hegn edit <project>"),
        Hint::new("g", "lazygit", ActionId::Lazygit, "hegn lazygit <project>"),
        Hint::new(
            "F",
            "files",
            ActionId::OpenFileManager,
            "hegn vm files <vm>",
        ),
    ]
}

pub(crate) fn preview_hints(app: &App) -> Vec<Hint<'static>> {
    if app.active_project().is_none() {
        return Vec::new();
    }
    vec![
        Hint::new("Enter", "open", ActionId::Open, "hegn open <project>"),
        Hint::new("v", "VM screen", ActionId::FocusVm, "hegn vm show <vm>"),
        Hint::new(
            "F",
            "files",
            ActionId::OpenFileManager,
            "hegn vm files <vm>",
        ),
    ]
}

pub(crate) fn render_dashboard(frame: &mut Frame, app: &App, area: Rect) -> RenderHits {
    let columns = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Percentage(40), Constraint::Min(24)])
        .split(area);
    let left = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Min(8), Constraint::Min(6)])
        .spacing(1)
        .split(columns[0]);
    let right = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Length(9), Constraint::Min(6)])
        .spacing(1)
        .split(columns[1]);

    // A 12-row terminal (9 body rows) has no room for chips, even when the
    // details pane nominally fits one row.
    let tall = area.height >= 12;
    let mut hits = RenderHits {
        dashboard_panes: vec![
            hegn_tui_app::app::PaneHit {
                rect: left[0],
                pane: Focus::Projects,
            },
            hegn_tui_app::app::PaneHit {
                rect: left[1],
                pane: Focus::Vms,
            },
            hegn_tui_app::app::PaneHit {
                rect: right[0],
                pane: Focus::Details,
            },
            hegn_tui_app::app::PaneHit {
                rect: right[1],
                pane: Focus::Preview,
            },
        ],
        ..RenderHits::default()
    };
    let (projects, project_chips) = render_pane(
        frame,
        app,
        left[0],
        app.focus == Focus::Projects,
        if tall { project_hints(app) } else { Vec::new() },
        |frame, rect| render_projects(frame, app, rect),
    );
    hits.projects = projects;
    hits.hints.extend(project_chips);
    if tall && left[0].width > 2 && left[0].height > 2 {
        hits.hints.push(hegn_tui_app::app::FooterHit {
            rect: Rect {
                x: left[0].x + 1,
                y: left[0].y + 1,
                width: left[0].width.saturating_sub(2),
                height: 1,
            },
            action: ActionId::Filter,
        });
    }

    let (vms, vm_chips) = render_pane(
        frame,
        app,
        left[1],
        app.focus == Focus::Vms,
        if tall { vm_hints(app) } else { Vec::new() },
        |frame, rect| render_vm_list(frame, app, rect),
    );
    hits.vms = vms;
    hits.hints.extend(vm_chips);

    let (_, details_chips) = render_pane(
        frame,
        app,
        right[0],
        app.focus == Focus::Details,
        if tall { details_hints(app) } else { Vec::new() },
        |frame, rect| {
            render_project_panel(frame, app, rect);
            Vec::new()
        },
    );
    hits.hints.extend(details_chips);

    let (_, preview_chips) = render_pane(
        frame,
        app,
        right[1],
        app.focus == Focus::Preview,
        if tall { preview_hints(app) } else { Vec::new() },
        |frame, rect| {
            render_dashboard_preview(frame, app, rect);
            Vec::new()
        },
    );
    hits.hints.extend(preview_chips);
    hits
}

/// Render a bordered pane, reserving the last row for hint chips when the pane
/// is active and tall enough. Inactive panes render no chips and keep the row
/// for their body. Returns the inner content hits and the chips.
fn render_pane<F>(
    frame: &mut Frame,
    app: &App,
    area: Rect,
    active: bool,
    hints: Vec<Hint<'static>>,
    body: F,
) -> (Vec<RowHit>, Vec<hegn_tui_app::app::FooterHit>)
where
    F: FnOnce(&mut Frame, Rect) -> Vec<RowHit>,
{
    if area.height == 0 {
        return (Vec::new(), Vec::new());
    }
    let hints = if active { hints } else { Vec::new() };
    let hint_rows = u16::from(!hints.is_empty() && area.height >= MIN_HINT_HEIGHT);
    let content = Rect {
        height: area.height.saturating_sub(hint_rows),
        ..area
    };
    let rows = body(frame, content);
    let mut chips = Vec::new();
    if hint_rows == 1 {
        let chip_area = Rect {
            y: area.y + area.height - 1,
            x: area.x + 1,
            width: area.width.saturating_sub(2),
            height: 1,
        };
        chips = hint_bar(frame, chip_area, &hints, app.hovered);
    }
    (rows, chips)
}

fn render_vm_list(frame: &mut Frame, app: &App, area: Rect) -> Vec<RowHit> {
    let active = app.focus == Focus::Vms;
    let block = tab_block(format!(" vms ({}) ", app.vms.len()), 2, active);
    let inner = block.inner(area);
    frame.render_widget(block, area);
    if app.vms.is_empty() {
        frame.render_widget(
            Paragraph::new(Line::from(Span::styled(
                " no VMs",
                Style::default().fg(MUTED),
            ))),
            inner,
        );
        return Vec::new();
    }

    let mut lines = Vec::new();
    let mut hits = Vec::new();
    let offset = app
        .dashboard_vm_selected
        .saturating_sub(inner.height.saturating_sub(1) as usize);
    for (row, (index, vm)) in app.vms.iter().enumerate().skip(offset).enumerate() {
        if row as u16 >= inner.height {
            break;
        }
        let selected = index == app.dashboard_vm_selected && active;
        let style = if selected {
            Style::default()
                .fg(ON_ACCENT)
                .bg(ACCENT)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(TEXT)
        };
        let state_color = if vm.state == "running" { GREEN } else { YELLOW };
        let update_badge = app.update_badge(&vm.name);
        let mut spans = vec![
            Span::styled(" ⬢ ", style),
            Span::styled(vm.name.clone(), style),
            Span::styled(
                format!("  {:<8}", vm.state),
                if selected {
                    style
                } else {
                    Style::default().fg(state_color)
                },
            ),
            Span::styled(
                format!(" {} proj", vm.members),
                if selected {
                    style
                } else {
                    Style::default().fg(MUTED)
                },
            ),
        ];
        if let Some(badge) = update_badge {
            let badge_color = if badge == "↻" { GREEN } else { YELLOW };
            spans.push(Span::styled(
                format!("  {badge}"),
                if selected {
                    style
                } else {
                    Style::default()
                        .fg(badge_color)
                        .add_modifier(Modifier::BOLD)
                },
            ));
        }
        lines.push(Line::from(spans));
        hits.push(RowHit {
            rect: Rect {
                x: inner.x,
                y: inner.y + row as u16,
                width: inner.width,
                height: 1,
            },
            index,
        });
    }
    frame.render_widget(Paragraph::new(Text::from(lines)), inner);
    hits
}

pub(crate) fn render_dashboard_preview(frame: &mut Frame, app: &App, area: Rect) {
    let block = tab_block(" preview ".to_string(), 4, app.focus == Focus::Preview);
    let inner = block.inner(area);
    frame.render_widget(block, area);
    let Some(project) = app.selected_project() else {
        frame.render_widget(
            Paragraph::new(Line::from(Span::styled(
                " No project selected.",
                Style::default().fg(TEXT),
            ))),
            inner,
        );
        return;
    };

    let vm_name = app.project_vm_name(&project.path);
    let mut lines = Vec::new();
    if let Some(vm) = vm_name {
        let summary = app.project_vm(&project.path);
        let newest = app
            .newest_snapshot_for_vm(vm)
            .map(|snapshot| {
                format!(
                    "{} · {}",
                    snapshot.created_at.format("%Y-%m-%d %H:%M"),
                    snapshot.size_label()
                )
            })
            .unwrap_or_else(|| "none".into());
        let guest = app
            .project_guest_path(&project.path)
            .unwrap_or_else(|| "not exported".into());
        let state = summary
            .map(|summary| summary.state.as_str())
            .unwrap_or("stopped");
        lines.push(Line::from(vec![
            Span::styled(" vm        ", Style::default().fg(MUTED)),
            Span::styled(
                format!("⬢ {vm}"),
                Style::default().fg(ACCENT).add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                format!("  {state}"),
                Style::default().fg(if state == "running" { GREEN } else { YELLOW }),
            ),
        ]));
        lines.push(Line::from(vec![
            Span::styled(" snapshot  ", Style::default().fg(MUTED)),
            Span::styled(newest, Style::default().fg(TEXT)),
        ]));
        lines.push(Line::from(vec![
            Span::styled(" guest     ", Style::default().fg(MUTED)),
            Span::styled(guest, Style::default().fg(TEXT)),
        ]));
    } else {
        lines.push(Line::from(vec![
            Span::styled(" vm        ", Style::default().fg(MUTED)),
            Span::styled("unassigned", Style::default().fg(YELLOW)),
        ]));
        lines.push(Line::from(vec![
            Span::styled(" last open ", Style::default().fg(MUTED)),
            Span::styled(
                project
                    .last_opened
                    .map(|time| time.format("%Y-%m-%d %H:%M UTC").to_string())
                    .unwrap_or_else(|| "never".into()),
                Style::default().fg(TEXT),
            ),
        ]));
    }
    frame.render_widget(Paragraph::new(Text::from(lines)), inner);
}

#[cfg(test)]
mod tests {
    use crate::test_support::*;
    use hegn_tui_app::app::{ActionId, App, Focus};

    #[test]
    fn dashboard_renders_four_panes_with_vm_list() {
        let (_dir, app) = app();
        let (text, hits) = render(&app);
        for needle in ["projects (1)", "vms (0)", "details", "preview", "demo"] {
            assert!(text.contains(needle), "missing {needle} in:\n{text}");
        }
        assert_eq!(hits.projects.len(), 1);
        assert!(!hits.hints.is_empty(), "panes carry hint chips");
    }

    fn vm_summary(app: &App) -> hegn_vm::registry::VmSummary {
        hegn_vm::registry::VmSummary {
            name: "rust".into(),
            harness: hegn_config::Harness::Opencode,
            primary: Some("demo".into()),
            members: 1,
            project: app.config.projects_root.join("demo"),
            workspace: app.config.projects_root.join("demo"),
            created_at: chrono::Utc::now(),
            state: "running".into(),
            vm_pid: None,
            serial_log: None,
            config_path: app.config.vms_dir.join("rust/vm.toml"),
            vcpus: 4,
            memory_mib: 4096,
            error: None,
        }
    }

    #[test]
    fn dashboard_vm_rows_are_clickable() {
        let (_dir, mut app) = app();
        app.vms = vec![vm_summary(&app)];
        app.focus = Focus::Vms;
        let (text, hits) = render(&app);
        assert!(text.contains("vms (1)"), "{text}");
        assert!(text.contains("⬢ rust"), "{text}");
        assert_eq!(hits.vms.len(), 1);
    }

    #[test]
    fn dashboard_vm_rows_show_update_badges() {
        use hegn_agent::update::{PackageSummary, UpdateEntries, UpdateState};

        let (_dir, mut app) = app();
        app.vms = vec![vm_summary(&app)];
        app.focus = Focus::Vms;
        let (text, _) = render(&app);
        assert!(!text.contains('↑'), "{text}");
        assert!(!text.contains('↻'), "{text}");

        app.update_states.insert(
            "rust".into(),
            UpdateState {
                entries: UpdateEntries {
                    packages: PackageSummary {
                        security: 1,
                        regular: 2,
                        names: Vec::new(),
                    },
                    ..UpdateEntries::default()
                },
                checked_at: Some(chrono::Utc::now()),
                ..UpdateState::default()
            },
        );
        let (text, _) = render(&app);
        assert!(text.contains("↑3"), "{text}");

        app.update_busy.insert("rust".into());
        let (text, _) = render(&app);
        assert!(text.contains('↻'), "{text}");
        assert!(!text.contains("↑3"), "an in-flight apply wins the badge");
    }

    #[test]
    fn dashboard_filter_hint_starts_the_search() {
        let (_dir, mut app) = app();
        let hint = super::project_hints(&app)
            .into_iter()
            .find(|hint| hint.key == "/")
            .expect("filter hint");
        assert_eq!(hint.action, hegn_tui_app::app::ActionId::Filter);
        app.handle_action(hint.action);
        assert!(app.searching, "the filter chip must focus the search");
    }

    #[test]
    fn dashboard_filter_field_is_clickable() {
        let (_dir, mut app) = app();
        app.focus = Focus::Vms;
        let (_, hits) = render(&app);
        let field = hits
            .hints
            .iter()
            .find(|hit| hit.action == hegn_tui_app::app::ActionId::Filter)
            .copied()
            .expect("the filter field is clickable");
        app.footer_hits = hits.hints;
        app.handle_mouse(crossterm::event::MouseEvent {
            kind: crossterm::event::MouseEventKind::Down(crossterm::event::MouseButton::Left),
            column: field.rect.x,
            row: field.rect.y,
            modifiers: crossterm::event::KeyModifiers::NONE,
        });
        assert!(app.searching, "clicking the filter line starts the search");
        assert_eq!(app.focus, Focus::Projects, "filtering targets the projects");
    }

    #[test]
    fn dashboard_exposes_file_manager_hints_in_project_and_vm_panes() {
        let (_dir, mut app) = app();
        app.focus = Focus::Projects;
        let project_hints = super::project_hints(&app);
        assert!(
            project_hints.iter().any(|hint| hint.key == "F"
                && hint.label == "files"
                && hint.action == ActionId::OpenFileManager),
            "{project_hints:?}"
        );
        let (text, hits) = render(&app);
        assert!(text.contains("<F> files"), "{text}");
        assert!(
            hits.hints
                .iter()
                .any(|hit| hit.action == ActionId::OpenFileManager)
        );

        app.vms = vec![vm_summary(&app)];
        app.focus = Focus::Vms;
        let vm_hints = super::vm_hints(&app);
        assert!(
            vm_hints
                .iter()
                .any(|hint| hint.key == "F" && hint.action == ActionId::OpenFileManager),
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
    fn dashboard_searching_swaps_project_hints_for_search_hints() {
        let (_dir, mut app) = app();
        app.searching = true;
        let hints = super::project_hints(&app);
        assert_eq!(
            hints
                .iter()
                .map(|hint| (hint.key, hint.action))
                .collect::<Vec<_>>(),
            vec![
                ("Enter", hegn_tui_app::app::ActionId::Open),
                ("Esc", hegn_tui_app::app::ActionId::FilterStop),
            ]
        );
        app.handle_action(hegn_tui_app::app::ActionId::FilterStop);
        assert!(!app.searching, "the stop chip leaves the search");
    }

    #[test]
    fn dashboard_preview_has_no_legacy_hint_line() {
        let (_dir, app) = app();
        let (text, _) = render(&app);
        assert!(!text.contains("Enter opens · v VM screen"), "{text}");
        assert!(!text.contains("press a to pick a VM"), "{text}");
    }

    #[test]
    fn dashboard_only_the_active_pane_renders_hints() {
        let (_dir, mut app) = app();
        app.vms = vec![vm_summary(&app)];
        app.focus = Focus::Projects;
        let (text, hits) = render(&app);
        assert!(text.contains("<c> new"), "missing project hints:\n{text}");
        assert!(
            !text.contains("<a> assign"),
            "VM hints leaked while Projects is focused:\n{text}"
        );
        assert!(
            !text.contains("<s> attach"),
            "VM hints leaked while Projects is focused:\n{text}"
        );
        assert!(
            !text.contains("<e> editor"),
            "details hints leaked while Projects is focused:\n{text}"
        );
        assert!(
            !hits
                .hints
                .iter()
                .any(|hit| hit.action == ActionId::AssignProject),
            "inactive panes must not register hint hits"
        );

        app.focus = Focus::Vms;
        let (text, hits) = render(&app);
        assert!(text.contains("<a> assign"), "missing VM hints:\n{text}");
        assert!(
            !text.contains("<c> new"),
            "project hints leaked while VMs is focused:\n{text}"
        );
        assert!(
            !text.contains("</> filter"),
            "project hints leaked while VMs is focused:\n{text}"
        );
        assert!(
            hits.hints
                .iter()
                .any(|hit| hit.action == ActionId::AssignProject),
            "the active VM pane carries its hint hits"
        );
    }

    #[test]
    fn dashboard_panes_keep_their_numbers() {
        let (_dir, mut app) = app();
        for (focus, number) in [
            (Focus::Projects, "[1]"),
            (Focus::Vms, "[2]"),
            (Focus::Details, "[3]"),
            (Focus::Preview, "[4]"),
        ] {
            app.focus = focus;
            let (text, _) = render(&app);
            assert!(
                text.contains(number),
                "missing {number} while {focus:?} is focused:\n{text}"
            );
        }
    }
}
