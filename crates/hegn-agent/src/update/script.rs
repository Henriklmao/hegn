//! Generated guest update helper and systemd unit.
//!
//! Only static plan values are interpolated. Every request read from the
//! control directory is validated with Python before use, and results are
//! written atomically without following symlinks.

use std::fmt::Write as _;

use hegn_config::Harness;
use hegn_shared::text::shell_quote_always as quote;

use super::plan::{HarnessManager, ToolchainCheck, UpdatePlan};
use super::protocol::UPDATE_HELPER_VERSION;
use crate::provision::helpers::package_helpers;

pub(super) fn render_systemd_unit() -> String {
    r#"[Unit]
Description=hegn guest update helper
After=hegn-mounts.service hegn-provision.service
Wants=hegn-mounts.service

[Service]
Type=simple
ExecStart=/usr/local/sbin/hegn-update --watch
Restart=always
RestartSec=2
StandardOutput=journal+console
StandardError=journal+console

[Install]
WantedBy=multi-user.target
"#
    .to_string()
}

pub(super) fn render_script(plan: &UpdatePlan) -> String {
    let mut script = String::new();
    let (harness_name, harness_command, manager, package, legacy_package, ignore_scripts) =
        match &plan.harness {
            Some(recipe) => {
                let (manager, package, legacy_package) = match recipe.manager {
                    HarnessManager::Npm {
                        package,
                        legacy_package,
                    } => ("npm", package, legacy_package.unwrap_or("")),
                    HarnessManager::Pip { package } => ("pip", package, ""),
                    HarnessManager::Manual => ("manual", "", ""),
                };
                (
                    recipe.harness.slug(),
                    recipe.command,
                    manager,
                    package.to_string(),
                    legacy_package.to_string(),
                    matches!(recipe.harness, Harness::Pi),
                )
            }
            None => ("", "", "none", String::new(), String::new(), false),
        };

    let _ = write!(
        script,
        r#"#!/bin/bash
set -u
export DEBIAN_FRONTEND=noninteractive
export PATH="/root/.local/bin:/usr/local/bin:$PATH"
CONTROL=/run/hegn/profile/control
STATE=/var/lib/hegn
RUNDIR=/run/hegn-update
PLAN_ID='{plan_id}'
HELPER_VERSION={helper_version}
HARNESS_NAME={harness_name}
HARNESS_COMMAND={harness_command}
HARNESS_MANAGER={manager}
HARNESS_PACKAGE={package}
HARNESS_LEGACY_PACKAGE={legacy_package}
HARNESS_IGNORE_SCRIPTS={ignore_scripts}
TOOLCHAIN_COUNT={toolchain_count}
EXCLUDE_PKG_RE='^linux-(image|headers|generic|modules|firmware|virtual|kvm|signed|hwe|lowlatency|oem|cloud|intel|raspi|aws|gcp|azure|oracle|ibm|riscv|nvidia|starfive|allwinner|tools|base|realtime|gke)(-|$)
^grub
^shim
^initramfs-tools
^systemd-boot'

"#,
        plan_id = plan.plan_id(),
        helper_version = UPDATE_HELPER_VERSION,
        harness_name = quote(harness_name),
        harness_command = quote(harness_command),
        manager = manager,
        package = quote(&package),
        legacy_package = quote(&legacy_package),
        ignore_scripts = u8::from(ignore_scripts),
        toolchain_count = plan.toolchains.len(),
    );

    script.push_str(SCRIPT_BASIC);
    script.push_str(package_helpers());
    script.push_str(SCRIPT_HELPERS);
    script.push_str(SCRIPT_HARNESS);
    script.push_str(SCRIPT_TOOLCHAIN_CHECKS);

    // Generated toolchain check calls.
    script.push_str("check_toolchains() {\n");
    if plan.toolchains.is_empty() {
        script.push_str("  :\n");
    }
    for recipe in &plan.toolchains {
        let func = match recipe.check {
            ToolchainCheck::Rustup => "check_toolchain_rustup",
            ToolchainCheck::Uv => "check_toolchain_uv",
            ToolchainCheck::NpmSvelte => "check_toolchain_svelte",
            ToolchainCheck::None => "check_toolchain_none",
        };
        let slug = quote(&recipe.slug);
        let _ = writeln!(script, "  {func} {slug}");
    }
    script.push_str("}\n\n");

    script.push_str(SCRIPT_OPERATIONS);
    script.push_str(SCRIPT_APPLY_HARNESS);
    script.push_str(SCRIPT_APPLY_PACKAGES);

    // Generated manual harness installer commands.
    script.push_str("run_manual_harness() {\n  (\n    set -e\n");
    if let Some(recipe) = &plan.harness
        && matches!(recipe.manager, HarnessManager::Manual)
    {
        for command in recipe.harness.install_commands() {
            let _ = writeln!(script, "    {command}");
        }
    }
    script.push_str("  )\n}\n\n");

    // Generated toolchain update commands, one subshell per recipe.
    for (index, recipe) in plan.toolchains.iter().enumerate() {
        let _ = writeln!(script, "apply_toolchain_{index}() {{");
        script.push_str("  (\n    set -e\n");
        for command in &recipe.commands {
            let _ = writeln!(script, "    {command}");
        }
        script.push_str("  )\n}\n\n");
    }
    script.push_str("apply_toolchains_step() {\n");
    if plan.toolchains.is_empty() {
        script.push_str("  return 0\n");
    }
    for (index, recipe) in plan.toolchains.iter().enumerate() {
        let slug = quote(&recipe.slug);
        let _ = write!(
            script,
            "  if ! apply_toolchain_{index}; then\n    APPLY_ERROR=$(printf 'toolchain %s update failed' {slug})\n    return 1\n  fi\n"
        );
    }
    script.push_str("  return 0\n}\n\n");

    script.push_str(SCRIPT_DO_APPLY);
    script.push_str(SCRIPT_DO_CHECK);
    script.push_str(SCRIPT_SYNC_THAW);
    script.push_str(SCRIPT_MAIN);
    script
}

const SCRIPT_BASIC: &str = r##"progress() {
  printf 'hegn-update: {"stage":"%s","category":"%s","status":"%s"}\n' "$1" "$2" "$3"
}

add_message() {
  local count
  count=$(wc -l < "$STATE/messages.txt" 2>/dev/null || echo 0)
  if [ "$count" -ge 20 ]; then
    return 0
  fi
  printf '%s\n' "$1" | tr '\r\n\t' '   ' | cut -c1-400 >> "$STATE/messages.txt"
}

reset_job_state() {
  printf '{}' > "$STATE/updates.json"
  : > "$STATE/messages.txt"
}

write_helper() {
  python3 - "$CONTROL" "$HELPER_VERSION" "$PLAN_ID" <<'PY'
import json, os, stat, sys
d, version, plan_id = sys.argv[1], int(sys.argv[2]), sys.argv[3]
raw = json.dumps({"version": version, "plan_id": plan_id}, separators=(",", ":")).encode()
dfd = os.open(d, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW | os.O_CLOEXEC)
try:
    try:
        st = os.stat("helper.json", dir_fd=dfd, follow_symlinks=False)
    except FileNotFoundError:
        st = None
    if st is not None and stat.S_ISDIR(st.st_mode):
        os.rmdir("helper.json", dir_fd=dfd)
    tmp = ".helper-%d.tmp" % os.getpid()
    try:
        os.unlink(tmp, dir_fd=dfd)
    except FileNotFoundError:
        pass
    fd = os.open(tmp, os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_NOFOLLOW, 0o600, dir_fd=dfd)
    with os.fdopen(fd, "wb") as f:
        f.write(raw)
        f.flush()
        os.fsync(f.fileno())
    os.rename(tmp, "helper.json", src_dir_fd=dfd, dst_dir_fd=dfd)
    os.fsync(dfd)
finally:
    os.close(dfd)
PY
}

