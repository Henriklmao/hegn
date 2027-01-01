//! Agent-facing configuration: launch commands, harness profiles and
//! first-boot provisioning.
//!
//! - [`launch`] — named agent commands and terminal integrations
//! - [`profile`] — per-harness guest profiles and copy-only skill sync
//! - [`provision`] — first-boot harness preset installers
//! - [`shell_dotfiles`] — host shell dotfiles and per-VM apply/skip state
//! - [`update`] — guest update protocol, planning and control channel

pub mod launch;
pub mod profile;
pub mod provision;
pub mod shell_dotfiles;
pub mod update;

pub use update::{
    ApplyOutcome, BaseImageStatus, BaseImageUpdate, CheckSource, HarnessManager, HarnessRecipe,
    HarnessUpdate, HelperReady, HostToolUpdate, LastApply, PackageScope, PackageSummary,
    ToolchainCheck, ToolchainRecipe, ToolchainUpdate, UPDATE_HELPER_VERSION,
    UPDATE_PROTOCOL_VERSION, UPDATE_SCRIPT_PATH, UPDATE_SERVICE_NAME, UPDATE_SERVICE_PATH,
    UPDATE_STATE_VERSION, UpdateCategory, UpdateEntries, UpdateOp, UpdatePlan, UpdateRequest,
    UpdateResult, UpdateState, compute_fingerprint, is_patch_update, parse_version,
    requires_major_opt_in,
};
