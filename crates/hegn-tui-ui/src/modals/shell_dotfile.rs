//! Shell dotfile confirmation modal shown before attaching a VM.

use ratatui::Frame;
use ratatui::layout::Rect;

use hegn_tui_app::app::{ActionId, App, ShellDotfileModal};

use super::super::ModalHits;
use super::super::theme::YELLOW;
use super::super::widgets::Hint;
use super::message::render_message;

pub(crate) fn render_shell_dotfile(
    frame: &mut Frame,
    app: &App,
    modal: &ShellDotfileModal,
    area: Rect,
) -> ModalHits {
    let change = &modal.change;
    let body = format!(
        "VM:     {}\nSource: {}\nShell:  {}\nTarget: {} ({})\n\n\
         Apply uploads this dotfile over SSH. Skip remembers this version and asks again only after the file changes.",
        modal.vm,
        change.source.display(),
        change.shell.label(),
        change.target,
        change.user.as_str(),
    );
    // Grow to the full height on short terminals so the details stay readable
    // instead of collapsing into a scrollbar; normal terminals get a compact
    // dialog that fits without scrolling.
    let height_pct = if area.height <= 16 { 100 } else { 60 };
    let (footer, scroll) = render_message(
        frame,
        app,
        area,
        74,
        height_pct,
        1,
        "Shell dotfile",
        &body,
        YELLOW,
        modal.scroll,
        &[
            Hint::new("y", "Apply", ActionId::ShellDotfileApply, "hegn shell sync"),
            Hint::new("n", "Skip", ActionId::ShellDotfileSkip, "—"),
        ],
    );
    ModalHits {
        footer,
        scroll,
        ..ModalHits::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::*;
    use hegn_agent::shell_dotfiles::PendingShellDotfile;
    use hegn_config::Shell;
    use hegn_config::vm::SshUser;
    use hegn_tui_app::app::Modal;
    use std::path::PathBuf;

    #[test]
    fn shell_dotfile_modal_shows_details_and_clickable_footer() {
        let (_dir, mut app) = app();
        app.modal = Some(Modal::ShellDotfile(ShellDotfileModal {
            vm: "demo".into(),
            change: PendingShellDotfile {
                shell: Shell::Fish,
                source: PathBuf::from("/host/shell/config.fish"),
                hash: "abc123".into(),
                user: SshUser::Root,
                target: "/root/.config/fish/config.fish".into(),
            },
            scroll: 0,
        }));
        let (text, hits) = render(&app);

        assert!(text.contains("Shell dotfile"), "{text}");
        assert!(text.contains("demo"), "{text}");
        assert!(text.contains("/host/shell/config.fish"), "{text}");
        assert!(text.contains("Fish"), "{text}");
        assert!(text.contains("/root/.config/fish/config.fish"), "{text}");
        assert!(text.contains("root"), "{text}");
        assert!(text.contains("<y> Apply"), "{text}");
        assert!(text.contains("<n> Skip"), "{text}");
        assert!(
            hits.footer
                .iter()
                .any(|hit| hit.action == ActionId::ShellDotfileApply)
        );
        assert!(
            hits.footer
                .iter()
                .any(|hit| hit.action == ActionId::ShellDotfileSkip)
        );
    }
}
