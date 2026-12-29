//! Agent-facing configuration: launch commands, harness profiles and
//! first-boot provisioning.
//!
//! - [`launch`] — named agent commands and terminal integrations
//! - [`profile`] — per-harness guest profiles and copy-only skill sync
//! - [`provision`] — first-boot harness preset installers
//! - [`update`] — guest update protocol, planning and control channel

pub mod launch;
pub mod profile;
pub mod provision;
pub mod update;

pub use update::{
    ApplyOutcome, BaseImageStatus, BaseImageUpdate, CheckSource, HarnessUpdate, HostToolUpdate,
    LastApply, PackageScope, PackageSummary, ToolchainUpdate, UPDATE_STATE_VERSION, UpdateCategory,
    UpdateEntries, UpdateState, compute_fingerprint, is_patch_update, parse_version,
    requires_major_opt_in,
};
