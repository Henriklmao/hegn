//! Project discovery, removal, git summaries and fuzzy filtering for the picker.
//!
//! - [`model`] — picker entries, git summaries and per-project metadata
//! - [`discovery`] — scanning the projects root with symlink guardrails
//! - [`git`] — status summaries, checkpoints and session branches
//! - [`filter`] — fuzzy matching for the project picker
//! - [`meta`] — `hegn.toml` reading and validated writing
//! - [`registry`] — the private project-to-VM registry
//! - [`create`] — creating a seeded project directory
//! - [`import`] — importing existing directories as symlinks
//! - [`clone`] — validated `git clone` with a post-clone security scan
//! - [`scan`] — read-only repository security report
//! - [`delete`] — removing projects and their VMs
//! - [`workspace`] — clone and worktree forks of a project

mod assign;
mod clone;
mod create;
mod delete;
mod discovery;
mod filter;
mod git;
mod import;
mod meta;
mod model;
mod registry;
pub mod resolve;
mod scan;
pub mod state;
mod workspace;

pub use assign::{
    AssignOutcome, UnassignOutcome, assign_project, assign_project_detailed, registered_entry,
    unassign_project,
};
pub use clone::{
    CloneOutcome, ClonePlan, derive_name, execute_clone, plan_clone, redact_clone_url,
    validate_clone_url,
};
pub use create::create_project;
pub use delete::{delete_project, delete_registered_project};
pub use discovery::{discover, discover_protected};
pub use filter::{filter_projects, fuzzy_score};
pub use git::{create_checkpoint, create_session_branch, parse_git_status, read_git_summary};
pub use hegn_config::validate::validate_project_name;
pub use import::{expand_tilde, import_project, import_project_for_config};
pub use meta::{PROJECT_META_FILE, deprecated_legacy_keys, read_meta, try_read_meta, write_meta};
pub use model::{GitSummary, Project, ProjectDeleteOutcome, ProjectMeta};
pub use registry::{
    ProjectEntry, ProjectKind, ProjectRegistry, REGISTRY_FILE, validate_recorded_export,
};
pub use scan::{RepoReport, ScanFinding, scan_repo};
pub use workspace::{ForkMode, WorkspaceService, default_worktree_path, is_real_worktree};
