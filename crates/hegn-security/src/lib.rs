//! `tirith-core` integration and hegn-specific workspace guardrails.
//!
//! Commands typed in the terminal view are assembled into a line, inspected
//! here *before* they are written to the guest serial port, and either allowed,
//! shown as a warning, or blocked. The TUI can then offer a one-key git
//! checkpoint.
//!
//! - [`severity`] — UI-facing severity levels
//! - [`engine`] — command inspection and the resulting decisions
//! - [`risk`] — hegn's own destructive-workspace guardrails
//! - [`shell`] — quote-aware splitting into commands and nested payloads
//! - [`workspace`] — guest workspace roots for multi-project VMs

mod engine;
mod risk;
mod severity;
mod shell;
mod workspace;

pub use engine::{Decision, Finding, Inspection, SecurityEngine};
pub use hegn_config::DEFAULT_GUEST_PROJECTS_BASE;
pub use risk::{WorkspaceRisk, detect_workspace_risk_with_policy};
pub use severity::Severity;
pub use shell::{ShellScan, scan as scan_shell, words as shell_words};
pub use workspace::{GuestWorkspacePolicy, GuestWorkspacePolicyError};
