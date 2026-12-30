//! Reusable VM screen: projects, snapshots, tools and health in a 2x2 grid.

use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Layout, Rect};

use crate::RenderHits;
use hegn_tui_app::app::{ActionId, App, VmSection, VmSectionHit};

use super::super::widgets::{Hint, hint_bar};
use super::health::render_health;
use super::snapshots::render_snapshots;
use super::vm_projects::render_vm_projects;
use super::vm_tools::render_vm_tools;

const MIN_HINT_HEIGHT: u16 = 6;

pub(crate) fn hints(section: VmSection) -> Vec<Hint<'static>> {
    match section {
        VmSection::Projects => vec![
            Hint::new("Enter", "open", ActionId::Open, "hegn open <project>"),
            Hint::new(
                "F",
                "files",
                ActionId::OpenFileManager,
                "hegn vm files <vm>",
            ),
            Hint::new(
                "a",
                "assign",
                ActionId::AssignProject,
                "hegn project assign",
            ),
            Hint::new("p", "primary", ActionId::SetPrimary, "hegn vm primary"),
            Hint::new(
                "d",
                "detach",
                ActionId::DetachProject,
                "hegn project unassign",
            ),
            Hint::new("f", "fork", ActionId::ForkWorkspace, "hegn project fork"),
        ],
        VmSection::Snapshots => vec![
            Hint::new(
                "Enter",
                "restore",
                ActionId::Restore,
                "hegn snapshot restore",
            ),
            Hint::new("n", "new", ActionId::NewSnapshot, "hegn snapshot create"),
            Hint::new(
                "d",
                "delete",
                ActionId::DeleteSnapshot,
                "hegn snapshot delete",
            ),
            Hint::new(
                "F",
                "files",
                ActionId::OpenFileManager,
                "hegn vm files <vm>",
            ),
        ],
        VmSection::Tools => vec![
            Hint::new("Enter", "attach", ActionId::Shell, "hegn attach --vm <vm>"),
            Hint::new("s", "attach", ActionId::StartVm, "hegn attach --vm <vm>"),
            Hint::new(
                "F",
                "files",
                ActionId::OpenFileManager,
                "hegn vm files <vm>",
            ),
            Hint::new("A", "apply", ActionId::ApplyVm, "hegn vm apply"),
            Hint::new("S", "stop", ActionId::StopVm, "hegn vm stop"),
            Hint::new(
                "u",
                "updates",
                ActionId::CheckUpdates,
                "hegn update check --vm <vm>",
            ),
            Hint::new(
                "e",
                "vm.toml",
                ActionId::VmConfig,
                "hegn config edit vm <vm>",
            ),
        ],
        VmSection::Health => vec![
            Hint::new("r", "refresh", ActionId::Refresh, "hegn doctor"),
            Hint::new(
                "F",
                "files",
                ActionId::OpenFileManager,
                "hegn vm files <vm>",
            ),
        ],
    }
}

pub(crate) fn render_vm(frame: &mut Frame, app: &App, area: Rect) -> RenderHits {
    let columns = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Percentage(55), Constraint::Percentage(45)])
        .spacing(1)
        .split(area);
    let left = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Percentage(58), Constraint::Percentage(42)])
        .spacing(1)
        .split(columns[0]);
    let right = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Percentage(58), Constraint::Percentage(42)])
        .spacing(1)
        .split(columns[1]);

    let mut hits = RenderHits::default();
    hits.vm_members = pane(
        frame,
        app,
        left[0],
        VmSection::Projects,
        |frame, rect| render_vm_projects(frame, app, rect, 1),
        &mut hits,
    );
    pane(
        frame,
        app,
        left[1],
        VmSection::Tools,
        |frame, rect| {
            render_vm_tools(frame, app, rect, 3);
            Vec::new()
        },
        &mut hits,
    );
    hits.snapshots = pane(
        frame,
        app,
        right[0],
        VmSection::Snapshots,
        |frame, rect| render_snapshots(frame, app, rect, 2),
        &mut hits,
    );
    pane(
        frame,
        app,
        right[1],
        VmSection::Health,
        |frame, rect| {
            render_health(frame, app, rect, 4);
            Vec::new()
        },
        &mut hits,
    );

    hits.vm_sections = vec![
        VmSectionHit {
            rect: left[0],
            section: VmSection::Projects,
        },
        VmSectionHit {
            rect: right[0],
            section: VmSection::Snapshots,
        },
        VmSectionHit {
            rect: left[1],
            section: VmSection::Tools,
        },
        VmSectionHit {
            rect: right[1],
            section: VmSection::Health,
        },
    ];
    hits
}

