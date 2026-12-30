//! Transient toast and progress notifications anchored to the screen corner.

use std::time::Duration;

use ratatui::Frame;
use ratatui::layout::{Alignment, Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, Paragraph};
use unicode_width::UnicodeWidthStr;

use hegn_images::DownloadProgress;
use hegn_tui_app::app::{App, ToastLevel, WaitIndicator};

use super::text::{truncate, wrap_text};
use super::theme::{ACCENT, GREEN, ON_ACCENT, RED, YELLOW, spinner};
use super::widgets::render_progress_bar;

pub(crate) fn render_toast(frame: &mut Frame, app: &App, area: Rect) {
    let toast = render_toast_notification(frame, app, area);
    let mut bottom = toast.map_or(area.y + area.height, |rect| rect.y);
    for wait in app.wait_indicators() {
        let Some(rect) = render_wait_progress(frame, &wait, app.tick(), area, bottom) else {
            break;
        };
        bottom = rect.y;
    }
    if let Some(progress) = &app.provision
        && let Some(rect) = render_provision_progress(frame, progress, app.tick(), area, bottom)
    {
        bottom = rect.y;
    }
    if let Some(progress) = &app.download {
        render_download_progress(frame, progress, app.tick(), area, bottom);
    }
}

/// Shared bottom-right progress notification box: title + bar.
#[allow(clippy::too_many_arguments)]
fn render_corner_progress_box(
    frame: &mut Frame,
    area: Rect,
    bottom: u16,
    min_width: u16,
    color: Color,
    label: &str,
    fraction: Option<f64>,
    tick: u64,
) -> Option<Rect> {
    let height = 4;
    if bottom < area.y + height || area.width < min_width {
        return None;
    }
    let width = (label.width() as u16 + 4)
        .min(area.width.saturating_sub(4))
        .max(min_width);
    let rect = Rect {
        x: area.x + area.width.saturating_sub(width + 2),
        y: bottom - height,
        width,
        height,
    };
    frame.render_widget(Clear, rect);
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(color))
        .style(Style::default());
    let inner = block.inner(rect);
    frame.render_widget(block, rect);
    if inner.width == 0 || inner.height == 0 {
        return Some(rect);
    }
    let rows = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Length(1), Constraint::Length(1)])
        .split(inner);
    frame.render_widget(
        Paragraph::new(Line::from(Span::styled(
            truncate(label, inner.width as usize),
            Style::default().fg(color).add_modifier(Modifier::BOLD),
        )))
        .alignment(Alignment::Center),
        rows[0],
    );
    render_progress_bar(frame, rows[1], fraction, tick);
    Some(rect)
}

fn format_wait_elapsed(elapsed: Duration) -> String {
    let secs = elapsed.as_secs();
    if secs >= 60 {
        format!(" · {}m {:02}s", secs / 60, secs % 60)
    } else if secs >= 1 {
        format!(" · {secs}s")
    } else {
        String::new()
    }
}

/// Bottom-right spinner and sliding progress bar for an active wait operation.
pub(crate) fn render_wait_progress(
    frame: &mut Frame,
    wait: &WaitIndicator,
    tick: u64,
    area: Rect,
    bottom: u16,
) -> Option<Rect> {
    let elapsed = wait
        .started
        .map(|started| format_wait_elapsed(started.elapsed()))
        .unwrap_or_default();
    let label = format!(" {} {}{} ", spinner(tick), wait.label, elapsed);
    if let Some(rect) =
        render_corner_progress_box(frame, area, bottom, 24, YELLOW, &label, None, tick)
    {
        return Some(rect);
    }
    // Compact single-line fallback when vertical room above a toast is tight.
    if bottom <= area.y || area.width < 20 {
        return None;
    }
    let width = (label.width() as u16)
        .min(area.width.saturating_sub(4))
        .max(16);
    let rect = Rect {
        x: area.x + area.width.saturating_sub(width + 2),
        y: bottom - 1,
        width,
        height: 1,
    };
    frame.render_widget(Clear, rect);
    frame.render_widget(
        Paragraph::new(Line::from(Span::styled(
            truncate(&label, rect.width as usize),
            Style::default()
                .fg(ON_ACCENT)
                .bg(YELLOW)
                .add_modifier(Modifier::BOLD),
        ))),
        rect,
    );
    Some(rect)
}

