# Installation

hegn needs Linux with KVM, Cloud Hypervisor and virtiofsd. Install hegn with
your package manager, a release binary, or from source, then run `hegn doctor`.

- [Requirements](#requirements)
- [Arch Linux (AUR)](#arch-linux-aur)
- [Release binaries](#release-binaries)
- [Build from source](#build-from-source)
- [First run](#first-run)
- [Upgrading](#upgrading)

---

## Requirements

`hegn doctor` checks each of these. Items marked *required* must pass before
you can start a VM.

| Requirement | Status | Notes |
| --- | --- | --- |
| Linux with KVM | required | `/dev/kvm` must exist and be accessible to your user (usually the `kvm` group). |
| Landlock | required | Linux 6.2 or newer (Landlock ABI v3). hegn uses it to sandbox the VMM. |
| Cloud Hypervisor | required | `cloud-hypervisor` or `cloud-hypervisor-static` on `PATH`, or in `/usr/bin` or `/usr/lib/cloud-hypervisor/`. Or set `cloud_hypervisor_bin`. |
| virtiofsd | required | `virtiofsd` on `PATH`, or in `/usr/lib/virtiofsd`, `/usr/libexec/virtiofsd`, `/usr/lib/qemu/virtiofsd` or `/usr/libexec/qemu/virtiofsd`. Or set `virtiofsd_bin`. |
| `git` | required | Project status, session branches and checkpoints. |
| `ssh`, `ssh-keygen` | required | OpenSSH client. Used for every SSH attach and for the per-VM key. |
| Kernel and rootfs images | required | Downloaded by `hegn images download`. See [VM images](vm-images.md). |
| Network guard | required | Set up once with `hegn network setup`. See [Networking](networking.md). |
| Disk space | recommended | The pinned images take about 2.2 GiB. Each snapshot also takes about the size of guest RAM. See [Resource usage](resources.md). |
| lazygit | optional | Used by the `g` shortcut in the TUI and `open --lazygit`. |
| `$EDITOR` | optional | Used by the `e` shortcut and `open --editor`. |

hegn always runs the agent inside a Cloud Hypervisor VM. If KVM, the VM images,
Cloud Hypervisor or virtiofsd is missing, hegn stops with an error. It never
falls back to running on the host.

---

## Arch Linux (AUR)

| Package | Contents |
| --- | --- |
| `hegn-bin` | Pre-built x86_64 binary from the latest release. |
| `hegn` | Builds the latest tagged release from source (x86_64 and aarch64). |
| `hegn-git` | Builds the latest commit from the default branch. |

```bash
paru -S hegn-bin     # or: yay -S hegn-bin
```

The packages depend on `cloud-hypervisor` and `virtiofsd`. The AUR
`cloud-hypervisor-bin` package provides the `cloud-hypervisor` name. The three
hegn packages conflict with each other; install one.

---

## Release binaries

Each tagged release on the
[releases page](https://github.com/Henriklmao/hegn/releases) provides:

- `hegn-<tag>-x86_64-linux-gnu`: the binary. Make it executable and put it on
  your `PATH`:

  ```bash
  install -Dm755 hegn-<tag>-x86_64-linux-gnu ~/.local/bin/hegn
  ```

- `hegn-<tag>.AppImage`: a single-file x86_64 build.

Both still need Cloud Hypervisor and virtiofsd installed on the host.

---

## Build from source

You need Rust 1.89 or newer (edition 2024), plus `sccache` and `mold` on Linux
GNU (Arch: `pacman -S sccache mold`; Debian/Ubuntu: `apt install sccache mold`).
The `vendor/` directory is part of the repository, so there is nothing else to
fetch.

```bash
git clone https://github.com/Henriklmao/hegn
cd hegn
cargo build --release --locked
install -Dm755 target/release/hegn ~/.local/bin/hegn
```

Make sure `~/.local/bin` is on your `PATH`.

---

## First run

```bash
hegn doctor --fix    # create directories, default config, images and network guard
hegn doctor          # every required check should show ok
```

`doctor --fix` may ask for privileges (through `pkexec` or `sudo`) to set up
the network guard. Then continue with [Getting started](getting-started.md).

For shell completions (`bash`, `zsh`, `fish`), the TUI asks once on first launch
when `$SHELL` is one of those shells, or you can run `hegn completions` /
`hegn completions install` at any time. The scripts also complete project, VM,
snapshot and harness names dynamically when `hegn` is on `PATH`.

A coding agent can also install hegn for you. See [LLM setup](llm-setup.md).

---

## Upgrading

Upgrade the same way you installed hegn: update the AUR package, replace the
release binary, or rebuild from source. Then run:

```bash
hegn doctor
```

An already running TUI keeps working after the binary is replaced: detached
helpers such as the console relay and autosave workers are started from the
newly installed path instead of the unlinked inode. Restart the TUI to pick up
the new UI itself.

Read the notes below for the version you are coming from.

### From hegn v1

hegn v2 replaces the one-project-per-VM model with projects and VMs. Stop any
VM started by the old version first. Then follow [Migrating to v2](migration-v2.md),
which lists the config keys and commands that changed.

Key points:

- Old `config.toml` keys still work for `instances_dir`, `sandboxes_dir`,
  `shared_tag` and `guest_mount`. `hegn doctor` and config loading report them.
  Rename them when convenient.
- `landlock` and `seccomp` are no longer config keys. Remove them. Config files
  with unknown keys are rejected.
- Old snapshots without a boot fingerprint are listed as legacy and cannot be
  restored. Old logs stay readable.

### Network guard changes

If `hegn doctor` reports the network guard as not ready after an upgrade, run:

```bash
hegn doctor --fix
```

Or run `hegn network setup --persist` directly. `--persist` reapplies the guard
at every boot. Without it, you must repeat the setup after each reboot.

### SSH attach

Attach uses SSH over a control TAP. If an older VM still shows a session record
without an SSH address, use `hegn attach --vm <vm> --serial`, then run
`hegn vm apply <vm>` to refresh the record.
