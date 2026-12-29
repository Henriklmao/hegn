//! Wire protocol between the host and the guest update helper.
//!
//! Requests are written atomically to `bundle/control/request.json`; the guest
//! answers with `result.json` and advertises readiness with `helper.json`.
//! Both sides bound sizes and reject unknown fields so a compromised guest can
//! neither exhaust host memory nor smuggle unexpected data.

use std::fmt;
use std::fs::File;
use std::io::Read;
use std::str::FromStr;
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};

use super::model::{PackageScope, UpdateCategory, UpdateEntries};

pub const UPDATE_PROTOCOL_VERSION: u32 = 1;
pub const MAX_RESULT_BYTES: usize = 64 * 1024;
pub const MAX_HELPER_BYTES: usize = 4 * 1024;

/// Whether `id` is exactly 32 lowercase hexadecimal characters.
pub fn is_valid_request_id(id: &str) -> bool {
    id.len() == 32
        && id
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

/// Generate a fresh request id from 16 bytes of `/dev/urandom`.
///
/// Falls back to the first 16 bytes of a SHA-256 over time and PID if the
/// random device cannot be read.
pub fn new_request_id() -> String {
    let mut bytes = [0u8; 16];
    if let Ok(mut file) = File::open("/dev/urandom")
        && file.read_exact(&mut bytes).is_ok()
    {
        return hex::encode(bytes);
    }
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or_default();
    hasher.update(nanos.to_le_bytes());
    hasher.update(std::process::id().to_le_bytes());
    hex::encode(&hasher.finalize()[..16])
}

/// Operation requested from the guest helper.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum UpdateOp {
    Check,
    Apply,
    Sync,
    Thaw,
}

impl UpdateOp {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Check => "check",
            Self::Apply => "apply",
            Self::Sync => "sync",
            Self::Thaw => "thaw",
        }
    }
}

impl fmt::Display for UpdateOp {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for UpdateOp {
    type Err = anyhow::Error;

    fn from_str(value: &str) -> Result<Self> {
        match value {
            "check" => Ok(Self::Check),
            "apply" => Ok(Self::Apply),
            "sync" => Ok(Self::Sync),
            "thaw" => Ok(Self::Thaw),
            other => bail!("unknown update operation {other:?}"),
        }
    }
}

/// Command written by the host into the guest control directory.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UpdateRequest {
    pub version: u32,
    pub id: String,
    pub op: UpdateOp,
    #[serde(default)]
    pub selection: Vec<UpdateCategory>,
    #[serde(default)]
    pub package_scope: PackageScope,
    #[serde(default)]
    pub allow_major: bool,
}

impl UpdateRequest {
    pub fn new(op: UpdateOp) -> Self {
        Self {
            version: UPDATE_PROTOCOL_VERSION,
            id: new_request_id(),
            op,
            selection: Vec::new(),
            package_scope: PackageScope::default(),
            allow_major: false,
        }
    }

    pub fn validate(&self) -> Result<()> {
        if self.version != UPDATE_PROTOCOL_VERSION {
            bail!(
                "unsupported update protocol version {} (expected {UPDATE_PROTOCOL_VERSION})",
                self.version
            );
        }
        if !is_valid_request_id(&self.id) {
            bail!("invalid update request id");
        }
        Ok(())
    }
}

/// Answer written by the guest helper into the control directory.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct UpdateResult {
    pub version: u32,
    pub id: String,
    pub op: UpdateOp,
    pub ok: bool,
    pub error: Option<String>,
    pub rolled_back: bool,
    pub updates: UpdateEntries,
    pub applied: Vec<UpdateCategory>,
    pub messages: Vec<String>,
}

impl Default for UpdateResult {
    fn default() -> Self {
        Self {
            version: UPDATE_PROTOCOL_VERSION,
            id: String::new(),
            op: UpdateOp::Check,
            ok: false,
            error: None,
            rolled_back: false,
            updates: UpdateEntries::default(),
            applied: Vec::new(),
            messages: Vec::new(),
        }
    }
}

/// Liveness marker written by the guest helper at startup.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HelperReady {
    pub version: u32,
    pub plan_id: String,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::update::model::{HarnessUpdate, PackageSummary};

    #[test]
    fn request_round_trips_strictly() {
        let mut request = UpdateRequest::new(UpdateOp::Apply);
        request.selection = vec![UpdateCategory::Harness, UpdateCategory::Packages];
        request.package_scope = PackageScope::Security;
        request.allow_major = true;
        let json = serde_json::to_string(&request).unwrap();
        let parsed: UpdateRequest = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed, request);
        assert!(parsed.validate().is_ok());

        let unknown = json.replace('{', r#"{"extra":true,"#);
        assert!(serde_json::from_str::<UpdateRequest>(&unknown).is_err());
    }

    #[test]
    fn result_and_helper_round_trip_strictly() {
        let result = UpdateResult {
            version: UPDATE_PROTOCOL_VERSION,
            id: "0123456789abcdef0123456789abcdef".into(),
            op: UpdateOp::Check,
            ok: true,
            error: None,
            rolled_back: false,
            updates: UpdateEntries {
                harness: vec![HarnessUpdate {
                    name: "opencode".into(),
                    current: "1.0.0".into(),
                    available: "1.0.1".into(),
                    ..HarnessUpdate::default()
                }],
                packages: PackageSummary {
                    security: 1,
                    regular: 0,
                    names: vec!["curl".into()],
                },
                ..UpdateEntries::default()
            },
            applied: vec![UpdateCategory::Harness],
            messages: vec!["done".into()],
        };
        let json = serde_json::to_string(&result).unwrap();
        let parsed: UpdateResult = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed, result);
        let unknown = json.replace('{', r#"{"extra":true,"#);
        assert!(serde_json::from_str::<UpdateResult>(&unknown).is_err());
        let defaulted: UpdateResult =
            serde_json::from_str(r#"{"id":"x","op":"check","ok":true}"#).unwrap();
        assert_eq!(defaulted.version, UPDATE_PROTOCOL_VERSION);

        let helper = HelperReady {
            version: UPDATE_PROTOCOL_VERSION,
            plan_id: "abc".into(),
        };
        let json = serde_json::to_string(&helper).unwrap();
        assert_eq!(serde_json::from_str::<HelperReady>(&json).unwrap(), helper);
        assert!(
            serde_json::from_str::<HelperReady>(r#"{"version":1,"plan_id":"a","extra":1}"#)
                .is_err()
        );
    }

    #[test]
    fn request_ids_are_valid_and_random() {
        for bad in [
            "",
            "0123456789abcdef0123456789abcde",
            "0123456789abcdef0123456789abcdef0",
            "0123456789ABCDEF0123456789abcdef",
            "0123456789abcdef0123456789abcdeg",
            "0123456789abcdef0123456789abcde ",
        ] {
            assert!(!is_valid_request_id(bad), "{bad:?}");
        }
        let a = new_request_id();
        let b = new_request_id();
        assert!(is_valid_request_id(&a), "{a}");
        assert!(is_valid_request_id(&b), "{b}");
        assert_ne!(a, b);
    }

    #[test]
    fn validate_rejects_bad_ids_and_versions() {
        let mut request = UpdateRequest::new(UpdateOp::Check);
        assert!(request.validate().is_ok());

        request.id = "not-a-valid-id".into();
        assert!(request.validate().is_err());

        let mut request = UpdateRequest::new(UpdateOp::Check);
        request.version = UPDATE_PROTOCOL_VERSION + 1;
        assert!(request.validate().is_err());
    }
}
