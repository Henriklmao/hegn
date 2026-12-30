//! Guest update protocol, planning and generated guest helper.
//!
//! The host checks for available updates inside a VM, persists the result in
//! [`UpdateState`], and drives an apply through the profile bundle's control
//! channel. Only static, validated plan values reach the generated guest
//! script.

pub mod control;
pub mod model;
pub mod plan;
pub mod protocol;
mod script;

pub use control::{
    CONTROL_DIR, HELPER_FILE, REQUEST_FILE, RESULT_FILE, clear, ensure_control_dir, read_helper,
    read_result, write_request,
};
pub use model::{
    ApplyOutcome, BaseImageStatus, BaseImageUpdate, CheckSource, HarnessUpdate, HostToolUpdate,
    LastApply, PackageScope, PackageSummary, ToolchainUpdate, UPDATE_STATE_VERSION, UpdateCategory,
    UpdateEntries, UpdateState, compute_fingerprint, is_patch_update, parse_version,
    requires_major_opt_in,
};
pub use plan::{
    HarnessManager, HarnessRecipe, ToolchainCheck, ToolchainRecipe, UPDATE_SCRIPT_PATH,
    UPDATE_SERVICE_NAME, UPDATE_SERVICE_PATH, UpdatePlan,
};
pub use protocol::{
    HelperReady, MAX_HELPER_BYTES, MAX_RESULT_BYTES, UPDATE_HELPER_VERSION,
    UPDATE_PROTOCOL_VERSION, UpdateOp, UpdateRequest, UpdateResult, is_valid_request_id,
    new_request_id,
};
