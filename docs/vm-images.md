# VM images

hegn does not build a guest image. It downloads the upstream Cloud Hypervisor
kernel and an Ubuntu 22.04 (Jammy) cloud image, pins each by URL and SHA-256,
and verifies them before use.

## Commands

```bash
hegn images status          # path, existence and size of each image
hegn images download        # fetch missing images, verify, install
hegn images download --force   # replace installed images (after a verified download)
hegn images verify          # re-hash installed images; exit 1 on mismatch or missing
hegn images update --check  # show pin-update plan; write and download nothing
hegn images update          # advance outdated default pins, download missing images
hegn images update --no-download  # rewrite pins without downloading
```

All commands accept `--json`. See the [CLI reference](cli-reference.md#images-update)
for flags, JSON fields and confirmation rules.

| Flag | Command | Effect |
| --- | --- | --- |
| `--force` | `download` | Replace existing image files. Without it, existing files are kept. |
| `--allow-unverified` | `download` | Download even without a SHA-256 for the asset. Unsafe; use only when the user asks for custom, unhashed images. |

## Pinned images

Pins live in `crates/hegn-config/src/pins.rs`, one set per architecture.
`PIN_HISTORY` in the same file keeps superseded default pairs so configured
defaults from older releases can still be recognized when pins are refreshed.

| | x86_64 | aarch64 |
| --- | --- | --- |
| Kernel | `vmlinux-x86_64` from `ch-release-v7.2.8-20261009` | `Image-arm64` from `ch-release-v7.2.8-20261009` |
| Kernel SHA-256 | `edfeb8a8a6c04ff2979e9f1c700feaa29b8f564f952261834ef0b7d2e673a853` | `8f8f3d5a983809f87a4e1e9a13053a3361fda47ef04e09c771a41c5e037cb6c2` |
| Rootfs | `jammy-server-cloudimg-amd64-custom-20241017-0.qcow2` | `jammy-server-cloudimg-arm64-custom-20220329-0.raw` |
| Rootfs SHA-256 | `e05cb642d633e20e8e1390be23856744d3867744764bf3000ad0a9c22dd794e8` | `09b0d626d6cef8d0426aa47b8694194eb476e5696ff19d743e3cd4a175d00645` |
| Rootfs format | qcow2 | raw |

Kernel URLs point to `github.com/cloud-hypervisor/linux` releases. Rootfs URLs
point to `ch-images.azureedge.net`. Only HTTPS URLs are accepted.

Images are installed in `~/.local/share/hegn/images/`.

### Using other images

The URL, SHA-256 and path of each image can be set in `config.toml`:
`kernel_url`, `kernel_sha256`, `kernel_image`, `rootfs_url`, `rootfs_sha256`,
`rootfs_image` and `rootfs_format`. Environment overrides include
`HEGN_KERNEL_IMAGE`, `HEGN_ROOTFS_IMAGE` and `HEGN_ROOTFS_FORMAT`. See
[configuration.md](configuration.md).

A custom rootfs must be a cloud-init image with an OpenSSH server, because
`hegn attach` and `hegn open` connect over SSH.

### Updating pins in an installed config

`hegn images update` compares the kernel/rootfs URLs and SHA-256 pairs in
`config.toml` with the compiled-in pins and `PIN_HISTORY`:

- A pair matching the compiled-in pin is `current`.
- A pair matching a superseded record in `PIN_HISTORY` is `outdated` and is
  advanced to the current URL, SHA-256 and rootfs format. If the configured
  image path is still the default `<images_dir>/<old-artifact>` location, it
  follows the new artifact name; a custom path is preserved.
- Any other pair is `customized` and is **never** rewritten.

`--check` only prints the plan. When anything changes, hegn first writes a
`0600` backup `config.toml.bak-<timestamp>` next to the config (with a counter on
collisions) and then rewrites `config.toml` atomically (`0600`). Comments in the
config may be lost; the command prints a note when it rewrites. Symlinked or
non-regular configs are refused. Unless `--no-download` is given, missing images
for the resulting config are downloaded and each new download is verified
against its pinned SHA-256. Existing VMs are not touched.

`scripts/update_vm_images.py` appends the previous pin record to `PIN_HISTORY`
whenever it updates the compiled-in pins, so users with an older default config
can advance it with `hegn images update`. The history list is empty until the
first pin refresh after this mechanism was added.

## Base image provenance

When a VM first creates its private rootfs copy, hegn records the source pins
in `<vms_dir>/<vm>/base-image.json` (`0600`, written atomically without following
symlinks, read with a 32 KiB bound). The record stores `version`, `created_at`,
`rootfs_url`, `rootfs_sha256`, `kernel_url`, `kernel_sha256`, `rootfs_artifact`,
`kernel_artifact` and `rootfs_format`.

- **Current:** rootfs URL/SHA-256, kernel URL/SHA-256 and rootfs format all
  match the configured pins.
- **Outdated:** any of those differ (for example after `hegn images update`).
  `hegn update status` reports the base image as outdated and recommends
  `hegn vm rebuild`, but never rebuilds automatically.
- **Unknown:** no provenance record exists (VMs created by older hegn
  versions). It is not treated as outdated.

`hegn vm rebuild` removes the old rootfs, provenance, update state and backups;
the next start copies a fresh rootfs and writes a new record.

## How downloads are checked

- The file is streamed into a private temporary file (mode `0600`) next to the
  destination. The SHA-256 is computed while it downloads.
- The file is renamed into place only if the hash matches. A mismatch leaves no
  usable file behind.
- Downloads are refused without a configured SHA-256, unless
  `--allow-unverified` is given.
- Downloads larger than 4 GiB are refused.
- Symlinks are never followed or replaced. Existing images are not replaced
  without `--force`.

`hegn images verify` re-hashes the installed files and reports each one as ok
or failed.

## Shared base and per-VM copies

The installed rootfs is a shared base image. On first start, each VM gets its
own writable copy (a reflink where the filesystem supports it, otherwise a
full copy). Later `download --force` runs replace only the shared base; existing
VMs keep their copies.

To reset one VM to a fresh copy of the base, run `hegn vm rebuild <vm>`. See
[projects-and-vms.md](projects-and-vms.md#on-disk-layout) for the directory
layout.

## Updating the pins

The `vm-images` GitHub Actions workflow
(`.github/workflows/vm-images.yml`) runs every Monday at 04:17 UTC and on manual
dispatch. It runs `scripts/update_vm_images.py` for both architectures and, if
the pins changed, opens or updates the pull request `chore/vm-images`. The
pull request changes `crates/hegn-config/src/pins.rs`, including appending the
previous pairs to `PIN_HISTORY`. Review it before merging; the new pins apply to
users in the next release. Installed users can then run `hegn images update`.

## Guest login

| Setting | Effect |
| --- | --- |
| Default user | `root` |
| `guest_credential_hardening = true` | default user becomes `hegn` |
| `ssh_user` in `vm.toml` | explicit choice: `root`, `hegn` or `ubuntu` |

Set `ssh_user` with `hegn vm config <vm>`. `ssh_user = "root"` is rejected when
credential hardening is on.

- **SSH** (used by `hegn attach`, `hegn open`, `hegn launch` and
  `hegn vm shell`): key-only. Each VM has its own Ed25519 key and `known_hosts`
  in `<vms_dir>/<vm>/ssh/`. Only the selected account receives the key.
  Password, keyboard-interactive, agent forwarding, TCP forwarding and tunnels
  are disabled.
- **Serial console** (`hegn attach --vm <vm> --serial`): recovery path. It logs
  in automatically as `root`, or as `hegn` when hardening is on, whatever
  `ssh_user` is set to. With hardening on, `sudo` asks for a password.

The host needs the OpenSSH client (`ssh` and `ssh-keygen`). `hegn doctor`
checks both.