read_request() {
  python3 - "$CONTROL" <<'PY'
import json, os, re, stat, sys
d = sys.argv[1]
dfd = None
try:
    dfd = os.open(d, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW | os.O_CLOEXEC)
    fd = os.open("request.json", os.O_RDONLY | os.O_NOFOLLOW | os.O_CLOEXEC, dir_fd=dfd)
except OSError:
    if dfd is not None:
        os.close(dfd)
    sys.exit(2)
try:
    is_file = stat.S_ISREG(os.fstat(fd).st_mode)
    if is_file:
        with os.fdopen(fd, "rb") as f:
            fd = -1
            raw = f.read(65537)
    else:
        raw = b""
finally:
    if fd >= 0:
        os.close(fd)
    os.close(dfd)
if not is_file or len(raw) > 65536:
    sys.exit(2)
try:
    req = json.loads(raw)
except Exception:
    sys.exit(2)
if not isinstance(req, dict):
    sys.exit(2)
allowed = {"version", "id", "op", "selection", "package_scope", "allow_major"}
if set(req.keys()) - allowed:
    sys.exit(2)
if req.get("version") != 1:
    sys.exit(2)
rid = req.get("id")
if not isinstance(rid, str) or not re.fullmatch(r"[0-9a-f]{32}", rid):
    sys.exit(2)
op = req.get("op")
if op not in ("check", "apply", "sync", "thaw"):
    sys.exit(2)
sel = req.get("selection", [])
if not isinstance(sel, list) or any(not isinstance(x, str) or x not in ("harness", "packages", "toolchains") for x in sel):
    sys.exit(2)
scope = req.get("package_scope", "all")
if scope not in ("security", "all"):
    sys.exit(2)
allow_major = req.get("allow_major", False)
if not isinstance(allow_major, bool):
    sys.exit(2)
seen = []
for item in sel:
    if item not in seen:
        seen.append(item)
print(rid)
print(op)
print(" ".join(seen))
print(scope)
print("1" if allow_major else "0")
PY
}

write_result() {
  python3 - "$CONTROL" "$STATE/updates.json" "$STATE/messages.txt" \
    "$1" "$2" "$3" "$4" "$5" "$6" <<'PY'
import json, os, stat, sys
d, updates_path, messages_path, rid, op, ok, error, rolled_back, applied = sys.argv[1:10]
try:
    with open(updates_path, encoding="utf-8") as f:
        updates = json.load(f)
    if not isinstance(updates, dict):
        updates = {}
except Exception:
    updates = {}
messages = []
try:
    with open(messages_path, encoding="utf-8", errors="replace") as f:
        for line in f:
            line = line.rstrip("\n")
            if not line:
                continue
            messages.append(line[:400])
            if len(messages) >= 20:
                break
except FileNotFoundError:
    pass
result = {
    "version": 1,
    "id": rid,
    "op": op,
    "ok": ok == "true",
    "error": None if error == "" else error[:512],
    "rolled_back": rolled_back == "true",
    "updates": updates,
    "applied": [x for x in applied.split() if x],
    "messages": messages,
}
raw = json.dumps(result, separators=(",", ":")).encode("utf-8")
if len(raw) > 64 * 1024:
    result["updates"] = {}
    result["messages"] = result["messages"][:5]
    raw = json.dumps(result, separators=(",", ":")).encode("utf-8")
dfd = os.open(d, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW | os.O_CLOEXEC)
try:
    try:
        st = os.stat("result.json", dir_fd=dfd, follow_symlinks=False)
    except FileNotFoundError:
        st = None
    if st is not None and stat.S_ISDIR(st.st_mode):
        os.rmdir("result.json", dir_fd=dfd)
    tmp = ".result-%d.tmp" % os.getpid()
    try:
        os.unlink(tmp, dir_fd=dfd)
    except FileNotFoundError:
        pass
    fd = os.open(tmp, os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_NOFOLLOW, 0o600, dir_fd=dfd)
    with os.fdopen(fd, "wb") as f:
        f.write(raw)
        f.flush()
        os.fsync(f.fileno())
    os.rename(tmp, "result.json", src_dir_fd=dfd, dst_dir_fd=dfd)
    os.fsync(dfd)
finally:
    os.close(dfd)
PY
}

"##;

const SCRIPT_HELPERS: &str = r##"hold_excluded_packages() {
  python3 - "$EXCLUDE_PKG_RE" <<'PY'
import re, subprocess, sys
patterns = [re.compile(line) for line in sys.argv[1].splitlines() if line]
try:
    out = subprocess.run(
        ["dpkg-query", "-W", "-f=${Package}\t${Status}\n"],
        capture_output=True,
        text=True,
        timeout=60,
    ).stdout
except Exception:
    out = ""
held = []
for line in out.splitlines():
    if "\t" not in line:
        continue
    pkg, status = line.split("\t", 1)
    if "install ok installed" not in status:
        continue
    if any(pattern.match(pkg) for pattern in patterns):
        held.append(pkg)
print("\n".join(sorted(set(held))))
PY
}

classify_apt() {
  python3 - "$STATE/updates.json" "$STATE/apt-sim.txt" "$STATE/apt-security.txt" "$STATE/apt-all.txt" "$EXCLUDE_PKG_RE" <<'PY'
import json, os, re, sys
updates_path, sim_path, sec_path, all_path, exclude_re = sys.argv[1:6]
try:
    lines = open(sim_path, encoding="utf-8", errors="replace").read().splitlines()
except OSError:
    lines = []
exclude = tuple(re.compile(line) for line in exclude_re.splitlines() if line)
name_re = re.compile(r"^[a-z0-9][a-z0-9+.:-]*$")
sec_re = re.compile(r"\([^)]*-security[^)]*\)")
found = {}
for line in lines:
    m = re.match(r"^Inst\s+(\S+)\s", line)
    if not m:
        continue
    pkg = m.group(1)
    if not name_re.match(pkg):
        continue
    if any(pattern.match(pkg) for pattern in exclude):
        continue
    found[pkg] = found.get(pkg, False) or bool(sec_re.search(line))
names = sorted(found)
sec_names = sorted(p for p, is_sec in found.items() if is_sec)
regular = len(names) - len(sec_names)
try:
    with open(updates_path, encoding="utf-8") as f:
        data = json.load(f)
    if not isinstance(data, dict):
        data = {}
except Exception:
    data = {}
data["packages"] = {"security": len(sec_names), "regular": regular, "names": names}
tmp = updates_path + ".tmp.%d" % os.getpid()
with open(tmp, "w", encoding="utf-8") as f:
    json.dump(data, f, separators=(",", ":"))
os.replace(tmp, updates_path)
with open(sec_path, "w", encoding="utf-8") as f:
    for name in sec_names:
        f.write(name + "\n")
with open(all_path, "w", encoding="utf-8") as f:
    for name in names:
        f.write(name + "\n")
PY
}

