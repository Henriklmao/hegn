//! Host side of the update control channel inside the profile bundle.
//!
//! All operations are descriptor-relative through [`DirFd`] with `O_NOFOLLOW`
//! so a guest cannot redirect a host write or read through a planted symlink.
//! The guest control directory is repaired to a real `0700` directory before
//! host writes.

use std::ffi::OsStr;
use std::fs;
use std::io::{Read, Write};
use std::path::Path;

use anyhow::{Context, Result, bail};

use super::protocol::{
    HelperReady, MAX_HELPER_BYTES, MAX_RESULT_BYTES, UPDATE_HELPER_VERSION,
    UPDATE_PROTOCOL_VERSION, UpdateRequest, UpdateResult, is_valid_request_id,
};
use crate::profile::fs::{DirFd, EntryKind, temporary_name};

/// Subdirectory of the profile bundle carrying the update control files.
pub const CONTROL_DIR: &str = crate::profile::CONTROL_DIR;
pub const REQUEST_FILE: &str = "request.json";
pub const RESULT_FILE: &str = "result.json";
pub const HELPER_FILE: &str = "helper.json";

fn is_not_found(error: &anyhow::Error) -> bool {
    error
        .chain()
        .filter_map(|cause| cause.downcast_ref::<std::io::Error>())
        .any(|error| error.kind() == std::io::ErrorKind::NotFound)
}

fn open_control_rw(bundle_dir: &Path) -> Result<DirFd> {
    let bundle = DirFd::open_source_root(bundle_dir)?;
    bundle.ensure_real_dir_at(OsStr::new(CONTROL_DIR))
}

/// Open an existing control directory without repairing or creating anything.
fn open_control_read(bundle_dir: &Path) -> Result<Option<DirFd>> {
    let bundle = match DirFd::open_source_root(bundle_dir) {
        Ok(bundle) => bundle,
        Err(error) if is_not_found(&error) => return Ok(None),
        Err(error) => return Err(error),
    };
    match bundle.kind_at(OsStr::new(CONTROL_DIR))? {
        Some(EntryKind::Dir) => {
            let control = bundle.open_dir_at(OsStr::new(CONTROL_DIR))?;
            Ok(Some(control))
        }
        _ => Ok(None),
    }
}

/// Ensure `bundle/control` is a real `0700` directory, replacing a planted
/// symlink or non-directory.
pub fn ensure_control_dir(bundle_dir: &Path) -> Result<()> {
    let control = open_control_rw(bundle_dir)?;
    control.sync()?;
    Ok(())
}

/// Remove a single control file without ever recursing into a guest-planted
/// directory tree. Regular files and symlinks are unlinked; any directory or
/// special file is a protocol violation and reported as an error.
fn remove_control_file(control: &DirFd, name: &OsStr) -> Result<()> {
    match control.kind_at(name)? {
        None => Ok(()),
        Some(EntryKind::File | EntryKind::Symlink) => control.unlink_at(name),
        Some(EntryKind::Dir | EntryKind::Other) => {
            bail!("unexpected directory in update control: {name:?}")
        }
    }
}

