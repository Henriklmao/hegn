//! Health panel: versions, pinned assets, VM age, newest snapshot and apt state.

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Color, Style};
use ratatui::text::{Line, Span, Text};
use ratatui::widgets::Paragraph;

use hegn_agent::update::UpdateState;
use hegn_diagnostics::host_tools::{HostToolsReport, load_cached};
use hegn_tui_app::app::{App, Focus};

use super::super::text::truncate;
use super::super::theme::{GREEN, MUTED, TEXT, YELLOW, tab_block};

fn updates_summary(state: Option<&UpdateState>) -> (String, Color) {
    let Some(state) = state else {
        return ("not checked".to_string(), MUTED);
    };
    if state.checked_at.is_none() && state.fingerprint.is_none() && !state.entries.guest_updates() {
        return ("not checked".to_string(), MUTED);
    }
    let count = state.entries.guest_update_count();
    let base = if count > 0 {
        format!("↑{count} available")
    } else {
        "up to date".to_string()
    };
    let checked = state
        .checked_at
        .map(|at| format!(" · checked {}", at.format("%Y-%m-%d %H:%M")))
        .unwrap_or_default();
    let color = if count > 0 { YELLOW } else { GREEN };
    (format!("{base}{checked}"), color)
}

fn host_tools_summary(report: Option<&HostToolsReport>) -> (String, Color) {
    let Some(report) = report else {
        return ("not checked".to_string(), MUTED);
    };
    let available: Vec<String> = report
        .tools
        .iter()
        .filter_map(|tool| {
            let version = tool.available.as_deref()?;
            Some(format!(
                "{} {} -> {}",
                tool.name,
                tool.installed.as_deref().unwrap_or("?"),
                version
            ))
        })
        .collect();
    if available.is_empty() {
        ("none".to_string(), MUTED)
    } else {
        (available.join(", "), YELLOW)
    }
}

pub(crate) fn render_health(frame: &mut Frame, app: &App, area: Rect, number: usize) {
    let active = app.focus == Focus::Health;
    let block = tab_block(" health ".to_string(), number, active);
    let inner = block.inner(area);
    frame.render_widget(block, area);

    let project = app.active_project();
    let vm = app.active_vm_summary();
    let mut lines = Vec::new();
    lines.push(Line::from(vec![
        Span::styled(" hegn      ", Style::default().fg(MUTED)),
        Span::styled(env!("CARGO_PKG_VERSION"), Style::default().fg(TEXT)),
    ]));
    lines.push(Line::from(vec![
        Span::styled(" images    ", Style::default().fg(MUTED)),
        Span::styled(
            if app.assets_ready {
                "pinned · ready"
            } else {
                "missing · run doctor"
            },
            Style::default().fg(if app.assets_ready { GREEN } else { YELLOW }),
        ),
    ]));
    let age = vm
        .map(|vm| {
            let created = vm.created_at.format("%Y-%m-%d").to_string();
            if vm.state == "running" {
                format!("{created} · running")
            } else {
                created
            }
        })
        .or_else(|| {
            project.and_then(|project| {
                project
                    .last_opened
                    .map(|t| t.format("%Y-%m-%d").to_string())
            })
        })
        .unwrap_or_else(|| "—".into());
    lines.push(Line::from(vec![
        Span::styled(" age       ", Style::default().fg(MUTED)),
        Span::styled(age, Style::default().fg(TEXT)),
    ]));
    let backup = vm
        .and_then(|vm| app.newest_snapshot_for_vm(&vm.name))
        .map(|snapshot| {
            format!(
                "{} · {}",
                snapshot.created_at.format("%Y-%m-%d %H:%M"),
                snapshot.size_label()
            )
        })
        .unwrap_or_else(|| "none".into());
    lines.push(Line::from(vec![
        Span::styled(" snapshot  ", Style::default().fg(MUTED)),
        Span::styled(backup, Style::default().fg(TEXT)),
    ]));
    let apt = app
        .health
        .as_ref()
        .map(|health| health.label())
        .unwrap_or_else(|| "not checked".into());
    lines.push(Line::from(vec![
        Span::styled(" apt       ", Style::default().fg(MUTED)),
        Span::styled(apt, Style::default().fg(TEXT)),
    ]));
    if let Some(vm) = vm
        && app.apply_pending(&vm.name)
    {
        lines.push(Line::from(vec![
            Span::styled(" apply     ", Style::default().fg(MUTED)),
            Span::styled(
                format!("required · hegn vm apply {}", vm.name),
                Style::default().fg(YELLOW),
            ),
        ]));
    }
    let update_vm = vm
        .map(|vm| vm.name.clone())
        .or_else(|| app.active_vm_name());
    let (updates, updates_color) = updates_summary(
        update_vm
            .as_deref()
            .and_then(|name| app.update_state_for(name)),
    );
    lines.push(Line::from(vec![
        Span::styled(" updates  ", Style::default().fg(MUTED)),
        Span::styled(truncate(&updates, 42), Style::default().fg(updates_color)),
    ]));
    let host_report = load_cached(&app.config);
    let (host_tools, host_color) = host_tools_summary(host_report.as_ref());
    lines.push(Line::from(vec![
        Span::styled(" host tools ", Style::default().fg(MUTED)),
        Span::styled(truncate(&host_tools, 42), Style::default().fg(host_color)),
    ]));
    if app.screen == hegn_tui_app::app::Screen::Project {
        let template = app
            .project_meta
            .template
            .clone()
            .unwrap_or_else(|| "—".into());
        lines.push(Line::from(vec![
            Span::styled(" template  ", Style::default().fg(MUTED)),
            Span::styled(template, Style::default().fg(TEXT)),
        ]));
    }
    frame.render_widget(Paragraph::new(Text::from(lines)), inner);
}