add_harness_json() {
  python3 - "$STATE/updates.json" "$1" "$2" "$3" "$4" <<'PY'
import json, os, sys
path, name, current, available, manual_only = sys.argv[1:6]
try:
    with open(path, encoding="utf-8") as f:
        data = json.load(f)
    if not isinstance(data, dict):
        data = {}
except Exception:
    data = {}
data.setdefault("harness", []).append({
    "name": name,
    "current": current,
    "available": available,
    "major": False,
    "manual_only": manual_only == "true",
})
tmp = path + ".tmp.%d" % os.getpid()
with open(tmp, "w", encoding="utf-8") as f:
    json.dump(data, f, separators=(",", ":"))
os.replace(tmp, path)
PY
}

add_toolchain_json() {
  python3 - "$STATE/updates.json" "$1" "$2" "$3" "$4" <<'PY'
import json, os, sys
path, slug, available, current, latest = sys.argv[1:6]
try:
    with open(path, encoding="utf-8") as f:
        data = json.load(f)
    if not isinstance(data, dict):
        data = {}
except Exception:
    data = {}
data.setdefault("toolchains", []).append({
    "slug": slug,
    "available": available == "true",
    "current": current or None,
    "latest": latest or None,
})
tmp = path + ".tmp.%d" % os.getpid()
with open(tmp, "w", encoding="utf-8") as f:
    json.dump(data, f, separators=(",", ":"))
os.replace(tmp, path)
PY
}

apt_lists_fresh() {
  [ -d /var/lib/apt/lists ] || return 1
  [ -n "$(find /var/lib/apt/lists -maxdepth 1 -type f -mmin -360 -print -quit 2>/dev/null)" ]
}

extract_version() {
  python3 -c 'import re,sys
text = sys.stdin.read()
m = re.search(r"v?(\d+\.\d+\.\d+(?:[-+][0-9A-Za-z.-]+)?)", text)
if m:
    print(m.group(1))
else:
    line = text.strip().splitlines()[0].strip() if text.strip() else ""
    print(line[:120])
'
}

valid_version() {
  python3 -c 'import re, sys
sys.exit(0 if re.fullmatch(r"[0-9]+(\.[0-9]+)*(-[0-9A-Za-z.-]+)?(\+[0-9A-Za-z.-]+)?", sys.argv[1]) else 1)
' "$1"
}

semver_requires_major() {
  python3 -c 'import re,sys
def parse(v):
    v = v.strip()
    if v[:1] == "v":
        v = v[1:]
    v = re.split(r"[-+]", v, maxsplit=1)[0]
    parts = v.split(".")
    if len(parts) != 3 or any(not p.isdigit() for p in parts):
        return None
    return tuple(int(p) for p in parts)
a, b = parse(sys.argv[1]), parse(sys.argv[2])
if a is None or b is None:
    print("true")
else:
    print("true" if b <= a or b[0] != a[0] else "false")
' "$1" "$2"
}

semver_not_newer() {
  python3 -c 'import re,sys
def parse(v):
    v = v.strip()
    if v[:1] == "v":
        v = v[1:]
    v = re.split(r"[-+]", v, maxsplit=1)[0]
    parts = v.split(".")
    if len(parts) != 3 or any(not p.isdigit() for p in parts):
        return None
    return tuple(int(p) for p in parts)
a, b = parse(sys.argv[1]), parse(sys.argv[2])
if a is None or b is None:
    print("unknown")
else:
    print("true" if b <= a else "false")
' "$1" "$2"
}

is_patch_update() {
  python3 -c 'import re,sys
def parse(v):
    v = v.strip()
    if v[:1] == "v":
        v = v[1:]
    v = re.split(r"[-+]", v, maxsplit=1)[0]
    parts = v.split(".")
    if len(parts) != 3 or any(not p.isdigit() for p in parts):
        return None
    return tuple(int(p) for p in parts)
a, b = parse(sys.argv[1]), parse(sys.argv[2])
if a is None or b is None:
    print("false")
else:
    print("true" if b[0] == a[0] and b[1] == a[1] and b[2] > a[2] else "false")
' "$1" "$2"
}

verify_harness_version() {
  python3 -c 'import re,sys
old, expected, new = sys.argv[1], sys.argv[2], sys.argv[3]
def parse(v):
    v = v.strip()
    if v[:1] == "v":
        v = v[1:]
    v = re.split(r"[-+]", v, maxsplit=1)[0]
    parts = v.split(".")
    if len(parts) != 3 or any(not p.isdigit() for p in parts):
        return None
    return tuple(int(p) for p in parts)
if not new:
    sys.exit(1)
if old and new == old:
    sys.exit(1)
po, pe, pn = parse(old), parse(expected), parse(new)
if po is not None and (pn is None or pn <= po):
    sys.exit(1)
if pe is not None and pn != pe:
    sys.exit(1)
sys.exit(0)
' "$1" "$2" "$3"
}

"##;

const SCRIPT_HARNESS: &str = r##"npm_package_version() {
  npm list -g --depth=0 --json 2>/dev/null | python3 -c 'import json,sys
try:
    data = json.load(sys.stdin)
    deps = data.get("dependencies", {})
    print(deps.get(sys.argv[1], {}).get("version", ""))
except Exception:
    pass
' "$1" 2>/dev/null || true
}

harness_current() {
  case "$HARNESS_MANAGER" in
    npm)
      local raw=""
      raw=$(npm_package_version "$HARNESS_PACKAGE")
      if [ -z "$raw" ] && [ -n "${HARNESS_LEGACY_PACKAGE:-}" ]; then
        raw=$(npm_package_version "$HARNESS_LEGACY_PACKAGE")
      fi
      if [ -z "$raw" ] && command -v "$HARNESS_COMMAND" >/dev/null 2>&1; then
        raw=$("$HARNESS_COMMAND" --version 2>/dev/null | extract_version || true)
      fi
      printf '%s' "$raw"
      ;;
    pip)
      local raw=""
      raw=$(python3 -m pip show "$HARNESS_PACKAGE" 2>/dev/null | python3 -c 'import sys
for line in sys.stdin:
    if line.lower().startswith("version:"):
        print(line.split(":", 1)[1].strip())
        break
' 2>/dev/null || true)
      if [ -z "$raw" ] && command -v "$HARNESS_COMMAND" >/dev/null 2>&1; then
        raw=$("$HARNESS_COMMAND" --version 2>/dev/null | extract_version || true)
      fi
      printf '%s' "$raw"
      ;;
    manual)
      if command -v "$HARNESS_COMMAND" >/dev/null 2>&1; then
        "$HARNESS_COMMAND" --version 2>/dev/null | extract_version || true
      fi
      ;;
    *) printf '' ;;
  esac
}

harness_latest() {
  case "$HARNESS_MANAGER" in
    npm)
      npm view "$HARNESS_PACKAGE" version 2>/dev/null | python3 -c 'import sys
text = sys.stdin.read().strip().strip("\"\x27")
print(text.splitlines()[0].strip() if text else "")
' 2>/dev/null || true
      ;;
    pip)
      curl -fsSL --proto '=https' --proto-redir '=https' --retry 3 \
        "https://pypi.org/pypi/${HARNESS_PACKAGE}/json" 2>/dev/null \
        | python3 -c 'import json,sys; print(json.load(sys.stdin)["info"]["version"])' 2>/dev/null || true
      ;;
    manual) printf 'installer' ;;
    *) printf '' ;;
  esac
}

