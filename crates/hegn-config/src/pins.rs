//! Pinned upstream VM asset versions and URL/SHA-256 pairs.
//!
//! The kernel and root filesystem are pinned per architecture by URL and
//! SHA-256. `scripts/update_vm_images.py` rewrites the architecture blocks;
//! keep its patterns in sync with the declarations below.

/// One complete kernel and root filesystem pin for a single architecture.
///
/// The compiled-in constants in `pinned` describe the current pin;
/// [`PIN_HISTORY`] keeps superseded pins so an older configured pair can still
/// be recognized.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PinRecord {
    /// Architecture name (`"x86_64"` or `"aarch64"`).
    pub arch: &'static str,
    /// Upstream Cloud Hypervisor Linux kernel release tag.
    pub kernel_version: &'static str,
    /// Kernel artifact filename.
    pub kernel_artifact: &'static str,
    /// Kernel download URL.
    pub kernel_url: &'static str,
    /// Expected kernel SHA-256 digest.
    pub kernel_sha256: &'static str,
    /// Upstream root filesystem version.
    pub rootfs_version: &'static str,
    /// Root filesystem artifact filename.
    pub rootfs_artifact: &'static str,
    /// Root filesystem download URL.
    pub rootfs_url: &'static str,
    /// Expected root filesystem SHA-256 digest.
    pub rootfs_sha256: &'static str,
    /// Root filesystem image format.
    pub rootfs_format: crate::RootfsFormat,
}

#[cfg(target_arch = "x86_64")]
mod pinned {
    pub const KERNEL_VERSION: &str = "ch-release-v7.2.8-20261009";
    pub const KERNEL_ARTIFACT: &str = "vmlinux-x86_64";
    pub const KERNEL_URL: &str = "https://github.com/cloud-hypervisor/linux/releases/download/ch-release-v7.2.8-20261009/vmlinux-x86_64";
    pub const KERNEL_SHA256: &str =
        "edfeb8a8a6c04ff2979e9f1c700feaa29b8f564f952261834ef0b7d2e673a853";

    pub const ROOTFS_VERSION: &str = "20241017";
    pub const ROOTFS_ARTIFACT: &str = "jammy-server-cloudimg-amd64-custom-20241017-0.qcow2";
    pub const ROOTFS_URL: &str =
        "https://ch-images.azureedge.net/jammy-server-cloudimg-amd64-custom-20241017-0.qcow2";
    pub const ROOTFS_SHA256: &str =
        "e05cb642d633e20e8e1390be23856744d3867744764bf3000ad0a9c22dd794e8";
    pub const ROOTFS_FORMAT: crate::RootfsFormat = crate::RootfsFormat::Qcow2;

    pub const PIN_HISTORY: &[super::PinRecord] = &[];
}

#[cfg(target_arch = "aarch64")]
mod pinned {
    pub const KERNEL_VERSION: &str = "ch-release-v7.2.8-20261009";
    pub const KERNEL_ARTIFACT: &str = "Image-arm64";
    pub const KERNEL_URL: &str = "https://github.com/cloud-hypervisor/linux/releases/download/ch-release-v7.2.8-20261009/Image-arm64";
    pub const KERNEL_SHA256: &str =
        "8f8f3d5a983809f87a4e1e9a13053a3361fda47ef04e09c771a41c5e037cb6c2";

    pub const ROOTFS_VERSION: &str = "20220329";
    pub const ROOTFS_ARTIFACT: &str = "jammy-server-cloudimg-arm64-custom-20220329-0.raw";
    pub const ROOTFS_URL: &str =
        "https://ch-images.azureedge.net/jammy-server-cloudimg-arm64-custom-20220329-0.raw";
    pub const ROOTFS_SHA256: &str =
        "09b0d626d6cef8d0426aa47b8694194eb476e5696ff19d743e3cd4a175d00645";
    pub const ROOTFS_FORMAT: crate::RootfsFormat = crate::RootfsFormat::Raw;

    pub const PIN_HISTORY: &[super::PinRecord] = &[];
}

