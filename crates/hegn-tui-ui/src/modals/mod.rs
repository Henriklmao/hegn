//! Modal renderer dispatch. Each modal lives in its own module; this file only
//! routes to it and assembles the shared [`ModalHits`].

use ratatui::Frame;
use ratatui::layout::Rect;

use hegn_tui_app::app::{ActionId, App, Modal};

use super::ModalHits;
use super::theme::{RED, YELLOW};
use super::widgets::Hint;

mod add_project;
mod assign;
mod config;
mod create_vm;
mod delete;
mod doctor;
mod fork;
mod help;
mod message;
mod palette;
mod quit;
mod security;
mod shell_dotfile;
mod updates;

pub(crate) fn render_modal(frame: &mut Frame, app: &App, modal: &Modal, area: Rect) -> ModalHits {
    match modal {
        Modal::Palette(state) => palette::render_palette(frame, app, state, area),
        Modal::Config(form) => config::render_config_form(frame, app, form, area),
        Modal::Help(help) => help::render_help(frame, app, help, area),
        Modal::Doctor(modal) => {
            let (footer, scroll) = doctor::render_doctor(frame, app, modal, area);
            ModalHits {
                footer,
                scroll,
                ..ModalHits::default()
            }
        }
        Modal::Security(prompt) => {
            let (footer, scroll) = security::render_security(frame, app, prompt, area);
            ModalHits {
                footer,
                scroll,
                ..ModalHits::default()
            }
        }
        Modal::Error {
            title,
            message,
            scroll,
        } => {
            let (footer, scroll) = message::render_message(
                frame,
                app,
                area,
                60,
                30,
                1,
                title,
                message,
                RED,
                *scroll,
                &[Hint::new("Esc", "Close", ActionId::Close, "hegn --help")],
            );
            ModalHits {
                footer,
                scroll,
                ..ModalHits::default()
            }
        }
        Modal::Quit(prompt) => quit::render_quit(frame, app, prompt, area),
        Modal::Confirm(prompt) => {
            let body = format!("{}\n\nConfirm: {}", prompt.message, prompt.confirm_label);
            let (footer, scroll) = message::render_message(
                frame,
                app,
                area,
                64,
                34,
                1,
                &prompt.title,
                &body,
                YELLOW,
                prompt.scroll,
                &[
                    Hint::new("y", "Confirm", ActionId::Confirm, "hegn --help"),
                    Hint::new("n", "Cancel", ActionId::Cancel, "hegn --help"),
                ],
            );
            ModalHits {
                footer,
                scroll,
                ..ModalHits::default()
            }
        }
        Modal::AddProject(form) => add_project::render_add_project(frame, app, form, area),
        Modal::CloneReport(modal) => add_project::render_clone_report(frame, app, modal, area),
        Modal::CreateVm(form) => create_vm::render_create_vm_form(frame, app, form, area),
        Modal::AssignProject(form) => assign::render_assign_project(frame, app, form, area),
        Modal::DetachProject(modal) => assign::render_detach_project(frame, app, modal, area),
        Modal::ForkWorkspace(form) => fork::render_fork_workspace(frame, app, form, area),
        Modal::DeleteVm(modal) => delete::render_delete_vm(frame, app, modal, area),
        Modal::DeleteProject(modal) => delete::render_delete_project(frame, app, modal, area),
        Modal::ProjectConfig(form) => config::render_project_config(frame, app, form, area),
        Modal::Updates(state) => updates::render_updates(frame, app, state, area),
        Modal::ShellDotfile(modal) => shell_dotfile::render_shell_dotfile(frame, app, modal, area),
    }
}

#[cfg(test)]
mod tests {
    use crate::test_support::*;
    use hegn_security::SecurityEngine;
    use hegn_tui_app::app::{ActionId, Modal, SecurityPrompt};
    use std::path::PathBuf;

    #[test]
    fn modal_keybinding_hints_are_clickable() {
        let (_dir, mut app) = app();
        app.modal = Some(Modal::Confirm(hegn_tui_app::app::ConfirmPrompt {
            title: "Delete snapshot".into(),
            message: "Delete 'demo'?".into(),
            confirm_label: "Delete".into(),
            action: hegn_tui_app::app::ConfirmAction::DeleteSnapshot("demo".into()),
            scroll: 0,
        }));
        let (text, hits) = render(&app);
        assert!(text.contains("<y> Confirm"), "{text}");
        assert!(text.contains("<n> Cancel"), "{text}");
        assert!(
            hits.footer
                .iter()
                .any(|hit| hit.action == ActionId::Confirm)
        );
        assert!(hits.footer.iter().any(|hit| hit.action == ActionId::Cancel));

        let engine = SecurityEngine::default();
        app.modal = Some(Modal::Security(SecurityPrompt {
            command: "rm -rf /projects/demo".into(),
            project: PathBuf::from("/projects/demo"),
            inspection: engine.inspect("rm -rf /projects/demo", None),
            error: None,
            scroll: 0,
        }));
        let (text, hits) = render(&app);
        assert!(text.contains("<a> allow"), "{text}");
        assert!(text.contains("<d> deny"), "{text}");
        assert!(hits.footer.iter().any(|hit| hit.action == ActionId::Allow));
        assert!(hits.footer.iter().any(|hit| hit.action == ActionId::Deny));
    }
}