check_harness() {
  if [ "$HARNESS_MANAGER" = "none" ]; then
    return 0
  fi
  local current latest manual_only=false available=""
  current=$(harness_current)
  if [ "$HARNESS_MANAGER" = "manual" ]; then
    latest="installer"
    manual_only=true
  else
    latest=$(harness_latest)
  fi
  if [ -n "$latest" ] && [ "$latest" != "$current" ]; then
    available="$latest"
  fi
  add_harness_json "$HARNESS_NAME" "$current" "$available" "$manual_only"
  if [ -z "$latest" ]; then
    add_message "harness version lookup failed"
  fi
}

"##;

const SCRIPT_TOOLCHAIN_CHECKS: &str = r##"check_toolchain_rustup() {
  local slug="$1" current="" latest="" available=false raw=""
  raw=$(rustup check 2>/dev/null || true)
  printf '%s\n' "$raw" > "$STATE/toolchain-out.txt"
  local parsed
  parsed=$(python3 - "$STATE/toolchain-out.txt" <<'PY'
import re, sys
text = open(sys.argv[1], encoding="utf-8", errors="replace").read()
avail = "Update available" in text
versions = re.findall(r"\b\d+\.\d+\.\d+\b", text)
current = ""
latest = ""
if avail:
    m = re.search(r"(\d+\.\d+\.\d+)\s*->\s*(\d+\.\d+\.\d+)", text)
    if m:
        current, latest = m.group(1), m.group(2)
    elif versions:
        latest = versions[-1]
print("true" if avail else "false")
print(current)
print(latest)
PY
)
  { IFS= read -r available; IFS= read -r current; IFS= read -r latest; } <<< "$parsed"
  add_toolchain_json "$slug" "$available" "$current" "$latest"
}

check_toolchain_uv() {
  local slug="$1" current="" latest="" available=false
  if command -v uv >/dev/null 2>&1; then
    current=$(uv --version 2>/dev/null | extract_version || true)
  fi
  latest=$(curl -fsSL --proto '=https' --proto-redir '=https' --retry 3 \
    -H 'Accept: application/vnd.github+json' \
    https://api.github.com/repos/astral-sh/uv/releases/latest 2>/dev/null \
    | python3 -c 'import json,sys
try:
    tag = json.load(sys.stdin).get("tag_name", "")
    print(tag[1:] if tag.startswith("v") else tag)
except Exception:
    print("")
' 2>/dev/null || true)
  if [ -n "$current" ] && [ -n "$latest" ] && [ "$current" != "$latest" ]; then
    available=true
  fi
  add_toolchain_json "$slug" "$available" "$current" "$latest"
}

check_toolchain_svelte() {
  local slug="$1" current="" latest="" available=false
  if command -v sv >/dev/null 2>&1; then
    current=$(sv --version 2>/dev/null | extract_version || true)
  fi
  if [ -z "$current" ]; then
    current=$(npm list -g --depth=0 --json 2>/dev/null | python3 -c 'import json,sys
try:
    print(json.load(sys.stdin).get("dependencies", {}).get("sv", {}).get("version", ""))
except Exception:
    pass
' 2>/dev/null || true)
  fi
  latest=$(npm view sv version 2>/dev/null | python3 -c 'import sys
text = sys.stdin.read().strip().strip("\"\x27")
print(text.splitlines()[0].strip() if text else "")
' 2>/dev/null || true)
  if [ -n "$latest" ] && [ "$latest" != "$current" ]; then
    available=true
  fi
  add_toolchain_json "$slug" "$available" "$current" "$latest"
}

check_toolchain_none() {
  add_toolchain_json "$1" true "" ""
}

"##;

const SCRIPT_OPERATIONS: &str = r##"has_category() {
  case " ${REQ_SELECTION:-} " in
    *" $1 "*) return 0 ;;
    *) return 1 ;;
  esac
}

handle_request() {
  if [ -L "$CONTROL/request.json" ] || [ ! -f "$CONTROL/request.json" ]; then
    rm -f -- "$CONTROL/request.json" 2>/dev/null || true
    return 0
  fi
  local parsed
  if ! parsed=$(read_request); then
    rm -f -- "$CONTROL/request.json" 2>/dev/null || true
    return 0
  fi
  { IFS= read -r REQ_ID; IFS= read -r REQ_OP; IFS= read -r REQ_SELECTION; IFS= read -r REQ_SCOPE; IFS= read -r REQ_ALLOW_MAJOR; } <<< "$parsed"
  if [ -z "${REQ_ID:-}" ]; then
    rm -f -- "$CONTROL/request.json" 2>/dev/null || true
    return 0
  fi
  if [ -f "$RUNDIR/last-id" ] && grep -Fxq -- "$REQ_ID" "$RUNDIR/last-id" 2>/dev/null; then
    rm -f -- "$CONTROL/request.json" 2>/dev/null || true
    return 0
  fi
  {
    cat "$RUNDIR/last-id" 2>/dev/null || true
    printf '%s\n' "$REQ_ID"
  } | grep -E '^[0-9a-f]{32}$' | tail -n 8 > "$RUNDIR/last-id.new"
  mv -f -- "$RUNDIR/last-id.new" "$RUNDIR/last-id" 2>/dev/null || rm -f -- "$RUNDIR/last-id.new"
  case "$REQ_OP" in
    check) do_check ;;
    apply) do_apply ;;
    sync) do_sync ;;
    thaw) do_thaw ;;
  esac
}

"##;