#[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
compile_error!("hegn supports x86_64 and aarch64 guest assets only");

pub use pinned::*;

#[cfg(target_arch = "x86_64")]
const ARCH_NAME: &str = "x86_64";

#[cfg(target_arch = "aarch64")]
const ARCH_NAME: &str = "aarch64";

/// `true` for a well-formed lowercase or uppercase SHA-256 hex digest.
pub fn is_sha256(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

/// Architecture name used in pin records (`"x86_64"` or `"aarch64"`).
pub fn current_arch() -> &'static str {
    ARCH_NAME
}

/// Build the current pin record from the compiled-in constants.
#[must_use]
pub fn current_pin() -> PinRecord {
    PinRecord {
        arch: current_arch(),
        kernel_version: KERNEL_VERSION,
        kernel_artifact: KERNEL_ARTIFACT,
        kernel_url: KERNEL_URL,
        kernel_sha256: KERNEL_SHA256,
        rootfs_version: ROOTFS_VERSION,
        rootfs_artifact: ROOTFS_ARTIFACT,
        rootfs_url: ROOTFS_URL,
        rootfs_sha256: ROOTFS_SHA256,
        rootfs_format: ROOTFS_FORMAT,
    }
}

/// `true` when `url` and `sha256` are the current architecture's kernel pin.
#[must_use]
pub fn current_kernel_matches(url: &str, sha256: &str) -> bool {
    url == KERNEL_URL && sha256 == KERNEL_SHA256
}

/// `true` when `url` and `sha256` are the current architecture's rootfs pin.
#[must_use]
pub fn current_rootfs_matches(url: &str, sha256: &str) -> bool {
    url == ROOTFS_URL && sha256 == ROOTFS_SHA256
}

fn find_historical_kernel<'a>(
    history: &'a [PinRecord],
    arch: &str,
    url: &str,
    sha256: &str,
) -> Option<&'a PinRecord> {
    history.iter().find(|record| {
        record.arch == arch && record.kernel_url == url && record.kernel_sha256 == sha256
    })
}

fn find_historical_rootfs<'a>(
    history: &'a [PinRecord],
    arch: &str,
    url: &str,
    sha256: &str,
) -> Option<&'a PinRecord> {
    history.iter().find(|record| {
        record.arch == arch && record.rootfs_url == url && record.rootfs_sha256 == sha256
    })
}

/// Find a superseded kernel pin for the current architecture by URL and SHA-256.
#[must_use]
pub fn historical_kernel(url: &str, sha256: &str) -> Option<&'static PinRecord> {
    find_historical_kernel(PIN_HISTORY, current_arch(), url, sha256)
}

