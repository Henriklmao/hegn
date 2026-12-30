//! Modular launch integrations for the agent or maintenance command.
//!
//! The embedded project terminal is a scrollback, not a full-screen terminal
//! emulator. Agent TUIs therefore work best in a real terminal: hegn can hand
//! the serial console to `tmux`, `herdr`, or the current terminal, or keep the
//! command inside the embedded TUI terminal.
//!
//! The guest command itself is always executed inside the VM. Host-side
//! integrations only decide where the serial console is displayed; they never
//! run an agent on the host.
//!
//! Adding an integration means adding an [`Integration`] variant, mapping it to
//! a [`LaunchAction`] in [`action`], and executing that action in the TUI/CLI.
//! The command, configuration and validation stay shared.

mod command;
mod herdr_agent;
mod integration;

pub use command::{LaunchSpec, resolve};
pub use hegn_config::launch::{
    HARNESS, Integration, LaunchCommand, LaunchConfig, SHELL, safe_selector,
};
pub use herdr_agent::{herdr_agent_for_command, herdr_agent_for_harness, is_known_herdr_agent};
pub use integration::{
    LaunchAction, action, attach_shell_command, herdr_available, spawn_herdr_tab, tab_label,
};