#[cfg(test)]
mod tests {
    use crate::test_support::*;
    use hegn_tui_app::app::{App, VmSection};

    fn app_with_vm(name: &str) -> (tempfile::TempDir, App) {
        let (dir, mut app) = app();
        let path = app.config.projects_root.join("demo");
        std::fs::create_dir_all(&path).unwrap();
        app.vms = vec![hegn_vm::registry::VmSummary {
            name: name.into(),
            harness: None,
            shell: hegn_config::Shell::Bash,
            primary: Some("demo".into()),
            members: 1,
            project: path.clone(),
            workspace: path,
            created_at: chrono::Utc::now(),
            state: "running".into(),
            vm_pid: None,
            serial_log: None,
            config_path: app.config.vms_dir.join(name).join("vm.toml"),
            vcpus: 2,
            memory_mib: 2048,
            error: None,
        }];
        app.open_vm_screen(name.into());
        assert_eq!(app.vm_section(), VmSection::Projects);
        (dir, app)
    }

    #[test]
    fn health_shows_a_pending_apply_only_until_the_vm_is_applied() {
        let (_dir, mut app) = app_with_vm("rust");
        app.pending_apply.insert("rust".into());

        let (text, _) = render(&app);
        assert!(text.contains("apply"), "{text}");
        assert!(text.contains("required · hegn vm apply rust"), "{text}");

        app.pending_apply.clear();
        let (text, _) = render(&app);
        assert!(!text.contains("hegn vm apply rust"), "{text}");
    }

    #[test]
    fn health_shows_vm_update_status() {
        use hegn_agent::update::{PackageSummary, UpdateEntries, UpdateState};

        let (_dir, mut app) = app_with_vm("rust");
        app.update_states.insert(
            "rust".into(),
            UpdateState {
                entries: UpdateEntries {
                    packages: PackageSummary {
                        security: 1,
                        regular: 0,
                        names: Vec::new(),
                    },
                    ..UpdateEntries::default()
                },
                checked_at: Some(chrono::Utc::now()),
                ..UpdateState::default()
            },
        );
        let (text, _) = render(&app);
        assert!(text.contains("↑1 available"), "{text}");
    }

    #[test]
    fn health_shows_cached_host_tool_updates_without_failing() {
        use hegn_diagnostics::host_tools::{
            HostToolStatus, HostToolsReport, REPORT_VERSION, save_cache,
        };

        let (_dir, app) = app_with_vm("rust");
        let (text, _) = render(&app);
        assert!(text.contains("host tools not checked"), "{text}");

        let report = HostToolsReport {
            version: REPORT_VERSION,
            checked_at: chrono::Utc::now(),
            package_manager: None,
            tools: vec![HostToolStatus {
                name: "cloud-hypervisor".into(),
                installed: Some("1.2".into()),
                available: Some("1.3".into()),
                package: Some("cloud-hypervisor".into()),
                manager: None,
            }],
        };
        save_cache(&app.config, &report).unwrap();
        let (text, _) = render(&app);
        assert!(text.contains("cloud-hypervisor 1.2 -> 1.3"), "{text}");

        let up_to_date = HostToolsReport {
            version: REPORT_VERSION,
            checked_at: chrono::Utc::now(),
            package_manager: None,
            tools: vec![HostToolStatus {
                name: "cloud-hypervisor".into(),
                installed: Some("1.3".into()),
                available: None,
                package: None,
                manager: None,
            }],
        };
        save_cache(&app.config, &up_to_date).unwrap();
        let (text, _) = render(&app);
        assert!(text.contains("host tools none"), "{text}");

        std::fs::write(
            hegn_diagnostics::host_tools::cache_path(&app.config),
            b"{broken",
        )
        .unwrap();
        let (text, _) = render(&app);
        assert!(
            text.contains("not checked"),
            "a corrupt cache is ignored:\n{text}"
        );
    }
}