fn pane<F>(
    frame: &mut Frame,
    app: &App,
    area: Rect,
    section: VmSection,
    body: F,
    hits: &mut RenderHits,
) -> Vec<hegn_tui_app::app::RowHit>
where
    F: FnOnce(&mut Frame, Rect) -> Vec<hegn_tui_app::app::RowHit>,
{
    if area.height == 0 || area.width == 0 {
        return Vec::new();
    }
    let section_hints = if section.focus() == app.focus {
        hints(section)
    } else {
        Vec::new()
    };
    let hint_rows = u16::from(!section_hints.is_empty() && area.height >= MIN_HINT_HEIGHT);
    let content = Rect {
        height: area.height.saturating_sub(hint_rows),
        ..area
    };
    let rows = body(frame, content);
    if hint_rows == 1 {
        let chip_area = Rect {
            y: area.y + area.height - 1,
            x: area.x + 1,
            width: area.width.saturating_sub(2),
            height: 1,
        };
        hits.hints
            .extend(hint_bar(frame, chip_area, &section_hints, app.hovered));
    }
    rows
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::*;
    use hegn_config::Harness;
    use hegn_tui_app::app::{Focus, Screen};
    use hegn_vm::registry::VmSummary;
    use std::path::PathBuf;

    fn summary(app: &App) -> VmSummary {
        VmSummary {
            name: "rust".into(),
            harness: Harness::Opencode,
            primary: Some("parser".into()),
            members: 2,
            project: PathBuf::from("/projects/parser"),
            workspace: PathBuf::from("/projects/parser"),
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
    fn vm_screen_renders_all_four_sections_and_tools() {
        let (_dir, mut app) = app();
        app.vms = vec![summary(&app)];
        app.open_vm_screen("rust".into());
        assert_eq!(app.screen, Screen::Vm);
        app.focus = Focus::Tools;

        let (text, hits) = render(&app);
        for needle in [
            "projects",
            "snapshots",
            "tools",
            "health",
            "OpenCode",
            "4 vCPU",
            "preset",
        ] {
            assert!(text.contains(needle), "missing {needle} in:\n{text}");
        }
        assert_eq!(hits.vm_sections.len(), 4);
        assert!(text.contains("[1]"), "{text}");
        assert!(text.contains("[3]"), "{text}");
        assert!(hits.hints.iter().any(|h| h.action == ActionId::Shell));
    }

    #[test]
    fn tools_hint_chips_are_visible() {
        let (_dir, mut app) = app();
        app.vms = vec![summary(&app)];
        app.open_vm_screen("rust".into());
        app.focus = Focus::Tools;
        let (text, hits) = render(&app);
        assert!(text.contains("<Enter> attach"), "{text}");
        assert!(text.contains("<s> attach"), "{text}");
        assert!(text.contains("<A> apply"), "{text}");
        assert!(hits.hints.iter().any(|h| h.action == ActionId::ApplyVm));
        let tools = hints(VmSection::Tools);
        assert!(
            tools.iter().any(|h| h.key == "u"
                && h.label == "updates"
                && h.action == ActionId::CheckUpdates),
            "the tools hints expose the update check: {tools:?}"
        );
    }

    #[test]
    fn vm_screen_exposes_file_manager_hints() {
        let (_dir, mut app) = app();
        app.vms = vec![summary(&app)];
        app.open_vm_screen("rust".into());
        let (text, hits) = render(&app);
        assert!(text.contains("<F> files"), "{text}");
        assert!(
            hits.hints
                .iter()
                .any(|hint| hint.action == ActionId::OpenFileManager)
        );
        for section in VmSection::ALL {
            let section_hints = hints(section);
            assert!(
                section_hints
                    .iter()
                    .any(|hint| hint.key == "F" && hint.action == ActionId::OpenFileManager),
                "{section:?} misses the file manager hint: {section_hints:?}"
            );
        }
    }

    #[test]
    fn only_the_active_section_renders_hints() {
        let (_dir, mut app) = app();
        app.vms = vec![summary(&app)];
        app.open_vm_screen("rust".into());
        app.focus = Focus::Snapshots;
        let (text, hits) = render(&app);
        assert!(
            text.contains("<Enter> restore"),
            "missing snapshot hints:\n{text}"
        );
        assert!(
            !text.contains("<s> attach"),
            "Tools hints leaked while Snapshots is focused:\n{text}"
        );
        assert!(
            !hits.hints.iter().any(|h| h.action == ActionId::StartVm),
            "inactive sections must not register hint hits"
        );
        assert!(
            hits.hints.iter().any(|h| h.action == ActionId::Restore),
            "the active section carries its hint hits"
        );
    }
}