const SCRIPT_APPLY_HARNESS: &str = r##"apply_harness_step() {
  if [ "$HARNESS_MANAGER" = "none" ]; then
    return 0
  fi
  local current latest needs_major verify="" rolled_back=false rollback_package="$HARNESS_PACKAGE"
  current=$(harness_current)
  if [ "$HARNESS_MANAGER" = "manual" ]; then
    latest="installer"
  else
    latest=$(harness_latest)
  fi
  if [ -z "$latest" ]; then
    add_message "harness version lookup failed"
    APPLY_ERROR="harness version lookup failed"
    return 1
  fi
  if [ "$HARNESS_MANAGER" = "manual" ]; then
    if [ "${REQ_SCOPE:-all}" = "security" ]; then
      add_message "manual harness update skipped for security-only scope"
      return 0
    fi
  else
    if [ "$latest" = "$current" ]; then
      add_message "harness already up to date"
      return 0
    fi
    if ! valid_version "$latest"; then
      add_message "harness version lookup returned an invalid version; skipping update"
      return 0
    fi
    if [ "$(semver_not_newer "$current" "$latest")" = "true" ]; then
      add_message "harness update is not newer; skipping update"
      return 0
    fi
    if [ "${REQ_SCOPE:-all}" = "security" ]; then
      if [ "$(is_patch_update "$current" "$latest")" != "true" ]; then
        add_message "harness update skipped for security-only scope: patch updates only"
        return 0
      fi
    else
      needs_major=$(semver_requires_major "$current" "$latest")
      if [ "$needs_major" = "true" ] && [ "${REQ_ALLOW_MAJOR:-0}" != "1" ]; then
        add_message "harness update requires major opt-in"
        return 0
      fi
    fi
  fi
  local npm_flags=(--global --force --no-fund --no-audit)
  if [ "${HARNESS_IGNORE_SCRIPTS:-0}" = "1" ]; then
    npm_flags+=(--ignore-scripts)
  fi
  if [ "$HARNESS_MANAGER" = "npm" ] && [ -n "${HARNESS_LEGACY_PACKAGE:-}" ]; then
    if [ -z "$(npm_package_version "$HARNESS_PACKAGE")" ] && [ -n "$(npm_package_version "$HARNESS_LEGACY_PACKAGE")" ]; then
      rollback_package="$HARNESS_LEGACY_PACKAGE"
    fi
  fi
  case "$HARNESS_MANAGER" in
    npm)
      if ! npm install "${npm_flags[@]}" "${HARNESS_PACKAGE}@${latest}" >/dev/null 2>&1; then
        APPLY_ERROR="harness update failed"
        return 1
      fi
      if [ -n "${HARNESS_LEGACY_PACKAGE:-}" ] && [ -n "$(npm_package_version "$HARNESS_LEGACY_PACKAGE")" ]; then
        if npm uninstall --global --no-fund --no-audit "$HARNESS_LEGACY_PACKAGE" >/dev/null 2>&1; then
          npm rebuild --global "$HARNESS_PACKAGE" >/dev/null 2>&1 || \
            npm install "${npm_flags[@]}" "${HARNESS_PACKAGE}@${latest}" >/dev/null 2>&1 || true
        fi
      fi
      ;;
    pip)
      if ! python3 -m pip install --upgrade "${HARNESS_PACKAGE}==${latest}" >/dev/null 2>&1; then
        APPLY_ERROR="harness update failed"
        return 1
      fi
      ;;
    manual)
      if ! run_manual_harness; then
        APPLY_ERROR="harness update failed"
        return 1
      fi
      ;;
  esac
  if command -v "$HARNESS_COMMAND" >/dev/null 2>&1; then
    if "$HARNESS_COMMAND" --version >/dev/null 2>&1; then
      verify=$(harness_current)
    fi
  fi
  if ! verify_harness_version "$current" "$latest" "$verify"; then
    case "$HARNESS_MANAGER" in
      npm)
        if [ "$rollback_package" != "$HARNESS_PACKAGE" ]; then
          npm uninstall --global --no-fund --no-audit "$HARNESS_PACKAGE" >/dev/null 2>&1 || true
        fi
        if [ -n "$current" ] && npm install "${npm_flags[@]}" "${rollback_package}@${current}" >/dev/null 2>&1; then
          rolled_back=true
        fi
        ;;
      pip)
        if [ -n "$current" ] && python3 -m pip install --upgrade "${HARNESS_PACKAGE}==${current}" >/dev/null 2>&1; then
          rolled_back=true
        fi
        ;;
    esac
    if [ "$rolled_back" = "true" ]; then
      APPLY_ROLLED_BACK=true
      add_message "harness update failed; rolled back to previous version"
    else
      add_message "harness update verification failed"
    fi
    APPLY_ERROR="harness update verification failed"
    return 2
  fi
  HARNESS_APPLIED=true
  return 0
}

"##;

const SCRIPT_APPLY_PACKAGES: &str = r##"apply_packages_step() {
  if ! apt_lists_fresh; then
    if ! apt_network_ready || ! apt_update; then
      APPLY_ERROR="offline"
      return 1
    fi
  fi
  # Hold installed kernel/boot packages so a transitive dependency cannot
  # upgrade them; the guest kernel always comes from the host. Best effort:
  # if apt-mark is unavailable the classify filter still excludes them.
  local held hold_pkg
  local hold_pkgs=()
  held=$(hold_excluded_packages 2>/dev/null || true)
  while IFS= read -r hold_pkg; do
    [ -n "$hold_pkg" ] || continue
    case "$hold_pkg" in
      *[!a-z0-9+.:_-]*) continue ;;
    esac
    hold_pkgs+=("$hold_pkg")
  done <<< "$held"
  if [ "${#hold_pkgs[@]}" -gt 0 ]; then
    apt-mark hold "${hold_pkgs[@]}" >/dev/null 2>&1 || true
  fi
  if ! apt-get -o Acquire::Retries=5 -o DPkg::Lock::Timeout=300 -s upgrade > "$STATE/apt-sim.txt" 2>/dev/null; then
    APPLY_ERROR="offline"
    return 1
  fi
  classify_apt
  local list="$STATE/apt-all.txt"
  if [ "${REQ_SCOPE:-all}" = "security" ]; then
    list="$STATE/apt-security.txt"
  fi
  local pkgs=()
  local pkg
  while IFS= read -r pkg; do
    [ -n "$pkg" ] || continue
    case "$pkg" in
      *[!a-z0-9+.:_-]*) continue ;;
    esac
    pkgs+=("$pkg")
  done < "$list"
  if [ "${#pkgs[@]}" -eq 0 ]; then
    add_message "no package updates"
    apt-get clean >/dev/null 2>&1 || true
    return 0
  fi
  if ! apt_install --only-upgrade "${pkgs[@]}"; then
    apt-get clean >/dev/null 2>&1 || true
    APPLY_ERROR="package upgrade failed"
    return 1
  fi
  apt-get clean >/dev/null 2>&1 || true
  PACKAGES_APPLIED=true
  return 0
}

"##;

const SCRIPT_DO_APPLY: &str = r##"do_apply() {
  reset_job_state
  local ok=true error="" rolled_back=false applied=""
  APPLY_ERROR=""
  APPLY_ROLLED_BACK=false
  HARNESS_APPLIED=false
  PACKAGES_APPLIED=false
  if [ "$ok" = "true" ] && has_category harness; then
    progress apply harness start
    if [ "$HARNESS_MANAGER" != "none" ]; then
      if apply_harness_step; then
        if [ "$HARNESS_APPLIED" = "true" ]; then
          applied="$applied harness"
        fi
      else
        ok=false
        error="${APPLY_ERROR:-harness update failed}"
        if [ "$APPLY_ROLLED_BACK" = "true" ]; then
          rolled_back=true
        fi
      fi
    fi
    progress apply harness done
  fi
  if [ "$ok" = "true" ] && has_category packages; then
    progress apply packages start
    if apply_packages_step; then
      if [ "$PACKAGES_APPLIED" = "true" ]; then
        applied="$applied packages"
      fi
    else
      ok=false
      error="${APPLY_ERROR:-package upgrade failed}"
    fi
    progress apply packages done
  fi
  if [ "$ok" = "true" ] && has_category toolchains && [ "$TOOLCHAIN_COUNT" -gt 0 ]; then
    progress apply toolchains start
    if apply_toolchains_step; then
      applied="$applied toolchains"
    else
      ok=false
      error="${APPLY_ERROR:-toolchain update failed}"
    fi
    progress apply toolchains done
  fi
  if [ "$ok" = "true" ] && [ -z "$applied" ]; then
    add_message "nothing to apply"
  fi
  write_result "$REQ_ID" apply "$ok" "$error" "$rolled_back" "$applied"
}

"##;

