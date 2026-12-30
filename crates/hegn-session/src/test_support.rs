//! Shared helpers for unit tests.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// Write an executable `/bin/sh` script to `dir/name` and return its path.
///
/// The file is written by a short-lived helper process instead of this
/// process. In a parallel test binary another thread can `fork()` while the
/// script is still open for writing; the child inherits the writable fd until
/// it `exec`s, so a later `execve` of the script fails with `ETXTBSY`. Keeping
/// the writable fd out of the test process removes that race entirely.
pub(crate) fn write_script(dir: &Path, name: &str, body: &str) -> PathBuf {
    let path = dir.join(name);
    let mut child = Command::new("sh")
        .arg("-c")
        .arg("umask 077 && cat > \"$1\" && chmod 755 \"$1\"")
        .arg("sh")
        .arg(&path)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn script writer");
    {
        let mut stdin = child.stdin.take().expect("script writer stdin");
        stdin
            .write_all(format!("#!/bin/sh\n{body}").as_bytes())
            .expect("write script body");
    }
    let output = child.wait_with_output().expect("wait for script writer");
    assert!(
        output.status.success(),
        "failed to create script {}: {}",
        path.display(),
        String::from_utf8_lossy(&output.stderr)
    );
    path
}
