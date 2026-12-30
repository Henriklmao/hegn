//! VM screen `3 Tools`: harness, packages, resources and provisioning state.

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span, Text};
use ratatui::widgets::Paragraph;

use hegn_agent::update::{ApplyOutcome as StoredApplyOutcome, BaseImageStatus, UpdateState};
use hegn_tui_app::app::{App, Focus};

use super::super::text::truncate;
use super::super::theme::{GREEN, MUTED, TEXT, YELLOW, spinner, tab_block};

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

fn base_image_summary(state: Option<&UpdateState>) -> (String, Color) {
    let Some(base) = state.map(|state| &state.entries.base_image) else {
        return ("unknown".to_string(), MUTED);
    };
    if base.outdated || base.rebuild_recommended || base.status == BaseImageStatus::Outdated {
        ("outdated · rebuild recommended".to_string(), YELLOW)
    } else {
        match base.status {
            BaseImageStatus::Current => ("current".to_string(), GREEN),
            BaseImageStatus::Unknown => ("unknown".to_string(), MUTED),
            BaseImageStatus::Outdated => ("outdated · rebuild recommended".to_string(), YELLOW),
        }
    }
}

pub(crate) fn render_vm_tools(frame: &mut Frame, app: &App, area: Rect, number: usize) {
    let active = app.focus == Focus::Tools;
    let block = tab_block(" tools ".to_string(), number, active);
    let inner = block.inner(area);
    frame.render_widget(block, area);

    let Some(name) = app.vm_open.as_deref() else {
        frame.render_widget(
            Paragraph::new(Line::from(Span::styled(
                "no VM open",
                Style::default().fg(MUTED),
            ))),
            inner,
        );
        return;
    };
    let summary = app.vms.iter().find(|summary| summary.name == name);
    let harness = summary
        .map(|summary| summary.harness)
        .unwrap_or(app.config.harness);
    let harness_label = harness.map(hegn_config::Harness::label).unwrap_or("none");
    let state = summary
        .map(|summary| summary.state.as_str())
        .unwrap_or("stopped");
    let vcpus = summary
        .map(|summary| summary.vcpus)
        .unwrap_or(app.config.vcpus);
    let memory = summary
        .map(|summary| summary.memory_mib)
        .unwrap_or(app.config.memory_mib);
    let configs = app.vm_profiles.get(name).cloned().unwrap_or_default();
    let provisioning = app
        .provision
        .as_ref()
        .map(|progress| progress.stage_label().to_string())
        .unwrap_or_else(|| "idle".to_string());

    let mut lines = vec![
        Line::from(vec![
            Span::styled(" harness  ", Style::default().fg(MUTED)),
            Span::styled(
                harness_label.to_string(),
                Style::default().fg(TEXT).add_modifier(Modifier::BOLD),
            ),
        ]),
        Line::from(vec![
            Span::styled(" state    ", Style::default().fg(MUTED)),
            Span::styled(
                state,
                Style::default().fg(if state == "running" { GREEN } else { YELLOW }),
            ),
        ]),
        Line::from(vec![
            Span::styled(" resources", Style::default().fg(MUTED)),
            Span::styled(
                format!(" {vcpus} vCPU · {memory} MiB"),
                Style::default().fg(TEXT),
            ),
        ]),
        Line::from(vec![
            Span::styled(" configs  ", Style::default().fg(MUTED)),
            Span::styled(
                if configs.is_empty() {
                    "harness preset only".to_string()
                } else {
                    truncate(&configs.join(", "), 42)
                },
                Style::default().fg(TEXT),
            ),
        ]),
        Line::from(vec![
            Span::styled(" preset   ", Style::default().fg(MUTED)),
            Span::styled(provisioning, Style::default().fg(TEXT)),
        ]),
    ];
    let update_state = app.update_state_for(name);
    let (updates, updates_color) = updates_summary(update_state);
    lines.push(Line::from(vec![
        Span::styled(" updates  ", Style::default().fg(MUTED)),
        Span::styled(truncate(&updates, 42), Style::default().fg(updates_color)),
    ]));
    let (base_image, base_color) = base_image_summary(update_state);
    lines.push(Line::from(vec![
        Span::styled(" base image ", Style::default().fg(MUTED)),
        Span::styled(truncate(&base_image, 42), Style::default().fg(base_color)),
    ]));
    if let Some(state) = update_state {
        if let Some(last) = &state.last_apply {
            let result = match last.result {
                StoredApplyOutcome::Ok => "ok",
                StoredApplyOutcome::RolledBack => "rolled back",
                StoredApplyOutcome::Failed => "failed",
            };
            let text = format!("{result} · {}", last.at.format("%Y-%m-%d %H:%M"));
            lines.push(Line::from(vec![
                Span::styled(" applied  ", Style::default().fg(MUTED)),
                Span::styled(truncate(&text, 42), Style::default().fg(TEXT)),
            ]));
        }
        if let Some(reason) = &state.reason {
            lines.push(Line::from(vec![
                Span::styled(" reason   ", Style::default().fg(MUTED)),
                Span::styled(truncate(reason, 42), Style::default().fg(YELLOW)),
            ]));
        }
    }
    if app.update_busy.contains(name) {
        lines.push(Line::from(vec![
            Span::styled(" update   ", Style::default().fg(MUTED)),
            Span::styled(
                format!("{} applying updates…", spinner(app.tick())),
                Style::default().fg(YELLOW).add_modifier(Modifier::BOLD),
            ),
        ]));
    }
    if let Some(summary) = summary
        && let Some(log) = &summary.serial_log
    {
        lines.push(Line::from(vec![
            Span::styled(" serial   ", Style::default().fg(MUTED)),
            Span::styled(
                truncate(&log.display().to_string(), 42),
                Style::default().fg(TEXT),
            ),
        ]));
    }
    frame.render_widget(Paragraph::new(Text::from(lines)), inner);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::*;
    use hegn_agent::update::{BaseImageUpdate, LastApply, PackageSummary, UpdateEntries};
    use hegn_tui_app::app::VmSection;
    use hegn_vm::registry::VmSummary;

    fn app_with_vm(name: &str) -> (tempfile::TempDir, App) {
        let (dir, mut app) = app();
        let path = app.config.projects_root.join("demo");
        std::fs::create_dir_all(&path).unwrap();
        app.vms = vec![VmSummary {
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
    fn tools_render_update_summary_and_base_image_state() {
        let (_dir, mut app) = app_with_vm("rust");
        let (text, _) = render(&app);
        assert!(text.contains("not checked"), "{text}");
        assert!(text.contains("base image"), "{text}");

        app.update_states.insert(
            "rust".into(),
            UpdateState {
                entries: UpdateEntries {
                    packages: PackageSummary {
                        security: 1,
                        regular: 2,
                        names: Vec::new(),
                    },
                    base_image: BaseImageUpdate {
                        status: BaseImageStatus::Current,
                        ..BaseImageUpdate::default()
                    },
                    ..UpdateEntries::default()
                },
                checked_at: Some(chrono::Utc::now()),
                ..UpdateState::default()
            },
        );
        let (text, _) = render(&app);
        assert!(text.contains("↑3 available"), "{text}");
        assert!(text.contains("checked"), "{text}");
        assert!(text.contains("base image current"), "{text}");
    }

    #[test]
    fn tools_render_outdated_base_image_last_apply_reason_and_busy() {
        let (_dir, mut app) = app_with_vm("rust");
        let state = UpdateState {
            entries: UpdateEntries {
                base_image: BaseImageUpdate {
                    status: BaseImageStatus::Outdated,
                    outdated: true,
                    rebuild_recommended: true,
                    note: None,
                },
                ..UpdateEntries::default()
            },
            checked_at: Some(chrono::Utc::now()),
            last_apply: Some(LastApply {
                at: chrono::Utc::now(),
                selection: Vec::new(),
                result: StoredApplyOutcome::RolledBack,
                backup: None,
            }),
            reason: Some("disk full".into()),
            ..UpdateState::default()
        };
        app.update_states.insert("rust".into(), state);
        app.update_busy.insert("rust".into());
        let (text, _) = render(&app);

        assert!(text.contains("up to date"), "{text}");
        assert!(
            text.contains("base image outdated · rebuild recommended"),
            "{text}"
        );
        assert!(text.contains("rolled back"), "{text}");
        assert!(text.contains("disk full"), "{text}");
        assert!(text.contains("applying updates…"), "{text}");
    }
}
