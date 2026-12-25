//! Pinned upstream VM asset versions and URL/SHA-256 pairs.
//!
//! The kernel and root filesystem are pinned per architecture by URL and
//! SHA-256. `scripts/update_vm_images.py` rewrites the architecture blocks;
//! keep its patterns in sync with the declarations below.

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
}

#[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
compile_error!("hegn supports x86_64 and aarch64 guest assets only");

pub use pinned::*;

/// `true` for a well-formed lowercase or uppercase SHA-256 hex digest.
pub fn is_sha256(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

#[cfg(test)]
mod tests {
    use super::*;

    const SHA_HELLO: &str = "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824";

    #[test]
    fn sha256_validation_is_strict() {
        assert!(is_sha256(SHA_HELLO));
        assert!(is_sha256(&SHA_HELLO.to_uppercase()));
        assert!(!is_sha256(""));
        assert!(!is_sha256(&SHA_HELLO[..63]));
        assert!(!is_sha256(&format!("{}z", &SHA_HELLO[..63])));
    }

    #[test]
    fn pinned_rootfs_format_matches_the_artifact() {
        match ROOTFS_FORMAT {
            crate::RootfsFormat::Qcow2 => {
                assert!(ROOTFS_ARTIFACT.ends_with(".qcow2"), "{ROOTFS_ARTIFACT}")
            }
            crate::RootfsFormat::Raw => {
                assert!(
                    [".raw", ".img", ".ext4"]
                        .iter()
                        .any(|suffix| ROOTFS_ARTIFACT.ends_with(suffix)),
                    "{ROOTFS_ARTIFACT}"
                )
            }
        }
        assert!(KERNEL_URL.starts_with("https://"));
        assert!(ROOTFS_URL.starts_with("https://"));
        assert!(is_sha256(KERNEL_SHA256));
        assert!(is_sha256(ROOTFS_SHA256));
    }
}
