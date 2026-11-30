//! Discovery of the external tool binaries the VM backend depends on.

use std::path::{Path, PathBuf};

/// Locations where distributions install `virtiofsd` outside `PATH`.
///
/// Arch ships `/usr/lib/virtiofsd`, Fedora/RHEL use `/usr/libexec/virtiofsd`,
/// Debian/Ubuntu keep it in `/usr/lib/qemu/`, and openSUSE uses
/// `/usr/libexec/qemu/`. `hegn doctor` and the VM preflight fall back to
/// these after `PATH` so a plain package install works without editing
/// `virtiofsd_bin`.
pub const VIRTIOFSD_FALLBACKS: &[&str] = &[
    "/usr/lib/virtiofsd",
    "/usr/libexec/virtiofsd",
    "/usr/lib/qemu/virtiofsd",
    "/usr/libexec/qemu/virtiofsd",
];

/// Common install locations for `qemu-img`.
///
/// It is only needed as a fallback for qcow2 images the in-process resizer
/// does not handle, so it is not configurable. A bare `qemu-img` is resolved
/// through `PATH` first, like the other VM tools, and then through these
/// distro locations.
pub const QEMU_IMG_FALLBACKS: &[&str] = &[
    "/usr/bin/qemu-img",
    "/usr/local/bin/qemu-img",
    "/usr/sbin/qemu-img",
];

/// The AUR package `cloud-hypervisor-bin` installs only the static binary.
pub const CLOUD_HYPERVISOR_STATIC: &str = "cloud-hypervisor-static";

/// Common install locations for Cloud Hypervisor.
pub const CLOUD_HYPERVISOR_FALLBACKS: &[&str] = &[
    "/usr/bin/cloud-hypervisor",
    "/usr/bin/cloud-hypervisor-static",
    "/usr/lib/cloud-hypervisor/cloud-hypervisor",
];

/// Map `cloud-hypervisor` to its static AUR variant and back.
pub(super) fn alternate_cloud_hypervisor_name(binary: &Path) -> Option<&'static str> {
    if binary == Path::new("cloud-hypervisor") {
        Some(CLOUD_HYPERVISOR_STATIC)
    } else if binary == Path::new(CLOUD_HYPERVISOR_STATIC) {
        Some("cloud-hypervisor")
    } else {
        None
    }
}

/// Resolve a configured tool to an executable file.
///
/// A configured path (anything with a directory component) is used verbatim so
/// an explicit `*_bin` always wins. A bare command name is looked up on `PATH`
/// first and then in `fallbacks`; distribution helper daemons often live in a
/// private lib directory instead of being symlinked into `PATH`.
pub(super) fn resolve_binary(binary: &Path, fallbacks: &[&str]) -> Option<PathBuf> {
    resolve_binary_in(binary, std::env::var_os("PATH").as_deref(), fallbacks)
}

/// Resolve `qemu-img` through `PATH` and the common install locations.
///
/// This matches virtiofsd and Cloud Hypervisor discovery. Every candidate must
/// be a real file; [`resolve_binary_in`] refuses directories and missing names.
pub(crate) fn resolve_qemu_img() -> Option<PathBuf> {
    resolve_qemu_img_in(std::env::var_os("PATH").as_deref())
}

fn resolve_qemu_img_in(path_var: Option<&std::ffi::OsStr>) -> Option<PathBuf> {
    resolve_binary_in(Path::new("qemu-img"), path_var, QEMU_IMG_FALLBACKS)
}

fn resolve_binary_in(
    binary: &Path,
    path_var: Option<&std::ffi::OsStr>,
    fallbacks: &[&str],
) -> Option<PathBuf> {
    if binary.components().count() > 1 {
        return binary.is_file().then(|| binary.to_path_buf());
    }
    if let Some(path) = path_var {
        for dir in std::env::split_paths(path) {
            let candidate = dir.join(binary);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    fallbacks
        .iter()
        .map(Path::new)
        .find(|candidate| candidate.is_file())
        .map(Path::to_path_buf)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn cloud_hypervisor_static_is_an_accepted_alias() {
        assert_eq!(
            alternate_cloud_hypervisor_name(Path::new("cloud-hypervisor")),
            Some("cloud-hypervisor-static")
        );
        assert_eq!(
            alternate_cloud_hypervisor_name(Path::new("cloud-hypervisor-static")),
            Some("cloud-hypervisor")
        );
        assert_eq!(
            alternate_cloud_hypervisor_name(Path::new("/opt/custom/ch")),
            None
        );
    }

    #[test]
    fn resolve_binary_prefers_an_explicit_path() {
        let dir = tempfile::tempdir().unwrap();
        let explicit = dir.path().join("virtiofsd");
        fs::write(&explicit, b"").unwrap();
        assert_eq!(resolve_binary(&explicit, &[]), Some(explicit.clone()));
        assert_eq!(
            resolve_binary(&dir.path().join("missing-virtiofsd"), &[]),
            None
        );
    }

    #[test]
    fn resolve_binary_falls_back_to_install_directories() {
        let dir = tempfile::tempdir().unwrap();
        let fallback = dir.path().join("virtiofsd");
        fs::write(&fallback, b"").unwrap();
        let fallback_str = fallback.to_str().unwrap();
        assert_eq!(
            resolve_binary(Path::new("hegn-test-missing-virtiofsd"), &[fallback_str]),
            Some(fallback)
        );
    }

    #[test]
    fn resolve_binary_prefers_path_over_fallbacks() {
        let path_dir = tempfile::tempdir().unwrap();
        let fallback_dir = tempfile::tempdir().unwrap();
        let from_path = path_dir.path().join("hegn-path-tool");
        let from_fallback = fallback_dir.path().join("hegn-path-tool");
        fs::write(&from_path, b"").unwrap();
        fs::write(&from_fallback, b"").unwrap();

        let path = std::env::join_paths([path_dir.path()]).unwrap();
        let fallback_str = from_fallback.to_str().unwrap();

        assert_eq!(
            resolve_binary_in(
                Path::new("hegn-path-tool"),
                Some(path.as_os_str()),
                &[fallback_str]
            ),
            Some(from_path)
        );
    }

    #[test]
    fn resolve_binary_rejects_directories_and_missing_names() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(resolve_binary(dir.path(), &[]), None);

        let path = std::env::join_paths([dir.path()]).unwrap();
        assert_eq!(
            resolve_binary_in(Path::new("hegn-missing-tool"), Some(path.as_os_str()), &[]),
            None
        );
    }

    #[test]
    fn qemu_img_resolves_a_bare_name_from_path() {
        let dir = tempfile::tempdir().unwrap();
        let binary = dir.path().join("qemu-img");
        fs::write(&binary, b"").unwrap();

        let path = std::env::join_paths([dir.path()]).unwrap();
        assert_eq!(resolve_qemu_img_in(Some(path.as_os_str())), Some(binary));
    }
}