/// Progress notification for the first boot's package installation.
pub(crate) fn render_provision_progress(
    frame: &mut Frame,
    progress: &hegn_agent::provision::ProvisionProgress,
    tick: u64,
    area: Rect,
    bottom: u16,
) -> Option<Rect> {
    let label = format!(
        " setting up {} · {} · {} ",
        progress.harness_label(),
        progress.stage_label(),
        progress.eta_label()
    );
    render_corner_progress_box(
        frame,
        area,
        bottom,
        28,
        GREEN,
        &label,
        Some(progress.fraction()),
        tick,
    )
}

/// Draw the transient toast, returning its rectangle so a download
/// notification can stack above it.
pub(crate) fn render_toast_notification(frame: &mut Frame, app: &App, area: Rect) -> Option<Rect> {
    let toast = app.toast.as_ref()?;
    let color = match toast.level {
        ToastLevel::Info => GREEN,
        ToastLevel::Warn => YELLOW,
        ToastLevel::Error => RED,
    };
    if area.width < 4 || area.height < 3 {
        return None;
    }
    let max_width = area.width.saturating_sub(4).max(20);
    let width = (toast.text.width() as u16 + 4).min(max_width);
    let inner_width = width.saturating_sub(2) as usize;
    let wrapped = wrap_text(&toast.text, inner_width);
    let height = (wrapped.len() as u16 + 2).min(area.height);
    let rect = Rect {
        x: area.x + area.width.saturating_sub(width + 2),
        y: area.y + area.height.saturating_sub(height),
        width,
        height,
    };
    let style = Style::default()
        .fg(ON_ACCENT)
        .bg(color)
        .add_modifier(Modifier::BOLD);
    let lines: Vec<Line> = wrapped
        .into_iter()
        .map(|line| Line::from(Span::styled(line, style)))
        .collect();
    frame.render_widget(Clear, rect);
    frame.render_widget(
        Paragraph::new(lines).alignment(Alignment::Center).block(
            Block::default()
                .borders(Borders::ALL)
                .border_style(Style::default().fg(color))
                .style(Style::default()),
        ),
        rect,
    );
    Some(rect)
}

