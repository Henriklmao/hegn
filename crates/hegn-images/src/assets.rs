//! Pinned upstream assets and their on-disk status.
//!
//! The kernel and root filesystem are pinned per architecture by URL and
//! SHA-256. [`status`] reports whether each configured asset is present
//! without opening it, so the TUI and doctor can work from metadata alone.

use std::fs;
use std::path::{Path, PathBuf};

use serde::Serialize;

use hegn_config::Config;

/// State of one configured VM asset.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AssetStatus {
    pub name: &'static str,
    pub path: PathBuf,
    pub url: String,
    pub sha256: String,
    pub exists: bool,
    pub size_bytes: Option<u64>,
}

impl AssetStatus {
    pub fn missing(&self) -> bool {
        !self.exists
    }
}

pub fn status(config: &Config) -> Vec<AssetStatus> {
    vec![
        asset(
            "kernel",
            &config.kernel_image,
            &config.kernel_url,
            &config.kernel_sha256,
        ),
        asset(
            "rootfs",
            &config.rootfs_image,
            &config.rootfs_url,
            &config.rootfs_sha256,
        ),
    ]
}

/// `true` only for a real file, never a symlink or directory.
pub fn is_regular_file(path: &Path) -> bool {
    hegn_shared::fs::is_regular_file(path)
}

fn asset(name: &'static str, path: &Path, url: &str, sha256: &str) -> AssetStatus {
    let size_bytes = fs::symlink_metadata(path)
        .ok()
        .filter(|meta| meta.file_type().is_file())
        .map(|meta| meta.len());
    AssetStatus {
        name,
        path: path.to_path_buf(),
        url: url.to_string(),
        sha256: sha256.to_string(),
        exists: size_bytes.is_some(),
        size_bytes,
    }
}

#[cfg(test)]
#[allow(clippy::field_reassign_with_default)]
mod tests {
    use super::*;

    #[test]
    fn status_reflects_missing_and_present_assets() {
        let dir = tempfile::tempdir().unwrap();
        let mut config = Config::default();
        config.kernel_image = dir.path().join("kernel");
        config.rootfs_image = dir.path().join("rootfs");
        let assets = status(&config);
        assert!(assets.iter().all(AssetStatus::missing));
        fs::write(&config.kernel_image, b"kernel").unwrap();
        let assets = status(&config);
        assert!(assets[0].exists);
        assert!(assets[1].missing());
    }

    #[test]
    fn is_regular_file_never_accepts_symlinks_or_directories() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("kernel");
        fs::write(&file, b"kernel").unwrap();
        assert!(is_regular_file(&file));

        let directory = dir.path().join("images");
        fs::create_dir(&directory).unwrap();
        assert!(!is_regular_file(&directory));

        let link = dir.path().join("link");
        std::os::unix::fs::symlink(&file, &link).unwrap();
        assert!(!is_regular_file(&link));

        assert!(!is_regular_file(&dir.path().join("absent")));
    }

    #[test]
    fn status_does_not_report_symlinked_assets_as_present() {
        let dir = tempfile::tempdir().unwrap();
        let mut config = Config::default();
        config.kernel_image = dir.path().join("kernel");
        config.rootfs_image = dir.path().join("rootfs");
        let real = dir.path().join("real-kernel");
        fs::write(&real, b"kernel").unwrap();
        std::os::unix::fs::symlink(&real, &config.kernel_image).unwrap();

        let assets = status(&config);
        assert!(
            assets[0].missing(),
            "a symlinked kernel must not look installed"
        );
        assert_eq!(assets[0].size_bytes, None);
    }
}