fn is_valid_plan_id(plan_id: &str) -> bool {
    plan_id.len() == 64
        && plan_id
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

/// Atomically write `request.json` and clear any previous result.
pub fn write_request(bundle_dir: &Path, request: &UpdateRequest) -> Result<()> {
    request.validate()?;
    let control = open_control_rw(bundle_dir)?;
    remove_control_file(&control, OsStr::new(RESULT_FILE))?;
    let raw = serde_json::to_vec(request).context("failed to serialize update request")?;
    let tmp = temporary_name();
    let tmp_name = OsStr::new(&tmp);
    let mut file = control.create_file_at(tmp_name)?;
    let result = (|| -> Result<()> {
        file.write_all(&raw)
            .context("failed to write update request")?;
        file.sync_all().context("failed to sync update request")?;
        if let Some(EntryKind::Dir | EntryKind::Other) =
            control.kind_at(OsStr::new(REQUEST_FILE))?
        {
            remove_control_file(&control, OsStr::new(REQUEST_FILE))?;
        }
        control.rename_at(tmp_name, OsStr::new(REQUEST_FILE))?;
        Ok(())
    })();
    drop(file);
    if result.is_err() {
        let _ = control.unlink_at(tmp_name);
    }
    result?;
    control.sync()?;
    Ok(())
}

fn read_file_bounded(file: &mut fs::File, max: usize, too_large: &str) -> Result<Vec<u8>> {
    let metadata = file.metadata().context("failed to inspect control file")?;
    if !metadata.is_file() {
        bail!("update control entry is not a regular file");
    }
    if metadata.len() > max as u64 {
        bail!("{too_large}");
    }
    let mut buffer = Vec::new();
    Read::by_ref(file)
        .take(max as u64 + 1)
        .read_to_end(&mut buffer)
        .context("failed to read control file")?;
    if buffer.len() > max {
        bail!("{too_large}");
    }
    Ok(buffer)
}

/// Read `result.json` if it matches `expected_id` and the protocol version.
///
/// Missing files, symlinks and stale results yield `Ok(None)`. Malformed JSON
/// is an error so the host can surface it instead of silently ignoring it.
/// Only a fresh, matching result cleans up `request.json` and `result.json`.
pub fn read_result(bundle_dir: &Path, expected_id: &str) -> Result<Option<UpdateResult>> {
    if !is_valid_request_id(expected_id) {
        bail!("invalid expected update request id");
    }
    let Some(control) = open_control_read(bundle_dir)? else {
        return Ok(None);
    };
    if !matches!(
        control.kind_at(OsStr::new(RESULT_FILE))?,
        Some(EntryKind::File)
    ) {
        return Ok(None);
    }
    let mut file = match control.open_file_read_at(OsStr::new(RESULT_FILE)) {
        Ok(file) => file,
        Err(_) => return Ok(None),
    };
    let raw = read_file_bounded(&mut file, MAX_RESULT_BYTES, "update result is too large")?;
    let mut result: UpdateResult = serde_json::from_slice(&raw)
        .with_context(|| format!("failed to parse update result in {}", bundle_dir.display()))?;
    if result.version != UPDATE_PROTOCOL_VERSION || result.id != expected_id {
        return Ok(None);
    }
    result.sanitize();
    let _ = control.unlink_at(OsStr::new(REQUEST_FILE));
    let _ = control.unlink_at(OsStr::new(RESULT_FILE));
    let _ = control.sync();
    Ok(Some(result))
}

/// Read the guest helper readiness marker.
///
/// Missing, symlinked or malformed files simply mean "not ready yet".
pub fn read_helper(bundle_dir: &Path) -> Result<Option<HelperReady>> {
    let Some(control) = open_control_read(bundle_dir)? else {
        return Ok(None);
    };
    if !matches!(
        control.kind_at(OsStr::new(HELPER_FILE))?,
        Some(EntryKind::File)
    ) {
        return Ok(None);
    }
    let Ok(mut file) = control.open_file_read_at(OsStr::new(HELPER_FILE)) else {
        return Ok(None);
    };
    let Ok(raw) = read_file_bounded(&mut file, MAX_HELPER_BYTES, "update helper is too large")
    else {
        return Ok(None);
    };
    let Ok(helper) = serde_json::from_slice::<HelperReady>(&raw) else {
        return Ok(None);
    };
    if helper.version != UPDATE_HELPER_VERSION || !is_valid_plan_id(&helper.plan_id) {
        return Ok(None);
    }
    Ok(Some(helper))
}

/// Remove any pending request and result files.
pub fn clear(bundle_dir: &Path) -> Result<()> {
    let Some(control) = open_control_read(bundle_dir)? else {
        return Ok(());
    };
    remove_control_file(&control, OsStr::new(REQUEST_FILE))?;
    remove_control_file(&control, OsStr::new(RESULT_FILE))?;
    let _ = control.sync();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::update::model::{PackageScope, UpdateEntries};
    use crate::update::protocol::{UpdateOp, UpdateRequest, UpdateResult};
    use std::os::unix::fs::PermissionsExt;
    use std::path::PathBuf;

    fn bundle() -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let bundle = dir.path().join("bundle");
        fs::create_dir(&bundle).unwrap();
        (dir, bundle)
    }

    fn request(op: UpdateOp) -> UpdateRequest {
        let mut request = UpdateRequest::new(op);
        request.selection = vec![crate::update::model::UpdateCategory::Harness];
        request.package_scope = PackageScope::All;
        request
    }

    #[test]
    fn ensure_control_dir_creates_private_dir_and_replaces_symlink() {
        let (dir, bundle) = bundle();
        ensure_control_dir(&bundle).unwrap();
        let control = bundle.join("control");
        let metadata = fs::symlink_metadata(&control).unwrap();
        assert!(metadata.is_dir() && !metadata.file_type().is_symlink());
        assert_eq!(metadata.permissions().mode() & 0o777, 0o700);

        let trap = dir.path().join("trap");
        fs::create_dir(&trap).unwrap();
        fs::write(trap.join("victim"), b"host").unwrap();
        fs::remove_dir_all(&control).unwrap();
        std::os::unix::fs::symlink(&trap, &control).unwrap();
        ensure_control_dir(&bundle).unwrap();
        let metadata = fs::symlink_metadata(&control).unwrap();
        assert!(metadata.is_dir() && !metadata.file_type().is_symlink());
        assert_eq!(fs::read(trap.join("victim")).unwrap(), b"host");
    }

    #[test]
    fn write_request_and_read_result_round_trip() {
        let (_dir, bundle) = bundle();
        let request = request(UpdateOp::Check);
        write_request(&bundle, &request).unwrap();
        let request_path = bundle.join("control/request.json");
        assert!(request_path.is_file());
        let raw = fs::read_to_string(&request_path).unwrap();
        let parsed: UpdateRequest = serde_json::from_str(&raw).unwrap();
        assert_eq!(parsed, request);

        let result = UpdateResult {
            version: UPDATE_PROTOCOL_VERSION,
            id: request.id.clone(),
            op: UpdateOp::Check,
            ok: true,
            updates: UpdateEntries::default(),
            ..UpdateResult::default()
        };
        fs::write(
            bundle.join("control/result.json"),
            serde_json::to_vec(&result).unwrap(),
        )
        .unwrap();
        let got = read_result(&bundle, &request.id).unwrap().unwrap();
        assert_eq!(got, result);
        assert!(!bundle.join("control/request.json").exists());
        assert!(!bundle.join("control/result.json").exists());

        // A missing control directory and missing result are both None.
        assert!(
            read_result(&bundle.join("missing"), &request.id)
                .unwrap()
                .is_none()
        );
        assert!(read_result(&bundle, "not-a-request-id").is_err());
    }

    #[test]
    fn ensure_control_dir_repairs_a_restricted_existing_directory() {
        let (_dir, bundle) = bundle();
        ensure_control_dir(&bundle).unwrap();
        let control = bundle.join("control");
        fs::set_permissions(&control, fs::Permissions::from_mode(0o000)).unwrap();
        ensure_control_dir(&bundle).unwrap();
        let metadata = fs::symlink_metadata(&control).unwrap();
        assert!(metadata.is_dir());
        assert_eq!(metadata.permissions().mode() & 0o777, 0o700);
    }

    #[test]
    fn unexpected_directories_in_control_are_rejected_without_recursion() {
        let (_dir, bundle) = bundle();
        ensure_control_dir(&bundle).unwrap();
        let control = bundle.join("control");
        fs::create_dir(control.join("result.json")).unwrap();
        fs::create_dir(control.join("result.json/child")).unwrap();
        let request = request(UpdateOp::Check);
        let err = write_request(&bundle, &request).unwrap_err().to_string();
        assert!(
            err.contains("unexpected directory in update control"),
            "{err}"
        );
        assert!(control.join("result.json/child").is_dir());
        fs::remove_dir_all(control.join("result.json")).unwrap();

        fs::create_dir(control.join("request.json")).unwrap();
        let err = clear(&bundle).unwrap_err().to_string();
        assert!(
            err.contains("unexpected directory in update control"),
            "{err}"
        );
        assert!(control.join("request.json").is_dir());
    }

    #[test]
    fn read_result_sanitizes_guest_strings() {
        let (_dir, bundle) = bundle();
        ensure_control_dir(&bundle).unwrap();
        let id = "0123456789abcdef0123456789abcdef";
        let result = UpdateResult {
            id: id.into(),
            op: UpdateOp::Check,
            ok: true,
            error: Some("\x1b[31mfailed\x07\u{2028}".into()),
            messages: vec!["\x1b]0;title\x07hello".into()],
            ..UpdateResult::default()
        };
        fs::write(
            bundle.join("control/result.json"),
            serde_json::to_vec(&result).unwrap(),
        )
        .unwrap();
        let got = read_result(&bundle, id).unwrap().unwrap();
        assert_eq!(got.error.as_deref(), Some("[31mfailed"));
        assert_eq!(got.messages, vec!["]0;titlehello"]);
    }

    #[test]
    fn stale_result_ids_are_ignored_without_cleanup() {
        let (_dir, bundle) = bundle();
        let request = request(UpdateOp::Check);
        write_request(&bundle, &request).unwrap();
        let stale = UpdateResult {
            version: UPDATE_PROTOCOL_VERSION,
            id: "ffffffffffffffffffffffffffffffff".into(),
            op: UpdateOp::Check,
            ok: true,
            ..UpdateResult::default()
        };
        fs::write(
            bundle.join("control/result.json"),
            serde_json::to_vec(&stale).unwrap(),
        )
        .unwrap();
        assert!(read_result(&bundle, &request.id).unwrap().is_none());
        assert!(bundle.join("control/result.json").exists());
        assert!(bundle.join("control/request.json").exists());
    }

    #[test]
    fn too_large_or_malformed_results_are_errors() {
        let (_dir, bundle) = bundle();
        ensure_control_dir(&bundle).unwrap();
        let id = "0123456789abcdef0123456789abcdef";
        let result = UpdateResult {
            id: id.into(),
            ..UpdateResult::default()
        };
        let mut raw = serde_json::to_vec(&result).unwrap();
        assert!(read_result(&bundle, id).unwrap().is_none());
        fs::write(bundle.join("control/result.json"), &raw).unwrap();
        raw.extend(std::iter::repeat_n(b' ', MAX_RESULT_BYTES));
        fs::write(bundle.join("control/result.json"), &raw).unwrap();
        let err = read_result(&bundle, id).unwrap_err().to_string();
        assert!(err.contains("too large"), "{err}");

        fs::write(bundle.join("control/result.json"), b"{not json").unwrap();
        let err = read_result(&bundle, id).unwrap_err();
        assert!(format!("{err:#}").contains("failed to parse update result"));
    }

    #[test]
    fn symlinked_control_files_are_never_followed() {
        let (dir, bundle) = bundle();
        ensure_control_dir(&bundle).unwrap();
        let victim = dir.path().join("victim");
        fs::write(&victim, b"host").unwrap();
        std::os::unix::fs::symlink(&victim, bundle.join("control/result.json")).unwrap();
        let id = "0123456789abcdef0123456789abcdef";
        assert!(read_result(&bundle, id).unwrap().is_none());
        assert_eq!(fs::read(&victim).unwrap(), b"host");

        std::os::unix::fs::symlink(&victim, bundle.join("control/request.json")).unwrap();
        let request = request(UpdateOp::Check);
        write_request(&bundle, &request).unwrap();
        assert_eq!(fs::read(&victim).unwrap(), b"host");
        let metadata = fs::symlink_metadata(bundle.join("control/request.json")).unwrap();
        assert!(metadata.is_file() && !metadata.file_type().is_symlink());
    }

    #[test]
    fn helper_metadata_is_bounded_and_tolerates_bad_files() {
        let (dir, bundle) = bundle();
        assert!(read_helper(&bundle).unwrap().is_none());
        ensure_control_dir(&bundle).unwrap();
        let helper = HelperReady {
            version: UPDATE_HELPER_VERSION,
            plan_id: "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef".into(),
        };
        fs::write(
            bundle.join("control/helper.json"),
            serde_json::to_vec(&helper).unwrap(),
        )
        .unwrap();
        assert_eq!(read_helper(&bundle).unwrap(), Some(helper.clone()));

        // Helpers from an older implementation must not be treated as ready.
        let old = HelperReady {
            version: UPDATE_HELPER_VERSION - 1,
            plan_id: helper.plan_id.clone(),
        };
        fs::write(
            bundle.join("control/helper.json"),
            serde_json::to_vec(&old).unwrap(),
        )
        .unwrap();
        assert!(read_helper(&bundle).unwrap().is_none());

        for bad_plan in ["abc123", "plan-a", &helper.plan_id.to_uppercase()] {
            let bad = HelperReady {
                version: UPDATE_HELPER_VERSION,
                plan_id: bad_plan.into(),
            };
            fs::write(
                bundle.join("control/helper.json"),
                serde_json::to_vec(&bad).unwrap(),
            )
            .unwrap();
            assert!(read_helper(&bundle).unwrap().is_none(), "{bad_plan:?}");
        }
        fs::write(
            bundle.join("control/helper.json"),
            serde_json::to_vec(&helper).unwrap(),
        )
        .unwrap();

        fs::write(bundle.join("control/helper.json"), b"{broken").unwrap();
        assert!(read_helper(&bundle).unwrap().is_none());
        fs::write(
            bundle.join("control/helper.json"),
            vec![b'x'; MAX_HELPER_BYTES + 1],
        )
        .unwrap();
        assert!(read_helper(&bundle).unwrap().is_none());

        let victim = dir.path().join("victim");
        fs::write(&victim, b"host").unwrap();
        fs::remove_file(bundle.join("control/helper.json")).unwrap();
        std::os::unix::fs::symlink(&victim, bundle.join("control/helper.json")).unwrap();
        assert!(read_helper(&bundle).unwrap().is_none());
    }

    #[test]
    fn clear_removes_pending_files() {
        let (_dir, bundle) = bundle();
        write_request(&bundle, &request(UpdateOp::Check)).unwrap();
        fs::write(bundle.join("control/result.json"), b"{}").unwrap();
        clear(&bundle).unwrap();
        assert!(!bundle.join("control/request.json").exists());
        assert!(!bundle.join("control/result.json").exists());
        clear(&bundle.join("missing")).unwrap();
    }
}