const SCRIPT_DO_CHECK: &str = r##"do_check() {
  reset_job_state
  local ok=true error=""
  progress check packages start
  if ! apt_lists_fresh; then
    if ! apt_network_ready || ! apt_update; then
      ok=false
      error="offline"
      add_message "offline: apt update failed"
    fi
  fi
  if [ "$ok" = "true" ]; then
    if ! apt-get -o Acquire::Retries=5 -o DPkg::Lock::Timeout=300 -s upgrade > "$STATE/apt-sim.txt" 2>/dev/null; then
      ok=false
      error="offline"
      add_message "offline: apt simulation failed"
    else
      classify_apt
    fi
  fi
  progress check packages done
  if [ "$ok" = "true" ] && [ "$HARNESS_MANAGER" != "none" ]; then
    progress check harness start
    check_harness
    progress check harness done
  fi
  if [ "$ok" = "true" ]; then
    progress check toolchains start
    check_toolchains
    progress check toolchains done
  fi
  if [ "$ok" = "true" ]; then
    write_result "$REQ_ID" check true "" false ""
  else
    write_result "$REQ_ID" check false "$error" false ""
  fi
}

"##;

const SCRIPT_SYNC_THAW: &str = r##"stop_watchdog() {
  local watchdog=""
  if [ -f "$RUNDIR/watchdog.pid" ]; then
    watchdog=$(cat "$RUNDIR/watchdog.pid" 2>/dev/null || true)
    if [ -n "$watchdog" ]; then
      kill -TERM "$watchdog" 2>/dev/null || true
      local attempt=0
      while [ "$attempt" -lt 5 ] && kill -0 "$watchdog" 2>/dev/null; do
        sleep 0.1
        attempt=$((attempt + 1))
      done
      if kill -0 "$watchdog" 2>/dev/null; then
        kill -KILL "$watchdog" 2>/dev/null || true
      fi
    fi
    rm -f -- "$RUNDIR/watchdog.pid"
  fi
}

do_sync() {
  reset_job_state
  local ok=true error=""
  if ! sync; then
    ok=false
    error="sync failed"
  fi
  if [ "$ok" = "true" ]; then
    ( sleep 60; fsfreeze --unfreeze / ) 9>&- &
    echo $! > "$RUNDIR/watchdog.pid"
    if ! fsfreeze --freeze /; then
      stop_watchdog
      ok=false
      error="fsfreeze failed"
    fi
  fi
  write_result "$REQ_ID" sync "$ok" "$error" false ""
}

do_thaw() {
  local ok=true error=""
  stop_watchdog
  if ! fsfreeze --unfreeze /; then
    ok=false
    error="fsfreeze thaw failed"
  fi
  if [ "$ok" = "true" ]; then
    reset_job_state
  fi
  write_result "$REQ_ID" thaw "$ok" "$error" false ""
}

"##;

const SCRIPT_MAIN: &str = r##"fsfreeze --unfreeze / >/dev/null 2>&1 || true
if [ -L "$CONTROL" ] || { [ -e "$CONTROL" ] && [ ! -d "$CONTROL" ]; }; then
  rm -f -- "$CONTROL" 2>/dev/null || true
fi
mkdir -p "$CONTROL" "$STATE" "$RUNDIR"
chmod 0700 "$STATE" "$RUNDIR" 2>/dev/null || true
reset_job_state
if ! write_helper; then
  echo "hegn-update: failed to write helper metadata" >&2
  exit 1
fi
if [ "${1:-}" = "--watch" ]; then
  while true; do
    (
      exec 9>"$RUNDIR/update.lock"
      if flock -n 9; then
        if [ -e "$CONTROL/request.json" ] || [ -L "$CONTROL/request.json" ]; then
          handle_request
        fi
      fi
    )
    sleep 2
  done
