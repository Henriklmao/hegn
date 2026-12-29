#!/usr/bin/env python3
"""Refresh the pinned upstream Cloud Hypervisor VM images in
crates/hegn-config/src/pins.rs.

hegn does not build its own guest image. This script discovers the newest
official Cloud Hypervisor Linux kernel release and the newest official Cloud
Hypervisor cloud image, downloads them, computes SHA-256, rewrites the
architecture-specific constants, and appends the superseded pin to
PIN_HISTORY. The scheduled CI workflow then opens a pull request when anything
changed.

Network access and ~5 GiB of temporary disk are required. No file is written
outside Python's temporary directory.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import re
import sys
import urllib.parse
import urllib.request
from dataclasses import dataclass
from pathlib import Path

ASSETS_URL = (
    "https://raw.githubusercontent.com/cloud-hypervisor/cloud-hypervisor/"
    "main/scripts/test_assets.yaml"
)
LINUX_RELEASES_URL = "https://api.github.com/repos/cloud-hypervisor/linux/releases/latest"
TIMEOUT = 300
MAX_ASSET_BYTES = 6 * 1024 * 1024 * 1024
KERNEL_NAMES = {"x86_64": "vmlinux-x86_64", "aarch64": "Image-arm64"}
ROOTFS_PREFIX = {"x86_64": "jammy-server-cloudimg-amd64-custom-", "aarch64": "jammy-server-cloudimg-arm64-custom-"}
ROOTFS_SUFFIX = {"x86_64": ".qcow2", "aarch64": ".raw"}
ROOTFS_FORMAT = {"x86_64": "Qcow2", "aarch64": "Raw"}
ROOTFS_FORMATS = frozenset(ROOTFS_FORMAT.values())
ARCHS = ("x86_64", "aarch64")
STRING_CONSTANTS = (
    "KERNEL_VERSION",
    "KERNEL_ARTIFACT",
    "KERNEL_URL",
    "KERNEL_SHA256",
    "ROOTFS_VERSION",
    "ROOTFS_ARTIFACT",
    "ROOTFS_URL",
    "ROOTFS_SHA256",
)
HISTORY_CONST_RE = re.compile(
    r"(?P<indent>^[ \t]*)"
    r"(?P<prefix>pub const PIN_HISTORY\s*:\s*&\[super::PinRecord\]\s*=\s*&\[)"
    r"(?P<body>.*?)"
    r"(?P<suffix>\]\s*;)",
    re.DOTALL | re.MULTILINE,
)
HISTORY_ENTRY_RE = re.compile(r"super::PinRecord\s*\{(?P<body>.*?)\}", re.DOTALL)
HISTORY_FIELD_PATTERNS = {
    "arch": r'\barch\s*:\s*"([^"]*)"',
    "kernel_version": r'\bkernel_version\s*:\s*"([^"]*)"',
    "kernel_artifact": r'\bkernel_artifact\s*:\s*"([^"]*)"',
    "kernel_url": r'\bkernel_url\s*:\s*"([^"]*)"',
    "kernel_sha256": r'\bkernel_sha256\s*:\s*"([^"]*)"',
    "rootfs_version": r'\brootfs_version\s*:\s*"([^"]*)"',
    "rootfs_artifact": r'\brootfs_artifact\s*:\s*"([^"]*)"',
    "rootfs_url": r'\brootfs_url\s*:\s*"([^"]*)"',
    "rootfs_sha256": r'\brootfs_sha256\s*:\s*"([^"]*)"',
    "rootfs_format": r"\brootfs_format\s*:\s*crate::RootfsFormat::(\w+)",
}
ALLOWED_URL_HOSTS = frozenset(
    {
        "github.com",
        "api.github.com",
        "raw.githubusercontent.com",
        "ch-images.azureedge.net",
        "objects.githubusercontent.com",
    }
)


@dataclass(frozen=True)
class Candidate:
    version: str
    artifact: str
    url: str
    sha256: str
    size: int
    format: str | None = None


@dataclass(frozen=True)
class PinRecord:
    arch: str
    kernel_version: str
    kernel_artifact: str
    kernel_url: str
    kernel_sha256: str
    rootfs_version: str
    rootfs_artifact: str
    rootfs_url: str
    rootfs_sha256: str
    rootfs_format: str

    @classmethod
    def from_values(cls, arch: str, values: dict[str, str]) -> "PinRecord":
        return cls(
            arch=arch,
            kernel_version=values["KERNEL_VERSION"],
            kernel_artifact=values["KERNEL_ARTIFACT"],
            kernel_url=values["KERNEL_URL"],
            kernel_sha256=values["KERNEL_SHA256"],
            rootfs_version=values["ROOTFS_VERSION"],
            rootfs_artifact=values["ROOTFS_ARTIFACT"],
            rootfs_url=values["ROOTFS_URL"],
            rootfs_sha256=values["ROOTFS_SHA256"],
            rootfs_format=values["ROOTFS_FORMAT"],
        )

    def same_assets(self, other: "PinRecord") -> bool:
        return (
            self.kernel_url == other.kernel_url
            and self.kernel_sha256 == other.kernel_sha256
            and self.rootfs_url == other.rootfs_url
            and self.rootfs_sha256 == other.rootfs_sha256
        )

    def field_assignments(self) -> list[tuple[str, str]]:
        if self.arch not in ARCHS:
            raise ValueError(f"unsupported architecture {self.arch!r}")
        if self.rootfs_format not in ROOTFS_FORMATS:
            raise ValueError(f"unsupported rootfs format {self.rootfs_format!r}")
        return [
            ("arch", rust_string(self.arch)),
            ("kernel_version", rust_string(self.kernel_version)),
            ("kernel_artifact", rust_string(self.kernel_artifact)),
            ("kernel_url", rust_string(self.kernel_url)),
            ("kernel_sha256", rust_string(self.kernel_sha256)),
            ("rootfs_version", rust_string(self.rootfs_version)),
            ("rootfs_artifact", rust_string(self.rootfs_artifact)),
            ("rootfs_url", rust_string(self.rootfs_url)),
            ("rootfs_sha256", rust_string(self.rootfs_sha256)),
            ("rootfs_format", f"crate::RootfsFormat::{self.rootfs_format}"),
        ]


def rust_string(value: str) -> str:
    """Return a Rust string literal for a pinned value."""
    if not value or any(ord(ch) < 0x20 or ch in '"\\' for ch in value):
        raise ValueError(f"unsupported pinned value {value!r}")
    return f'"{value}"'


def log(message: str) -> None:
    print(message, file=sys.stderr)


def safe_url(url: str) -> str:
    """Validate an upstream URL before it is handed to urllib.

    Only ``https`` is accepted; credentials and fragments are rejected; and the
    host must be on the explicit allowlist. Returns the URL unchanged so callers
    can validate inline. Final response URLs (after redirects) are checked with
    the same helper.
    """
    if not isinstance(url, str) or not url:
        raise SystemExit(f"refusing invalid URL {url!r}")
    parts = urllib.parse.urlsplit(url)
    if parts.scheme != "https":
        raise SystemExit(f"refusing non-HTTPS URL {url}")
    if parts.username is not None or parts.password is not None:
        raise SystemExit(f"refusing URL with credentials {url}")
    if parts.fragment:
        raise SystemExit(f"refusing URL with fragment {url}")
    host = parts.hostname
    if not host or host not in ALLOWED_URL_HOSTS:
        raise SystemExit(f"refusing URL with disallowed host {url}")
    return url


def checked_response(response) -> None:
    """Re-validate the URL urllib actually connected to (redirect target)."""
    final = response.geturl()
    if final:
        safe_url(final)


def fetch_text(url: str) -> str:
    url = safe_url(url)
    request = urllib.request.Request(url, headers={"User-Agent": "hegn-vm-images"})
    # safe_url enforces https, rejects credentials/fragments, and limits the host.
    with urllib.request.urlopen(  # nosemgrep: python.lang.security.audit.dynamic-urllib-use-detected.dynamic-urllib-use-detected
        request, timeout=TIMEOUT
    ) as response:
        checked_response(response)
        return response.read().decode("utf-8", "replace")


def parse_assets(text: str) -> list[dict[str, str]]:
    """Minimal parser for the flat asset list in test_assets.yaml."""
    assets: list[dict[str, str]] = []
    current: dict[str, str] | None = None
    for raw in text.splitlines():
        line = raw.strip()
        if line.startswith("- filename:"):
            if current:
                assets.append(current)
            current = {"filename": line.split(":", 1)[1].strip()}
        elif current is not None and not line.startswith("#") and ":" in line:
            key, value = line.split(":", 1)
            if key in {"url", "sha256", "sha1", "arch", "test"}:
                current[key] = value.strip()
    if current:
        assets.append(current)
    return assets


def linux_release() -> tuple[str, list[dict]]:
    request = urllib.request.Request(
        safe_url(LINUX_RELEASES_URL), headers={"User-Agent": "hegn-vm-images"}
    )
    # safe_url enforces https, rejects credentials/fragments, and limits the host.
    with urllib.request.urlopen(  # nosemgrep: python.lang.security.audit.dynamic-urllib-use-detected.dynamic-urllib-use-detected
        request, timeout=60
    ) as response:
        checked_response(response)
        release = json.load(response)
    return release["tag_name"], release.get("assets", [])


def kernel_candidate(arch: str, release_tag: str, release_assets: list[dict]) -> Candidate:
    name = KERNEL_NAMES[arch]
    for asset in release_assets:
        if asset.get("name") == name:
            url = asset["browser_download_url"]
            if not url.startswith("https://"):
                raise SystemExit(f"refusing non-HTTPS kernel URL {url}")
            log(f"downloading {url}")
            sha, size = download_and_hash(url)
            return Candidate(release_tag, name, url, sha, size)
    raise SystemExit(f"kernel asset {name} not found in the latest Cloud Hypervisor release")


def rootfs_candidate(arch: str, assets: list[dict[str, str]]) -> Candidate:
    prefix = ROOTFS_PREFIX[arch]
    suffix = ROOTFS_SUFFIX[arch]
    candidates = [
        asset
        for asset in assets
        if asset["filename"].startswith(prefix)
        and asset["filename"].endswith(suffix)
        and arch in asset.get("arch", "")
        and asset.get("url", "").startswith("https://")
    ]
    if not candidates:
        raise SystemExit(f"no upstream {suffix} cloud image found for {arch}")
    asset = sorted(candidates, key=lambda item: item["filename"])[-1]
    url = asset["url"]
    log(f"downloading {url}")
    sha, size = download_and_hash(url)
    version = extract_version(asset["filename"])
    return Candidate(version, asset["filename"], url, sha, size, ROOTFS_FORMAT[arch])


def extract_version(filename: str) -> str:
    match = re.search(r"custom-(\d{8})", filename)
    return match.group(1) if match else "unknown"


def download_and_hash(url: str) -> tuple[str, int]:
    digest = hashlib.sha256()
    size = 0
    url = safe_url(url)
    request = urllib.request.Request(url, headers={"User-Agent": "hegn-vm-images"})
    # safe_url enforces https, rejects credentials/fragments, and limits the host.
    with urllib.request.urlopen(  # nosemgrep: python.lang.security.audit.dynamic-urllib-use-detected.dynamic-urllib-use-detected
        request, timeout=TIMEOUT
    ) as response:
        checked_response(response)
        while True:
            chunk = response.read(1024 * 1024)
            if not chunk:
                break
            size += len(chunk)
            if size > MAX_ASSET_BYTES:
                raise SystemExit(
                    f"refusing {url}: download exceeds {MAX_ASSET_BYTES // (1024**3)} GiB"
                )
            digest.update(chunk)
    log(f"  {size / (1024 * 1024):.1f} MiB  sha256 {digest.hexdigest()}")
    return digest.hexdigest(), size


def pinned_block_bounds(text: str, arch: str) -> tuple[int, int]:
    cfg = f'#[cfg(target_arch = "{arch}")]'
    start = text.find(cfg)
    if start < 0:
        raise ValueError(f"could not find {cfg} in the pins file")
    block_start = text.find("mod pinned {", start)
    if block_start < 0:
        raise ValueError(f"could not find `mod pinned {{` after {cfg} in the pins file")
    block_end = text.find("\n}", block_start)
    if block_end < 0:
        raise ValueError(f"unterminated `mod pinned` block for {arch}")
    return block_start, block_end


def pinned_block(text: str, arch: str) -> str:
    block_start, block_end = pinned_block_bounds(text, arch)
    return text[block_start:block_end]


def parse_block_values(block: str) -> dict[str, str]:
    values: dict[str, str] = {}
    for name in STRING_CONSTANTS:
        match = re.search(rf'pub const {name}\s*:\s*&str\s*=\s*"([^"]*)"\s*;', block)
        if not match:
            raise ValueError(f"could not parse {name} from the pinned block")
        values[name] = match.group(1)
    format_match = re.search(
        r"pub const ROOTFS_FORMAT\s*:\s*crate::RootfsFormat\s*=\s*"
        r"crate::RootfsFormat::(\w+)\s*;",
        block,
    )
    if not format_match:
        raise ValueError("could not parse ROOTFS_FORMAT from the pinned block")
    rootfs_format = format_match.group(1)
    if rootfs_format not in ROOTFS_FORMATS:
        raise ValueError(f"unsupported ROOTFS_FORMAT {rootfs_format!r}")
    values["ROOTFS_FORMAT"] = rootfs_format
    return values


def parse_history_entries(body: str) -> list[PinRecord]:
    leftover = HISTORY_ENTRY_RE.sub("", body)
    if leftover.strip(" \t\r\n,"):
        raise ValueError(f"unexpected content in PIN_HISTORY: {leftover.strip()!r}")
    entries: list[PinRecord] = []
    for match in HISTORY_ENTRY_RE.finditer(body):
        values: dict[str, str] = {}
        for field, pattern in HISTORY_FIELD_PATTERNS.items():
            field_match = re.search(pattern, match.group("body"))
            if not field_match:
                raise ValueError(f"could not parse {field} in a PIN_HISTORY entry")
            values[field] = field_match.group(1)
        if values["rootfs_format"] not in ROOTFS_FORMATS:
            raise ValueError(
                f"unsupported rootfs_format {values['rootfs_format']!r} in PIN_HISTORY"
            )
        entries.append(PinRecord(**values))
    return entries


def render_history_const(records: list[PinRecord], indent: str) -> str:
    if not records:
        return f"{indent}pub const PIN_HISTORY: &[super::PinRecord] = &[];"
    if len(records) == 1:
        record = records[0]
        lines = [
            f"{indent}    {name}: {value},"
            for name, value in record.field_assignments()
        ]
        body = "\n".join(lines)
        return (
            f"{indent}pub const PIN_HISTORY: &[super::PinRecord] = &[super::PinRecord {{\n"
            f"{body}\n"
            f"{indent}}}];"
        )
    lines = [f"{indent}pub const PIN_HISTORY: &[super::PinRecord] = &["]
    for record in records:
        lines.append(f"{indent}    super::PinRecord {{")
        lines.extend(
            f"{indent}        {name}: {value},"
            for name, value in record.field_assignments()
        )
        lines.append(f"{indent}    }},")
    lines.append(f"{indent}];")
    return "\n".join(lines)


def append_history(text: str, arch: str, record: PinRecord) -> str:
    if record.arch != arch:
        raise ValueError(
            f"pin record architecture {record.arch!r} does not match {arch!r}"
        )
    block_start, block_end = pinned_block_bounds(text, arch)
    block = text[block_start:block_end]
    matches = list(HISTORY_CONST_RE.finditer(block))
    if not matches:
        raise ValueError(f"could not find PIN_HISTORY in the {arch} pins block")
    if len(matches) != 1:
        raise ValueError(f"found multiple PIN_HISTORY declarations in the {arch} pins block")
    match = matches[0]
    try:
        entries = parse_history_entries(match.group("body"))
    except ValueError as error:
        raise ValueError(f"malformed PIN_HISTORY in the {arch} pins block: {error}") from error
    if any(existing.same_assets(record) for existing in entries):
        return text
    entries.append(record)
    rendered = render_history_const(entries, match.group("indent"))
    new_block = block[: match.start()] + rendered + block[match.end() :]
    return text[:block_start] + new_block + text[block_end:]


def update_block(text: str, arch: str, candidate: Candidate, kind: str) -> str:
    block_start, block_end = pinned_block_bounds(text, arch)
    block = text[block_start:block_end]

    prefix = kind.upper()
    replacements = {
        f"{prefix}_VERSION": candidate.version,
        f"{prefix}_ARTIFACT": candidate.artifact,
        f"{prefix}_URL": candidate.url,
        f"{prefix}_SHA256": candidate.sha256,
    }
    for name, value in replacements.items():
        pattern = rf'(pub const {name}: &str =\s*)"[^"]*";'
        block, count = re.subn(pattern, lambda m: f'{m.group(1)}"{value}";', block)
        if count != 1:
            raise ValueError(f"could not update {name} in the {arch} block")

    if candidate.format and kind == "rootfs":
        pattern = (
            rf"(pub const {prefix}_FORMAT: crate::RootfsFormat = "
            r"crate::RootfsFormat::)(\w+);"
        )
        block, count = re.subn(pattern, lambda m: f"{m.group(1)}{candidate.format};", block)
        if count != 1:
            raise ValueError(f"could not update {prefix}_FORMAT in the {arch} block")

    return text[:block_start] + block + text[block_end:]


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--arch", choices=ARCHS, required=True)
    parser.add_argument(
        "--file", type=Path, default=Path("crates/hegn-config/src/pins.rs")
    )
    parser.add_argument("--check", action="store_true", help="fail if an update is needed")
    args = parser.parse_args()

    text = args.file.read_text()
    original = text

    release_tag, release_assets = linux_release()
    assets = parse_assets(fetch_text(ASSETS_URL))
    kernel = kernel_candidate(args.arch, release_tag, release_assets)
    rootfs = rootfs_candidate(args.arch, assets)

    try:
        previous = parse_block_values(pinned_block(text, args.arch))
        text = update_block(text, args.arch, kernel, "kernel")
        text = update_block(text, args.arch, rootfs, "rootfs")
        if text != original:
            record = PinRecord.from_values(args.arch, previous)
            text = append_history(text, args.arch, record)
    except ValueError as error:
        raise SystemExit(f"error: {error}") from error

    if args.check:
        if text != original:
            log(f"{args.file} is stale; run scripts/update_vm_images.py --arch {args.arch}")
            return 1
        log(f"{args.file} is up to date for {args.arch}")
        return 0

    if text != original:
        args.file.write_text(text)
        log(f"updated {args.file} for {args.arch}")
    else:
        log(f"{args.file} already up to date for {args.arch}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