/// Bottom-right notification for an in-flight VM image download: the asset
/// name, its completion and a bar that fills as bytes arrive.
pub(crate) fn render_download_progress(
    frame: &mut Frame,
    progress: &DownloadProgress,
    tick: u64,
    area: Rect,
    bottom: u16,
) {
    let fraction = progress.fraction();
    let detail = match fraction {
        Some(fraction) => format!("{}%", (fraction * 100.0).floor() as u16),
        None => format!("{} MiB", progress.received / (1024 * 1024)),
    };
    let label = format!(" downloading {} · {detail} ", progress.asset);
    render_corner_progress_box(frame, area, bottom, 24, ACCENT, &label, fraction, tick);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::*;

    #[test]
    fn long_error_toasts_wrap_instead_of_truncating() {
        let (_dir, mut app) = app();
        app.toast(
            "SSH attach to main failed: VM 'main': host key verification failed for 10.214.0.2. \
             Delete /home/henrik/.local/share/hegn/vms/main/ssh/known_hosts or run \
             'hegn vm apply main' and restart the VM. recovery-hint",
            ToastLevel::Error,
        );
        let (text, _) = render(&app);
        assert!(text.contains("SSH attach to main failed"), "{text}");
        assert!(text.contains("known_hosts"), "{text}");
        assert!(
            text.contains("recovery-hint"),
            "the end of a long error must stay visible:\n{text}"
        );
    }

    #[test]
    fn image_download_shows_a_progress_notification() {
        let (_dir, mut app) = app();
        app.set_download_progress(DownloadProgress {
            asset: "rootfs",
            received: 512 * 1024 * 1024,
            total: Some(1024 * 1024 * 1024),
        });
        let (text, _) = render(&app);
        let rows: Vec<&str> = text.lines().collect();
        let label = rows
            .iter()
            .position(|row| row.contains("downloading rootfs"))
            .expect("the notification names the asset");
        assert!(rows[label].contains("50%"), "{text}");
        assert!(
            label > rows.len() / 2,
            "the notification is anchored at the bottom:\n{text}"
        );
        assert!(
            rows[label + 1].contains('█'),
            "the bar fills proportionally:\n{text}"
        );
        assert!(
            rows[label + 1].contains('░'),
            "the unfilled track stays visible:\n{text}"
        );
    }

    #[test]
    fn provisioning_progress_names_the_harness_and_stage() {
        let (_dir, mut app) = app();
        let plan =
            hegn_agent::provision::ProvisionPlan::new(Some(hegn_config::Harness::Opencode), &[])
                .unwrap();
        let mut progress = hegn_agent::provision::ProvisionProgress::new(&plan);
        progress.advance(hegn_agent::provision::Stage::Packages);
        app.set_provision_progress(progress);
        let (text, _) = render(&app);
        assert!(text.contains("setting up OpenCode"), "{text}");
        assert!(text.contains("installing system packages"), "{text}");
        assert!(text.contains("left"), "{text}");
        assert!(text.contains('█') && text.contains('░'), "{text}");
    }

    #[test]
    fn image_download_progress_clears_when_the_worker_reports_back() {
        let (_dir, mut app) = app();
        app.set_download_progress(DownloadProgress {
            asset: "kernel",
            received: 1024,
            total: None,
        });
        app.clear_download_progress();
        let (text, _) = render(&app);
        assert!(!text.contains("downloading kernel"), "{text}");
    }

    #[test]
    fn ssh_attach_shows_spinner_and_loading_bar_in_bottom_right() {
        let (_dir, mut app) = app();
        let path = app.config.projects_root.join("demo");
        std::fs::create_dir_all(&path).unwrap();
        app.projects[0].path = path.clone();
        app.vms = vec![hegn_vm::registry::VmSummary {
            name: "rust".into(),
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
            config_path: app.config.vms_dir.join("rust/vm.toml"),
            vcpus: 2,
            memory_mib: 2048,
            error: None,
        }];
        assign_project(&mut app, "demo", "rust");

        let effects = app.open_selected();
        let request = match effects.as_slice() {
            [hegn_tui_app::app::Effect::AttachSsh { request, .. }] => *request,
            other => panic!("expected AttachSsh, got {other:?}"),
        };

        let (text, _) = render(&app);
        let rows: Vec<&str> = text.lines().collect();
        let label_row = rows
            .iter()
            .position(|row| row.contains("preparing SSH attach to rust"))
            .expect("SSH attach indicator is rendered");
        assert!(
            rows[label_row].contains(spinner(app.tick())),
            "spinner is rendered:\n{text}"
        );
        assert!(
            label_row > rows.len() / 2,
            "anchored in the bottom half:\n{text}"
        );
        let col = rows[label_row]
            .find("preparing SSH attach to rust")
            .expect("label column");
        assert!(col > 40, "anchored on the right side:\n{text}");
        assert!(
            rows[label_row + 1].contains('█') && rows[label_row + 1].contains('░'),
            "loading bar is rendered below the label:\n{text}"
        );

        assert!(app.handle_ssh_ready(request, "rust".into(), None));
        let (text, _) = render(&app);
        assert!(!text.contains("preparing SSH attach to rust"), "{text}");
    }

    #[test]
    fn vm_start_and_busy_jobs_render_loading_bars_and_clear() {
        let (_dir, mut app) = app();
        app.vm.state = hegn_tui_app::app::VmUiState::Starting;
        app.vm.starting_label = Some("starting VM rust".into());
        let job = app.start_busy("restoring snap-1");

        let (text, _) = render(&app);
        assert!(text.contains("starting VM rust"), "{text}");
        assert!(text.contains("restoring snap-1"), "{text}");
        assert!(text.contains('█') && text.contains('░'), "{text}");

        app.finish_busy(job);
        app.fail_start("cancelled");
        app.modal = None;
        app.toast = None;
        let (text, _) = render(&app);
        assert!(!text.contains("starting VM rust"), "{text}");
        assert!(!text.contains("restoring snap-1"), "{text}");
    }

    #[test]
    fn compact_spinner_renders_when_vertical_room_is_tight() {
        let (_dir, mut app) = app();
        app.toast("line 1\nline 2\nline 3\nline 4", ToastLevel::Warn);
        let _job = app.start_busy("stopping VM rust");
        let (text, _) = render_sized(&app, 80, 11);
        assert!(text.contains("stopping VM rust"), "{text}");
        assert!(text.contains(spinner(app.tick())), "{text}");
    }
}
