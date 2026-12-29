//! Persistent update state, guest check results and version helpers.
//!
//! The host stores [`UpdateState`] per VM; the guest answers a check with the
//! same [`UpdateEntries`] payload. Only guest-side categories (harnesses,
//! apt packages and toolchains) feed the update fingerprint; host-side
//! information such as base image and host tools is display-only.

use std::fmt;
use std::str::FromStr;

use anyhow::{Result, bail};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

/// Schema version of the persisted update state.
pub const UPDATE_STATE_VERSION: u32 = 1;

/// What triggered an update check.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CheckSource {
    Start,
    Idle,
    Manual,
}

/// A category of guest updates that can be checked and applied.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum UpdateCategory {
    Harness,
    Packages,
    Toolchains,
}

impl UpdateCategory {
    pub const ALL: [Self; 3] = [Self::Harness, Self::Packages, Self::Toolchains];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Harness => "harness",
            Self::Packages => "packages",
            Self::Toolchains => "toolchains",
        }
    }
}

impl fmt::Display for UpdateCategory {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for UpdateCategory {
    type Err = anyhow::Error;

    fn from_str(value: &str) -> Result<Self> {
        match value {
            "harness" => Ok(Self::Harness),
            "packages" => Ok(Self::Packages),
            "toolchains" => Ok(Self::Toolchains),
            other => bail!("unknown update category {other:?}"),
        }
    }
}

/// Which apt packages an apply run is allowed to upgrade.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PackageScope {
    Security,
    #[default]
    All,
}

/// Outcome of the last apply run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApplyOutcome {
    #[default]
    Failed,
    Ok,
    RolledBack,
}

/// Freshness of the base cloud image relative to the pinned asset.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum BaseImageStatus {
    Current,
    Outdated,
    #[default]
    Unknown,
}

/// Persisted per-VM update state.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct UpdateState {
    pub version: u32,
    pub checked_at: Option<DateTime<Utc>>,
    pub source: Option<CheckSource>,
    pub entries: UpdateEntries,
    pub fingerprint: Option<String>,
    pub prompted_fingerprint: Option<String>,
    pub last_apply: Option<LastApply>,
    pub update_epoch: u64,
    pub reason: Option<String>,
    pub auto_blocked_fingerprint: Option<String>,
}

impl Default for UpdateState {
    fn default() -> Self {
        Self {
            version: UPDATE_STATE_VERSION,
            checked_at: None,
            source: None,
            entries: UpdateEntries::default(),
            fingerprint: None,
            prompted_fingerprint: None,
            last_apply: None,
            update_epoch: 0,
            reason: None,
            auto_blocked_fingerprint: None,
        }
    }
}

/// Everything a check found, grouped by category.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct UpdateEntries {
    pub harness: Vec<HarnessUpdate>,
    pub packages: PackageSummary,
    pub toolchains: Vec<ToolchainUpdate>,
    pub base_image: BaseImageUpdate,
    pub host_tools: Vec<HostToolUpdate>,
}

impl UpdateEntries {
    /// Whether at least one guest-side update is available.
    pub fn guest_updates(&self) -> bool {
        self.harness
            .iter()
            .any(|harness| !harness.available.is_empty())
            || self.packages.security + self.packages.regular > 0
            || self.toolchains.iter().any(|toolchain| toolchain.available)
    }

    /// Total number of guest-side updates (harness entries with an available
    /// version, package updates and available toolchain updates).
    pub fn guest_update_count(&self) -> u32 {
        let harness = self
            .harness
            .iter()
            .filter(|entry| !entry.available.is_empty())
            .count() as u32;
        let toolchains = self
            .toolchains
            .iter()
            .filter(|toolchain| toolchain.available)
            .count() as u32;
        harness
            .saturating_add(self.packages.security)
            .saturating_add(self.packages.regular)
            .saturating_add(toolchains)
    }

    pub fn security_package_count(&self) -> u32 {
        self.packages.security
    }