/// Find a superseded rootfs pin for the current architecture by URL and SHA-256.
#[must_use]
pub fn historical_rootfs(url: &str, sha256: &str) -> Option<&'static PinRecord> {
    find_historical_rootfs(PIN_HISTORY, current_arch(), url, sha256)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SHA_HELLO: &str = "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824";
    const SHA_ZERO: &str = "0000000000000000000000000000000000000000000000000000000000000000";

    fn assert_valid_record(record: &PinRecord) {
        assert!(
            matches!(record.arch, "x86_64" | "aarch64"),
            "unexpected arch {}",
            record.arch
        );
        assert!(!record.kernel_version.is_empty());
        assert!(!record.kernel_artifact.is_empty());
        assert!(!record.rootfs_version.is_empty());
        assert!(!record.rootfs_artifact.is_empty());
        assert!(
            record.kernel_url.starts_with("https://"),
            "{}",
            record.kernel_url
        );
        assert!(
            record.rootfs_url.starts_with("https://"),
            "{}",
            record.rootfs_url
        );
        assert!(is_sha256(record.kernel_sha256), "{}", record.kernel_sha256);
        assert!(is_sha256(record.rootfs_sha256), "{}", record.rootfs_sha256);
        match record.rootfs_format {
            crate::RootfsFormat::Qcow2 => assert!(
                record.rootfs_artifact.ends_with(".qcow2"),
                "{}",
                record.rootfs_artifact
            ),
            crate::RootfsFormat::Raw => assert!(
                [".raw", ".img", ".ext4"]
                    .iter()
                    .any(|suffix| record.rootfs_artifact.ends_with(suffix)),
                "{}",
                record.rootfs_artifact
            ),
        }
    }

    fn sample_record(
        arch: &'static str,
        kernel_url: &'static str,
        rootfs_url: &'static str,
    ) -> PinRecord {
        PinRecord {
            arch,
            kernel_version: "kernel-v1",
            kernel_artifact: "kernel.bin",
            kernel_url,
            kernel_sha256: SHA_HELLO,
            rootfs_version: "rootfs-v1",
            rootfs_artifact: "rootfs.raw",
            rootfs_url,
            rootfs_sha256: SHA_HELLO,
            rootfs_format: crate::RootfsFormat::Raw,
        }
    }

    #[test]
    fn sha256_validation_is_strict() {
        assert!(is_sha256(SHA_HELLO));
        assert!(is_sha256(&SHA_HELLO.to_uppercase()));
        assert!(!is_sha256(""));
        assert!(!is_sha256(&SHA_HELLO[..63]));
        assert!(!is_sha256(&format!("{}z", &SHA_HELLO[..63])));
    }

    #[test]
    fn current_pin_is_valid_with_matching_helpers() {
        let pin = current_pin();
        assert_eq!(pin.arch, current_arch());
        assert_eq!(pin, current_pin());
        assert_valid_record(&pin);
        assert!(current_kernel_matches(pin.kernel_url, pin.kernel_sha256));
        assert!(current_rootfs_matches(pin.rootfs_url, pin.rootfs_sha256));
        assert!(!current_kernel_matches(
            "https://example.invalid/kernel",
            pin.kernel_sha256
        ));
        assert!(!current_kernel_matches(pin.kernel_url, ""));
        assert!(!current_rootfs_matches(
            "https://example.invalid/rootfs",
            pin.rootfs_sha256
        ));
        assert!(!current_rootfs_matches(pin.rootfs_url, ""));
    }

    #[test]
    fn pin_history_entries_are_valid_for_their_architecture() {
        for record in PIN_HISTORY {
            assert_eq!(record.arch, current_arch());
            assert_valid_record(record);
        }
    }

    #[test]
    fn empty_history_returns_none() {
        let empty: &[PinRecord] = &[];
        assert!(find_historical_kernel(empty, current_arch(), KERNEL_URL, KERNEL_SHA256).is_none());
        assert!(find_historical_rootfs(empty, current_arch(), ROOTFS_URL, ROOTFS_SHA256).is_none());
    }

    #[test]
    fn historical_lookup_matches_arch_url_and_sha256() {
        let x86 = sample_record(
            "x86_64",
            "https://example.invalid/x86-kernel",
            "https://example.invalid/x86-rootfs.raw",
        );
        let arm = sample_record(
            "aarch64",
            "https://example.invalid/arm-kernel",
            "https://example.invalid/arm-rootfs.raw",
        );
        let history = [x86, arm];

        let found_kernel =
            find_historical_kernel(&history, "x86_64", x86.kernel_url, x86.kernel_sha256)
                .expect("matching kernel record");
        assert_eq!(found_kernel, &x86);
        assert!(
            find_historical_kernel(&history, "aarch64", x86.kernel_url, x86.kernel_sha256)
                .is_none()
        );
        assert!(find_historical_kernel(&history, "x86_64", x86.kernel_url, SHA_ZERO).is_none());

        let found_rootfs =
            find_historical_rootfs(&history, "aarch64", arm.rootfs_url, arm.rootfs_sha256)
                .expect("matching rootfs record");
        assert_eq!(found_rootfs, &arm);
        assert!(
            find_historical_rootfs(&history, "x86_64", arm.rootfs_url, arm.rootfs_sha256).is_none()
        );
        assert!(find_historical_rootfs(&history, "aarch64", arm.rootfs_url, SHA_ZERO).is_none());
    }
}