fi
"##;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::profile::ProfileStore;
    use crate::update::control::read_result;
    use crate::update::protocol::{UpdateOp, UpdateRequest};
    use hegn_config::vm::VmConfig;
    use hegn_config::{Config, Harness};

    fn config(dir: &std::path::Path) -> Config {
        let config = Config {
            profiles_dir: dir.join("profiles"),
            vms_dir: dir.join("vms"),
            projects_root: dir.join("projects"),
            ..Config::default()
        };
        std::fs::create_dir_all(&config.profiles_dir).unwrap();
        config
    }

    fn vm(harness: Option<Harness>, profiles: &[&str]) -> VmConfig {
        VmConfig {
            name: "demo".into(),
            harness,
            profiles: profiles.iter().map(|slug| slug.to_string()).collect(),
            ..VmConfig::default()
        }
    }

    fn assert_bash_syntax(label: &str, script: &str) {
        let output = std::process::Command::new("bash")
            .arg("-n")
            .arg("-c")
            .arg(script)
            .output()
            .expect("bash is required for the update script");
        assert!(
            output.status.success(),
            "{label}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    #[test]
    fn script_exposes_required_markers_and_static_helpers() {
        let dir = tempfile::tempdir().unwrap();
        let config = config(dir.path());
        let plan = UpdatePlan::for_vm(&config, &vm(Some(Harness::Opencode), &["rust"])).unwrap();
        let script = plan.script();

        assert!(script.starts_with("#!/bin/bash\n"), "{script}");
        assert!(script.contains(&format!("PLAN_ID='{}'", plan.plan_id())));
        assert!(script.contains(&format!("HELPER_VERSION={UPDATE_HELPER_VERSION}")));
        assert!(script.contains("CONTROL=/run/hegn/profile/control"));
        assert!(script.contains("STATE=/var/lib/hegn"));
        assert!(script.contains("RUNDIR=/run/hegn-update"));
        assert!(script.contains("helper.json"));
        assert!(script.contains("hegn-update:"));
        assert!(script.contains("fsfreeze --freeze /"));
        assert!(script.contains("fsfreeze --unfreeze /"));
        assert!(!script.contains("fsfreeze --thaw"));
        assert!(script.contains("sleep 60"));
        assert!(script.contains("$RUNDIR/watchdog.pid"));
        assert!(script.contains("$RUNDIR/last-id"));
        assert!(script.contains("tail -n 8"));
        assert!(script.contains("flock -n 9"));
        assert!(script.contains("$RUNDIR/update.lock"));
        assert!(script.contains("9>&-"));
        assert!(!script.contains("freeze-watchdog.pid"));
        assert!(!script.contains("update-last-id"));
        assert!(!script.contains("/var/lib/hegn/update.lock"));
        assert!(!script.contains("shutil"));
        assert!(script.contains("HARNESS_IGNORE_SCRIPTS=0"));
        assert!(script.contains("valid_version"));
        assert!(script.contains("semver_not_newer"));
        assert!(script.contains("is_patch_update"));
        assert!(script.contains("--only-upgrade"));
        assert!(script.contains("DPkg::Lock::Timeout=300"));
        assert!(script.contains("apt_network_ready"));
        assert!(script.contains("apt_update"));
        assert!(script.contains("apt_install"));
        assert!(script.contains("Acquire::ForceIPv4"));
        assert!(script.contains(
            "^linux-(image|headers|generic|modules|firmware|virtual|kvm|signed|hwe|lowlatency|oem|cloud|intel|raspi|aws|gcp|azure|oracle|ibm|riscv|nvidia|starfive|allwinner|tools|base|realtime|gke)(-|$)"
        ));
        assert!(script.contains("^grub"));
        assert!(script.contains("^shim"));
        assert!(script.contains("^initramfs-tools"));
        assert!(script.contains("^systemd-boot"));
        assert!(script.contains("hold_excluded_packages"));
        assert!(script.contains("apt-mark hold"));
        assert!(script.contains("install ok installed"));
        assert!(script.contains("-security"));
        assert!(!script.contains("\"-security\" in line"));
        assert!(!script.contains("autoremove"));
        assert!(script.contains("rustup update stable"));
        assert!(script.contains("HARNESS_PACKAGE='@opencode/cli'"));
        assert!(script.contains("HARNESS_LEGACY_PACKAGE='opencode-ai'"));
        assert!(!script.contains("request.json\":"));
    }

    #[test]
    fn opencode_detects_legacy_package_version_until_new_package_is_installed() {
        let dir = tempfile::tempdir().unwrap();
        let config = config(dir.path());
        let plan = UpdatePlan::for_vm(&config, &vm(Some(Harness::Opencode), &[])).unwrap();
        let script = plan.script();
        let main_index = script.find("if [ -L \"$CONTROL\" ]").unwrap();
        let defs_path = dir.path().join("defs.sh");
        std::fs::write(&defs_path, &script[..main_index]).unwrap();

        let bin_dir = dir.path().join("bin");
        std::fs::create_dir(&bin_dir).unwrap();
        let npm = bin_dir.join("npm");
        std::fs::write(
            &npm,
            "#!/bin/bash\n\
             if [ \"${1:-}\" = list ]; then\n\
               printf '%s\\n' \"$FAKE_NPM_LIST\"\n\
               exit 0\n\
             fi\n\
             exit 1\n",
        )
        .unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&npm, std::fs::Permissions::from_mode(0o755)).unwrap();
        let path = format!(
            "{}:{}",
            bin_dir.display(),
            std::env::var("PATH").unwrap_or_default()
        );
        for (listing, expected) in [
            (
                r#"{"dependencies":{"opencode-ai":{"version":"1.19.6"}}}"#,
                "1.19.6",
            ),
            (
                r#"{"dependencies":{"@opencode/cli":{"version":"2.7.0"},"opencode-ai":{"version":"1.19.6"}}}"#,
                "2.7.0",
            ),
        ] {
            let output = std::process::Command::new("bash")
                .arg("-c")
                .arg(format!(
                    // The generated script prepends /usr/local/bin to PATH;
                    // restore the fake-bin-first PATH after sourcing so a
                    // runner npm cannot shadow the fake one.
                    "set -eu; source {}; PATH=\"$FAKE_NPM_PATH\"; export PATH; harness_current",
                    defs_path.display()
                ))
                .env("PATH", &path)
                .env("FAKE_NPM_PATH", &path)
                .env("FAKE_NPM_LIST", listing)
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
            assert_eq!(String::from_utf8_lossy(&output.stdout), expected);
        }
    }

    #[test]
    fn pi_harness_installs_and_rolls_back_with_ignore_scripts() {
        let dir = tempfile::tempdir().unwrap();
        let config = config(dir.path());
        let plan = UpdatePlan::for_vm(&config, &vm(Some(Harness::Pi), &[])).unwrap();
        let script = plan.script();
        assert!(script.contains("HARNESS_IGNORE_SCRIPTS=1"), "{script}");
        assert!(script.contains("npm_flags+=(--ignore-scripts)"), "{script}");
        assert!(
            script.contains(r#"npm install "${npm_flags[@]}" "${HARNESS_PACKAGE}@${latest}""#),
            "{script}"
        );
        assert!(
            script.contains(r#"npm install "${npm_flags[@]}" "${rollback_package}@${current}""#),
            "{script}"
        );
        assert_bash_syntax("pi", &script);
    }

    #[test]
    fn prime_agent_uses_private_installer_and_skips_security_scope() {
        let dir = tempfile::tempdir().unwrap();
        let config = config(dir.path());
        let plan = UpdatePlan::for_vm(&config, &vm(Some(Harness::PrimeAgent), &[])).unwrap();
        let script = plan.script();
        assert!(
            script.contains("install -d -m 0700 /var/lib/hegn"),
            "{script}"
        );
        assert!(script.contains("/var/lib/hegn/prime-agent.sh"), "{script}");
        assert!(!script.contains("/tmp/hegn-prime-agent.sh"), "{script}");
        assert!(
            script.contains("manual harness update skipped for security-only scope"),
            "{script}"
        );
        assert_bash_syntax("prime-agent", &script);
    }

    #[test]
    fn harness_policy_helpers_reject_downgrades_and_invalid_versions() {
        let dir = tempfile::tempdir().unwrap();
        let config = config(dir.path());
        let plan = UpdatePlan::for_vm(&config, &vm(Some(Harness::Opencode), &[])).unwrap();
        let script = plan.script();
        let main_index = script.find("if [ -L \"$CONTROL\" ]").unwrap();
        let defs_path = dir.path().join("defs.sh");
        std::fs::write(&defs_path, &script[..main_index]).unwrap();
        let output = std::process::Command::new("bash")
            .arg("-c")
            .arg(format!(
                r#"set -eu
source {}
valid_version 1.2.3
valid_version 1.2.3-rc.1+build
! valid_version '1.2.3;id'
! valid_version 'not-a-version'
[ "$(semver_requires_major 1.2.3 1.2.4)" = false ]
[ "$(semver_requires_major 1.2.3 1.3.0)" = false ]
[ "$(semver_requires_major 1.2.3 2.0.0)" = true ]
[ "$(semver_requires_major 2.0.0 1.9.9)" = true ]
[ "$(semver_requires_major 1.2.3 1.2.3)" = true ]
[ "$(semver_requires_major unknown 1.2.4)" = true ]
[ "$(semver_not_newer 1.2.3 1.2.4)" = false ]
[ "$(semver_not_newer 1.2.3 1.2.3)" = true ]
[ "$(semver_not_newer 1.2.3 1.2.2)" = true ]
[ "$(semver_not_newer 1.2.3 1.3.0)" = false ]
[ "$(is_patch_update 1.2.3 1.2.4)" = true ]
[ "$(is_patch_update 1.2.3 1.3.0)" = false ]
[ "$(is_patch_update 1.2.3 2.0.0)" = false ]
[ "$(is_patch_update 1.2.3 1.2.3)" = false ]
[ "$(is_patch_update nope 1.2.4)" = false ]
verify_harness_version 1.2.3 1.2.4 1.2.4
! verify_harness_version 1.2.3 1.2.4 1.2.3
! verify_harness_version 1.2.3 1.2.4 1.2.2
! verify_harness_version 1.2.3 1.2.4 1.3.0
echo policy-ok
"#,
                defs_path.display()
            ))
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(String::from_utf8_lossy(&output.stdout).contains("policy-ok"));
    }

    #[test]
    fn replay_ring_blocks_recent_ids_and_evicts_old_ones() {
        let dir = tempfile::tempdir().unwrap();
        let config = config(dir.path());
        let plan = UpdatePlan::for_vm(&config, &vm(Some(Harness::Opencode), &[])).unwrap();
        let script = plan.script();
        let control_dir = dir.path().join("bundle/control");
        let state_dir = dir.path().join("state");
        let run_dir = dir.path().join("run");
        let script = script
            .replace(
                "CONTROL=/run/hegn/profile/control",
                &format!("CONTROL={}", control_dir.display()),
            )
            .replace(
                "STATE=/var/lib/hegn",
                &format!("STATE={}", state_dir.display()),
            )
            .replace(
                "RUNDIR=/run/hegn-update",
                &format!("RUNDIR={}", run_dir.display()),
            );
        let main_index = script.find("if [ -L \"$CONTROL\" ]").unwrap();
        let defs_path = dir.path().join("defs.sh");
        std::fs::write(&defs_path, &script[..main_index]).unwrap();
        let output = std::process::Command::new("bash")
            .arg("-c")
            .arg(format!(
                r#"set -eu
source {}
mkdir -p "$CONTROL" "$STATE" "$RUNDIR"
OUT="$STATE/seen"
: > "$OUT"
do_check() {{ printf '%s\n' "$REQ_ID" >> "$OUT"; }}
write_result() {{ :; }}
run_id() {{
  printf '{{"version":1,"id":"%s","op":"check","selection":[],"package_scope":"all","allow_major":false}}' "$1" > "$CONTROL/request.json"
  handle_request
}}
id() {{ printf '%032d' "$1"; }}
run_id "$(id 1)"
run_id "$(id 2)"
run_id "$(id 1)"
for n in 3 4 5 6 7 8 9; do run_id "$(id "$n")"; done
run_id "$(id 1)"
[ "$(wc -l < "$OUT")" -eq 10 ]
[ "$(wc -l < "$RUNDIR/last-id")" -eq 8 ]
[ -f "$RUNDIR/last-id" ]
echo ring-ok
"#,
                defs_path.display()
            ))
            .env("CONTROL", &control_dir)
            .env("STATE", &state_dir)
            .env("RUNDIR", &run_dir)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(String::from_utf8_lossy(&output.stdout).contains("ring-ok"));
        let seen = std::fs::read_to_string(dir.path().join("state/seen")).unwrap();
        let ids: Vec<&str> = seen.lines().collect();
        assert_eq!(ids.len(), 10, "{seen}");
        assert_eq!(ids[0], "00000000000000000000000000000001");
        assert_eq!(ids[9], ids[0], "id 1 must be accepted again after eviction");
    }

    #[test]
    fn script_never_interpolates_runtime_request_values() {
        let dir = tempfile::tempdir().unwrap();
        let config = config(dir.path());
        let plan = UpdatePlan::for_vm(&config, &vm(Some(Harness::Opencode), &[])).unwrap();
        let script = plan.script();
        let mut request = UpdateRequest::new(UpdateOp::Apply);
        request.id = "abcdef0123456789abcdef0123456789".into();
        request.allow_major = true;
        let serialized = serde_json::to_string(&request).unwrap();
        assert!(!script.contains(&request.id));
        assert!(!script.contains(&serialized));
        assert!(script.contains("allow_major"));
    }

    #[test]
    fn scripts_are_valid_bash_for_every_harness_and_toolchain_shape() {
        let dir = tempfile::tempdir().unwrap();
        let config = config(dir.path());
        for harness in Harness::ALL {
            let plan = UpdatePlan::for_vm(&config, &vm(Some(harness), &[])).unwrap();
            assert_bash_syntax(harness.label(), &plan.script());
        }
        let rust_plan = UpdatePlan::for_vm(&config, &vm(None, &["rust"])).unwrap();
        assert_bash_syntax("rust", &rust_plan.script());

        let store = ProfileStore::new(&config);
        std::fs::create_dir_all(store.configs_dir()).unwrap();
        std::fs::write(
            store.config_path("custom"),
            b"version = 1\nupdate = [\"echo 'custom quote' \\\"nested\\\"\"]\n",
        )
        .unwrap();
        let custom_plan =
            UpdatePlan::for_vm(&config, &vm(Some(Harness::Opencode), &["custom"])).unwrap();
        assert_bash_syntax("custom", &custom_plan.script());
    }

    #[test]
    fn systemd_unit_runs_the_watch_loop() {
        let dir = tempfile::tempdir().unwrap();
        let config = config(dir.path());
        let plan = UpdatePlan::for_vm(&config, &vm(None, &[])).unwrap();
        let unit = plan.systemd_unit();
        assert!(unit.contains("After=hegn-mounts.service hegn-provision.service"));
        assert!(unit.contains("Wants=hegn-mounts.service"));
        assert!(unit.contains("Type=simple"));
        assert!(unit.contains("ExecStart=/usr/local/sbin/hegn-update --watch"));
        assert!(unit.contains("Restart=always"));
        assert!(unit.contains("RestartSec=2"));
        assert!(unit.contains("StandardOutput=journal+console"));
        assert!(unit.contains("StandardError=journal+console"));
        assert!(unit.contains("WantedBy=multi-user.target"));
    }

    #[test]
    fn helper_functions_behave_like_the_host_protocol() {
        // Run the generated JSON/result helpers in a temporary guest state.
        let dir = tempfile::tempdir().unwrap();
        let config = config(dir.path());
        let plan = UpdatePlan::for_vm(&config, &vm(Some(Harness::Opencode), &[])).unwrap();
        let mut script = plan.script();
        // The guest paths are fixed; redirect them into the tempdir by
        // prepending overrides before calling the extracted functions.
        let bundle_root = dir.path().join("bundle");
        let control_dir = bundle_root.join("control");
        script = script.replace(
            "CONTROL=/run/hegn/profile/control",
            &format!("CONTROL={}", control_dir.display()),
        );
        script = script.replace(
            "STATE=/var/lib/hegn",
            &format!("STATE={}", dir.path().join("state").display()),
        );
        script = script.replace(
            "RUNDIR=/run/hegn-update",
            &format!("RUNDIR={}", dir.path().join("run").display()),
        );
        // Executing the whole helper would loop forever; source only the
        // definitions up to the main block.
        let main_index = script.find("if [ -L \"$CONTROL\" ]").unwrap();
        let defs = &script[..main_index];
        let defs_path = dir.path().join("defs.sh");
        std::fs::write(&defs_path, defs).unwrap();
        let output = std::process::Command::new("bash")
            .arg("-c")
            .arg(format!(
                "source {} && mkdir -p \"$CONTROL\" \"$STATE\" \"$RUNDIR\" && write_helper && reset_job_state && printf '%s' '{{\"version\":1,\"id\":\"0123456789abcdef0123456789abcdef\",\"op\":\"thaw\",\"selection\":[\"harness\"],\"package_scope\":\"all\",\"allow_major\":false}}' > \"$CONTROL/request.json\" && read_request",
                defs_path.display()
            ))
            .env("CONTROL", &control_dir)
            .env("STATE", dir.path().join("state"))
            .env("RUNDIR", dir.path().join("run"))
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let text = String::from_utf8_lossy(&output.stdout);
        assert!(text.contains("0123456789abcdef0123456789abcdef"), "{text}");
        assert!(text.contains("thaw"), "{text}");
        assert!(text.contains("harness"), "{text}");
        let helper = std::fs::read_to_string(control_dir.join("helper.json")).unwrap();
        assert!(helper.contains(plan.plan_id()), "{helper}");

        // Now write a result through the generated helper and parse it with
        // the host control channel.
        let id = "0123456789abcdef0123456789abcdef";
        let output = std::process::Command::new("bash")
            .arg("-c")
            .arg(format!(
                "source {} && REQ_ID={id} && write_result \"$REQ_ID\" check true \"\" false \"\"",
                defs_path.display()
            ))
            .env("CONTROL", &control_dir)
            .env("STATE", dir.path().join("state"))
            .env("RUNDIR", dir.path().join("run"))
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let result = read_result(&bundle_root, id)
            .unwrap()
            .expect("valid result");
        assert!(result.ok);
        assert_eq!(result.id, id);
        assert_eq!(result.op, UpdateOp::Check);
    }
}
