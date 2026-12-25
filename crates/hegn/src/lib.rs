//! hegn — Cloud Hypervisor VM manager for agentic coding workflows.
//!
//! This package is the binary entry point and a thin facade over the workspace
//! crates. The domain modules live in dedicated packages under `crates/`; the
//! facade keeps the historic `hegn::config`, `hegn::session::relay` and
//! `hegn::vm::manager::autosave` paths for `main.rs` and documentation.
//!
//! - [`shared`] — dependency-free helpers for files, processes, paths and text
//! - [`config`] — user configuration, validation and VM config schema
//! - [`project`] — project discovery, metadata, git summaries and lifecycle
//! - [`security`] — `tirith-core` integration and workspace guardrails
//! - [`network`] — host-enforced guarded networking for guests
//! - [`vm`] — Cloud Hypervisor, virtio-fs, images, cloud-init and VM lifecycle
//! - [`agent`] — launch commands, harness profiles and first-boot provisioning
//! - [`session`] — serial transport, relay, logs and persisted session state
//! - [`diagnostics`] — host prerequisite checks and measured resource usage
//! - [`completions`] — shell completion helpers
//! - [`cli`] — non-interactive command surface
//! - [`tui`] — application state, rendering and the terminal event loop

pub mod agent {
    pub use hegn_agent::*;
}

pub mod cli {
    pub use hegn_cli::*;
}

pub mod completions {
    pub use hegn_completions::*;
}

pub mod config {
    pub use hegn_config::*;
    pub use hegn_tui_app::form;
}

pub mod diagnostics {
    pub use hegn_diagnostics::*;
}

pub mod network {
    pub use hegn_network::*;
}

pub mod project {
    pub use hegn_project::*;
}

pub mod security {
    pub use hegn_security::*;
}

pub mod session {
    pub use hegn_project::state;
    pub use hegn_session::*;
    pub use hegn_vm::console;
}

pub mod shared {
    pub use hegn_shared::*;
}

pub mod tui {
    pub use hegn_tui::*;
    pub use hegn_tui_app::app;
    pub use hegn_tui_ui as ui;
}

pub mod vm {
    pub use hegn_cloud_init as cloud_init;
    pub use hegn_config::vm as config;
    pub use hegn_images as images;
    pub use hegn_images::rootfs;
    pub use hegn_vm::*;
}

pub use config::{BackendKind, Config, Harness, NetworkMode, RootfsFormat, SecurityMode};
pub use tui::App;
