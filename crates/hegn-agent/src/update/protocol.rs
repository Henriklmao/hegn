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
/// Version of the generated guest helper implementation advertised in
/// `helper.json`. Bump whenever the installed helper must be reprovisioned so
/// running VMs with an older helper are rejected until restart.
pub const UPDATE_HELPER_VERSION: u32 = 2;
pub const MAX_RESULT_BYTES: usize = 64 * 1024;
pub const MAX_HELPER_BYTES: usize = 4 * 1024;

/// Whether `id` is exactly 32 lowercase hexadecimal characters.
pub fn is_valid_request_id(id: &str) -> bool {
    id.len() == 32
        && id
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

/// Generate a fresh request id from 16 random bytes.
///
/// Prefers `getrandom(2)`, falls back to `/dev/urandom`, and only as a last
/// resort (when neither random source is available) hashes the current time
/// and PID into 16 bytes so the helper protocol still has a syntactically
/// valid id.
pub fn new_request_id() -> String {
    let mut bytes = [0u8; 16];
    let mut filled = 0usize;
    while filled < bytes.len() {
        // SAFETY: `bytes[filled..]` is a valid writable buffer of the length
        // passed to `getrandom`.
        let rc = unsafe {
            libc::getrandom(
                bytes[filled..].as_mut_ptr().cast::<libc::c_void>(),
                bytes.len() - filled,
                0,
            )
        };
        if rc > 0 {
            filled += rc as usize;
            continue;
        }
        if rc == 0 {
            break;
        }
        let error = std::io::Error::last_os_error();
        if error.kind() == std::io::ErrorKind::Interrupted {
            continue;
        }
        break;
    }
    if filled == bytes.len() {
        return hex::encode(bytes);
    }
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
#[serde(deny_unknown_fields)]
pub struct UpdateResult {
    pub version: u32,
    pub id: String,
    pub op: UpdateOp,
    pub ok: bool,
    #[serde(default)]
    pub error: Option<String>,
    #[serde(default)]
    pub rolled_back: bool,
    #[serde(default)]
    pub updates: UpdateEntries,
    #[serde(default)]
    pub applied: Vec<UpdateCategory>,
    #[serde(default)]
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

const MAX_ERROR_CHARS: usize = 512;
const MAX_MESSAGE_CHARS: usize = 400;
const MAX_MESSAGES: usize = 20;
const MAX_FIELD_CHARS: usize = 128;
const MAX_HARNESS_ENTRIES: usize = 50;
const MAX_PACKAGE_NAMES: usize = 200;
const MAX_TOOLCHAINS: usize = 100;
const MAX_HOST_TOOLS: usize = 100;
const MAX_NOTE_CHARS: usize = 512;

fn truncate_chars(value: &mut String, max_chars: usize) {
    if value.chars().count() <= max_chars {
        return;
    }
    if max_chars <= 3 {
        if let Some((index, _)) = value.char_indices().nth(max_chars) {
            value.truncate(index);
        } else {
            value.clear();
        }
        return;
    }
    if let Some((index, _)) = value.char_indices().nth(max_chars - 3) {
        value.truncate(index);
        value.push_str("...");
    }
}

fn sanitize_text(value: &str, max_chars: usize) -> String {
    let mut cleaned = String::with_capacity(value.len().min(max_chars));
    for ch in value.chars() {
        match ch {
            '\n' | '\r' | '\t' => cleaned.push(' '),
            '\u{2028}' | '\u{2029}' => {}
            '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}' => {}
            '\u{0080}'..='\u{009f}' => {}
            other if other.is_control() => {}
            other => cleaned.push(other),
        }
    }
    truncate_chars(&mut cleaned, max_chars);
    cleaned
}

fn sanitize_opt(value: &mut Option<String>, max_chars: usize) {
    if let Some(text) = value {
        *text = sanitize_text(text, max_chars);
    }
}

impl UpdateResult {
    /// Remove terminal control sequences and bound every guest-supplied field.
    ///
    /// The host displays and logs these strings, so raw ESC/CSI/OSC sequences,
    /// bidi overrides, Unicode line separators and overlong payloads from a
    /// compromised guest must never reach the terminal or log files.
    pub fn sanitize(&mut self) {
        sanitize_opt(&mut self.error, MAX_ERROR_CHARS);
        self.messages.truncate(MAX_MESSAGES);
        for message in &mut self.messages {
            *message = sanitize_text(message, MAX_MESSAGE_CHARS);
        }
        self.applied.truncate(UpdateCategory::ALL.len());

        self.updates.harness.truncate(MAX_HARNESS_ENTRIES);
        for harness in &mut self.updates.harness {
            harness.name = sanitize_text(&harness.name, MAX_FIELD_CHARS);
            harness.current = sanitize_text(&harness.current, MAX_FIELD_CHARS);
            harness.available = sanitize_text(&harness.available, MAX_FIELD_CHARS);
        }

        self.updates.packages.names.truncate(MAX_PACKAGE_NAMES);
        for name in &mut self.updates.packages.names {
            *name = sanitize_text(name, MAX_FIELD_CHARS);
        }

        self.updates.toolchains.truncate(MAX_TOOLCHAINS);
        for toolchain in &mut self.updates.toolchains {
            toolchain.slug = sanitize_text(&toolchain.slug, MAX_FIELD_CHARS);
            sanitize_opt(&mut toolchain.current, MAX_FIELD_CHARS);
            sanitize_opt(&mut toolchain.latest, MAX_FIELD_CHARS);
        }

        sanitize_opt(&mut self.updates.base_image.note, MAX_NOTE_CHARS);

        self.updates.host_tools.truncate(MAX_HOST_TOOLS);
        for tool in &mut self.updates.host_tools {
            tool.name = sanitize_text(&tool.name, MAX_FIELD_CHARS);
            sanitize_opt(&mut tool.installed, MAX_FIELD_CHARS);
            sanitize_opt(&mut tool.available, MAX_FIELD_CHARS);
            sanitize_opt(&mut tool.package, MAX_FIELD_CHARS);
            sanitize_opt(&mut tool.manager, MAX_FIELD_CHARS);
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
    use crate::update::model::{BaseImageUpdate, HarnessUpdate, PackageSummary, ToolchainUpdate};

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

        // Required fields reject missing keys instead of silently defaulting
        // the protocol version or operation.
        for missing in [
            r#"{"id":"x","op":"check","ok":true}"#,
            r#"{"version":1,"op":"check","ok":true}"#,
            r#"{"version":1,"id":"x","ok":true}"#,
            r#"{"version":1,"id":"x","op":"check"}"#,
        ] {
            assert!(
                serde_json::from_str::<UpdateResult>(missing).is_err(),
                "{missing} must be rejected"
            );
        }
        let defaulted: UpdateResult =
            serde_json::from_str(r#"{"version":1,"id":"x","op":"check","ok":true}"#).unwrap();
        assert_eq!(defaulted.version, UPDATE_PROTOCOL_VERSION);
        assert_eq!(defaulted.error, None);
        assert!(!defaulted.rolled_back);
        assert!(defaulted.messages.is_empty());
        assert_eq!(defaulted.updates, UpdateEntries::default());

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
    fn sanitize_strips_control_sequences_and_enforces_limits() {
        let mut result = UpdateResult {
            version: UPDATE_PROTOCOL_VERSION,
            id: "0123456789abcdef0123456789abcdef".into(),
            op: UpdateOp::Check,
            ok: false,
            error: Some(format!(
                "\x1b]0;title\x07\x1b[31merror\u{2028}line\u{2029}\u{2066}{}",
                "e".repeat(600)
            )),
            rolled_back: false,
            updates: UpdateEntries {
                harness: (0..60)
                    .map(|index| HarnessUpdate {
                        name: format!("\x1b[2Jharness-{index}"),
                        current: "1.0.0".into(),
                        available: format!("{}\u{202e}", "a".repeat(200)),
                        major: false,
                        manual_only: false,
                    })
                    .collect(),
                packages: PackageSummary {
                    security: 0,
                    regular: 0,
                    names: (0..250)
                        .map(|index| format!("pkg-{index}\x07{}", "x".repeat(200)))
                        .collect(),
                },
                toolchains: (0..120)
                    .map(|index| ToolchainUpdate {
                        slug: format!("toolchain-{index}\u{2028}"),
                        available: true,
                        current: Some("current".into()),
                        latest: Some("latest".into()),
                    })
                    .collect(),
                base_image: BaseImageUpdate {
                    note: Some("n".repeat(600)),
                    ..BaseImageUpdate::default()
                },
                host_tools: Vec::new(),
            },
            applied: Vec::new(),
            messages: (0..30)
                .map(|index| format!("message {index}\x1b[31m{}", "m".repeat(500)))
                .collect(),
        };

        result.sanitize();

        let error = result.error.as_deref().unwrap();
        assert!(!error.contains('\x1b'));
        assert!(!error.contains('\x07'));
        assert!(!error.contains('\u{2028}'));
        assert!(!error.contains('\u{2029}'));
        assert!(!error.contains('\u{2066}'));
        assert!(error.ends_with("..."), "{error}");
        assert!(error.chars().count() <= 512, "{}", error.chars().count());

        assert_eq!(result.messages.len(), 20);
        for message in &result.messages {
            assert!(!message.contains('\x1b'));
            assert!(message.ends_with("..."));
            assert!(message.chars().count() <= 400);
        }

        assert_eq!(result.updates.harness.len(), 50);
        for harness in &result.updates.harness {
            assert!(!harness.name.contains('\x1b'));
            assert!(!harness.available.contains('\u{202e}'));
            assert!(harness.available.chars().count() <= 128);
            assert!(harness.available.ends_with("..."));
        }

        assert_eq!(result.updates.packages.names.len(), 200);
        for name in &result.updates.packages.names {
            assert!(!name.contains('\x07'));
            assert!(name.chars().count() <= 128);
            assert!(name.ends_with("..."));
        }

        assert_eq!(result.updates.toolchains.len(), 100);
        assert!(!result.updates.toolchains[0].slug.contains('\u{2028}'));

        let note = result.updates.base_image.note.as_deref().unwrap();
        assert!(note.chars().count() <= 512);
        assert!(note.ends_with("..."));
    }

    #[test]
    fn sanitize_converts_newlines_and_tabs_to_spaces() {
        let mut result = UpdateResult {
            messages: vec!["one\ntwo\tthree\r".into()],
            error: Some("a\nb".into()),
            ..UpdateResult::default()
        };
        result.sanitize();
        assert_eq!(result.messages, vec!["one two three "]);
        assert_eq!(result.error.as_deref(), Some("a b"));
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