    /// Non-major harness updates, which can be applied without explicit
    /// major-version opt-in.
    pub fn harness_patch_count(&self) -> u32 {
        self.harness
            .iter()
            .filter(|entry| !entry.available.is_empty() && !entry.major)
            .count() as u32
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct HarnessUpdate {
    pub name: String,
    pub current: String,
    /// Empty means no update is available.
    pub available: String,
    pub major: bool,
    pub manual_only: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct PackageSummary {
    pub security: u32,
    pub regular: u32,
    pub names: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ToolchainUpdate {
    pub slug: String,
    pub available: bool,
    pub current: Option<String>,
    pub latest: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct BaseImageUpdate {
    pub status: BaseImageStatus,
    pub outdated: bool,
    pub rebuild_recommended: bool,
    pub note: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct HostToolUpdate {
    pub name: String,
    pub installed: Option<String>,
    pub available: Option<String>,
    pub package: Option<String>,
    pub manager: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct LastApply {
    pub at: DateTime<Utc>,
    pub selection: Vec<UpdateCategory>,
    pub result: ApplyOutcome,
    pub backup: Option<String>,
}

/// Stable fingerprint of guest-side updates, or `None` when nothing guest-side
/// is pending.
///
/// Harnesses and toolchains are sorted before hashing so the fingerprint does
/// not depend on the order in which a check happened to list them. Base image
/// and host tool updates are deliberately excluded.
pub fn compute_fingerprint(entries: &UpdateEntries) -> Option<String> {
    use sha2::{Digest, Sha256};

    if !entries.guest_updates() {
        return None;
    }
    let mut hasher = Sha256::new();
    let mut harnesses: Vec<&HarnessUpdate> = entries.harness.iter().collect();
    harnesses.sort_by(|left, right| left.name.cmp(&right.name));
    for harness in harnesses {
        hasher.update(format!(
            "harness\0{}\0{}\0{}\0{}\0{}\n",
            harness.name, harness.current, harness.available, harness.major, harness.manual_only
        ));
    }
    let mut names = entries.packages.names.clone();
    names.sort();
    hasher.update(format!(
        "packages\0{}\0{}\0{}\n",
        entries.packages.security,
        entries.packages.regular,
        names.join(",")
    ));
    let mut toolchains: Vec<&ToolchainUpdate> = entries.toolchains.iter().collect();
    toolchains.sort_by(|left, right| left.slug.cmp(&right.slug));
    for toolchain in toolchains {
        hasher.update(format!(
            "toolchains\0{}\0{}\n",
            toolchain.slug, toolchain.available
        ));
    }
    Some(format!("sha256:{}", hex::encode(hasher.finalize())))
}

/// Parse a `major.minor.patch` version, allowing an optional leading `v`.
///
/// Pre-release/build suffixes starting at `-` or `+` are ignored. Versions
/// with fewer or more than three numeric components are rejected.
pub fn parse_version(version: &str) -> Option<(u64, u64, u64)> {
    let trimmed = version.trim();
    let core = trimmed.strip_prefix('v').unwrap_or(trimmed);
    let core = core.split(['-', '+']).next().unwrap_or(core);
    let mut parts = core.split('.');
    let major = parts.next()?.parse::<u64>().ok()?;
    let minor = parts.next()?.parse::<u64>().ok()?;
    let patch = parts.next()?.parse::<u64>().ok()?;
    if parts.next().is_some() {
        return None;
    }
    if core.split('.').any(str::is_empty) {
        return None;
    }
    Some((major, minor, patch))
}

/// Whether `available` is a newer patch release of the same major/minor line.
pub fn is_patch_update(current: &str, available: &str) -> bool {
    let Some(current) = parse_version(current) else {
        return false;
    };
    let Some(available) = parse_version(available) else {
        return false;
    };
    available > current
        && available.0 == current.0
        && available.1 == current.1
        && available.2 > current.2
}

/// Whether moving from `current` to `available` requires explicit opt-in.
///
/// Unparseable versions default to requiring opt-in, as do equal or older
/// versions (downgrades are never applied automatically) and any newer release
/// with a different major version.
pub fn requires_major_opt_in(current: &str, available: &str) -> bool {
    let (Some(current), Some(available)) = (parse_version(current), parse_version(available))
    else {
        return true;
    };
    if available <= current {
        return true;
    }
    available.0 != current.0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_entries() -> UpdateEntries {
        UpdateEntries {
            harness: vec![HarnessUpdate {
                name: "opencode".into(),
                current: "1.0.0".into(),
                available: "1.0.1".into(),
                major: false,
                manual_only: false,
            }],
            packages: PackageSummary {
                security: 1,
                regular: 2,
                names: vec!["curl".into(), "bash".into(), "openssl".into()],
            },
            toolchains: vec![ToolchainUpdate {
                slug: "rust".into(),
                available: true,
                current: Some("1.80.0".into()),
                latest: Some("1.81.0".into()),
            }],
            ..UpdateEntries::default()
        }
    }

    #[test]
    fn guest_counts_follow_the_entries() {
        let entries = sample_entries();
        assert!(entries.guest_updates());
        assert_eq!(entries.guest_update_count(), 5);
        assert_eq!(entries.security_package_count(), 1);
        assert_eq!(entries.harness_patch_count(), 1);

        let mut no_harness = entries.clone();
        no_harness.harness[0].available.clear();
        assert_eq!(no_harness.guest_update_count(), 4);
        assert_eq!(no_harness.harness_patch_count(), 0);
        assert!(no_harness.guest_updates());

        let empty = UpdateEntries::default();
        assert!(!empty.guest_updates());
        assert_eq!(empty.guest_update_count(), 0);
        assert!(compute_fingerprint(&empty).is_none());
    }

    #[test]
    fn fingerprint_is_order_independent_and_ignores_host_data() {
        let base = sample_entries();
        let fingerprint = compute_fingerprint(&base).unwrap();
        assert!(fingerprint.starts_with("sha256:"));
        assert_eq!(fingerprint.len(), 7 + 64);

        let mut reordered = base.clone();
        reordered.harness.reverse();
        reordered.toolchains.reverse();
        reordered.packages.names.reverse();
        assert_eq!(compute_fingerprint(&reordered).unwrap(), fingerprint);

        let mut host_only = base.clone();
        host_only.base_image = BaseImageUpdate {
            status: BaseImageStatus::Outdated,
            outdated: true,
            rebuild_recommended: true,
            note: Some("new image".into()),
        };
        host_only.host_tools = vec![HostToolUpdate {
            name: "cloud-hypervisor".into(),
            installed: Some("1.0".into()),
            available: Some("2.0".into()),
            package: None,
            manager: None,
        }];
        assert_eq!(compute_fingerprint(&host_only).unwrap(), fingerprint);

        let mut changed = base;
        changed.packages.security = 2;
        assert_ne!(compute_fingerprint(&changed).unwrap(), fingerprint);
    }

    #[test]
    fn semver_parsing_accepts_prefixes_and_suffixes() {
        assert_eq!(parse_version("1.2.3"), Some((1, 2, 3)));
        assert_eq!(parse_version("v1.2.3"), Some((1, 2, 3)));
        assert_eq!(parse_version(" 1.2.3-rc.1+build "), Some((1, 2, 3)));
        assert_eq!(parse_version("1.2"), None);
        assert_eq!(parse_version("1"), None);
        assert_eq!(parse_version("1.2.3.4"), None);
        assert_eq!(parse_version("1.2.x"), None);
        assert_eq!(parse_version(""), None);
    }

    #[test]
    fn patch_and_major_classification() {
        assert!(is_patch_update("1.2.3", "1.2.4"));
        assert!(!is_patch_update("1.2.3", "1.3.0"));
        assert!(!is_patch_update("1.2.3", "2.0.0"));
        assert!(!is_patch_update("1.2.3", "1.2.3"));
        assert!(!is_patch_update("1.2.3", "1.2.2"));
        assert!(!is_patch_update("nope", "1.2.4"));

        assert!(!requires_major_opt_in("1.2.3", "1.2.4"));
        assert!(!requires_major_opt_in("1.2.3", "1.3.0"));
        assert!(requires_major_opt_in("1.2.3", "2.0.0"));
        assert!(requires_major_opt_in("1.2.3", "2.0.0-beta"));
        assert!(!requires_major_opt_in("1.2.3", "1.2.4-beta"));
        assert!(requires_major_opt_in("unknown", "2.0.0"));
        assert!(requires_major_opt_in("1.2.3", "latest"));
        assert!(requires_major_opt_in("1.2.3", "1.2.3"));
        assert!(requires_major_opt_in("1.2.3", "1.2.2"));
        assert!(
            requires_major_opt_in("2.0.0", "1.9.9"),
            "downgrades must require explicit opt-in / be blocked"
        );
    }

    #[test]
    fn categories_parse_and_render() {
        assert_eq!(UpdateCategory::ALL.len(), 3);
        for category in UpdateCategory::ALL {
            assert_eq!(
                category.as_str().parse::<UpdateCategory>().unwrap(),
                category
            );
            assert_eq!(category.to_string(), category.as_str());
        }
        assert!("bogus".parse::<UpdateCategory>().is_err());
        assert_eq!(
            serde_json::to_string(&PackageScope::Security).unwrap(),
            "\"security\""
        );
        assert_eq!(
            serde_json::to_string(&PackageScope::default()).unwrap(),
            "\"all\""
        );
        assert_eq!(
            serde_json::to_string(&ApplyOutcome::RolledBack).unwrap(),
            "\"rolled_back\""
        );
        assert_eq!(
            serde_json::to_string(&BaseImageStatus::default()).unwrap(),
            "\"unknown\""
        );
    }

    #[test]
    fn state_round_trips_and_defaults_the_version() {
        let state = UpdateState::default();
        assert_eq!(state.version, UPDATE_STATE_VERSION);
        let json = serde_json::to_string(&state).unwrap();
        let parsed: UpdateState = serde_json::from_str("{}").unwrap();
        assert_eq!(parsed.version, UPDATE_STATE_VERSION);
        let parsed: UpdateState = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed, state);
        assert!(serde_json::from_str::<UpdateState>(r#"{"unknown":true}"#).is_err());
    }
}
