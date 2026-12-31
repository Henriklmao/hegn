<div align="center">

<!-- Icon: add docs/assets/icon.png, then restore the <img width="128" alt="hegn icon"> tag here. -->

# hegn

**TUI-first Cloud Hypervisor VM manager for coding agents.**

[![CI](https://github.com/Henriklmao/hegn/actions/workflows/rust.yml/badge.svg)](https://github.com/Henriklmao/hegn/actions/workflows/rust.yml)
[![Release](https://img.shields.io/github/v/release/Henriklmao/hegn)](https://github.com/Henriklmao/hegn/releases)
[![License: GPL v3](https://img.shields.io/badge/license-GPLv3-blue.svg)](LICENSE)

</div>

<p align="center">
  <img src="docs/assets/preview-dashboard.png" alt="hegn TUI dashboard with projects, VMs, details and preview panes" width="49%"> <img src="docs/assets/preview-session.png" alt="hegn project screen with VM status, snapshots, health, git and the serial terminal" width="49%">
</p>

*hegn* (Norwegian/Danish for "fence") runs your coding agents inside hardware-isolated
[Cloud Hypervisor](https://www.cloudhypervisor.org/) VMs. Projects are exported individually via
sandboxed `virtiofsd` (`/projects/<slug>`). **No VM, no work** — hegn never falls back to running
agents on your host.

The **interactive TUI (`hegn`) is the primary interface**. Every action also has a scriptable CLI
counterpart (`--json` included) for automation and CI.

---

## Built for herdr & tmux

hegn integrates natively with **herdr** and **tmux** (`[launch] integration = "auto"`, the default):

| Environment | What happens when you attach or launch an agent from the TUI |
| --- | --- |
| **herdr** (`HERDR_ENV=1`) | Opens a new **herdr tab** named after the project (`hegn attach <project>` over SSH). The TUI stays open. |
| **tmux** (`TMUX` set) | Opens a new **tmux window** named after the project (`hegn attach <project>` over SSH). The TUI stays open. |
| **Plain terminal** | Suspends the TUI and attaches the SSH session in the current terminal until you exit. |

Each session gets its own guest PTY over the VM's isolated control TAP, so multiple tabs, windows,
or full-screen agents run in parallel against the same VM. See
[Terminal integrations](docs/sessions-and-logs.md#terminal-integrations-herdr-and-tmux).

---

## Quick start

### 1. Install

```bash
# Arch Linux (AUR)
paru -S hegn-bin   # pre-built x86_64 binary (or `hegn` to build from source)
```

Other distributions: use a [GitHub release binary / AppImage](https://github.com/Henriklmao/hegn/releases)
or build from source with Rust 1.89+. Full details in [Installation](docs/installation.md).

```bash
cargo build --release --workspace --locked
```

Building from source on Linux GNU also needs `sccache` and `mold` (configured in
`.cargo/config.toml`): Arch `pacman -S sccache mold`, Debian/Ubuntu
`apt install sccache mold`. The binary is `target/release/hegn`.

### 2. Launch the TUI

```bash
hegn
```

1. **First-run setup:** If prerequisites are missing, the **Doctor** (`!`) opens automatically.
   Press `s` then `y` to create config/directories, download & verify the pinned VM images, and set
   up the host network guard.
2. **Create a VM:** Press `n`, pick an optional harness (`none`, `opencode`, `claude-code`, `codex`,
   `pi`, `prime-agent`, `aider`, `gemini-cli`) and login shell (`bash`, `zsh`, `fish`), resources,
   and toolchain profiles (`rust`, `python`, `node`, `svelte`, `go`, `cpp`, `java`, `ml`).
3. **Add a project:** Press `c` (New), `h` (Link existing directory), or `c` → `Clone` tab, and
   assign it to your VM.
4. **Work in the VM:** Select the project and press `Enter` to boot (if stopped) and attach over
   SSH, or press `L` on the project screen to launch the configured agent.

<details>
<summary>CLI quick-start equivalent (for scripts & headless hosts)</summary>

```bash
hegn doctor --fix
hegn vm create dev --harness opencode
hegn project create my-app --vm dev
hegn open my-app              # boot if needed, wait for SSH, attach
hegn launch my-app            # start the configured agent
```

From a source checkout, run `cargo run -p hegn -- <args>` instead of `hegn`.

</details>

---

## TUI keys at a glance

Press `?` anywhere for searchable help or `Space` for the action palette. Mouse clicks, double-clicks,
hint chips, and scroll wheel all work.

| Key | Action |
| --- | --- |
| `1`–`4` / `Tab` | Focus pane or section (`Projects`, `VMs`, `Details`, `Preview`) |
| `Enter` / `o` | Open project & attach VM over SSH (on VMs pane: open VM screen) |
| `/` | Fuzzy-filter projects |
| `c` / `h` | Add project (`New` / `Link` / `Clone` modal) |
| `n` / `a` / `f` | New VM / Assign project / Fork project (clone or worktree) |
| `S` / `A` | Stop / Apply (restart) VM |
| `,` / `P` / `e` | Global settings / Project `hegn.toml` / Editor (`vm.toml` on VM section) |
| `!` / `Space` / `?` | Doctor / Action palette / Searchable help |
| `q` / `Esc` | Back to dashboard (`q` quits on dashboard) |

Full screen-by-screen reference: [TUI guide](docs/tui.md).

---

## Core capabilities

- **Hardware isolation:** Cloud Hypervisor VMs with seccomp and Landlock always enabled; one
  sandboxed `virtiofsd` per project at `/projects/<slug>`. Multiple projects in one VM share
  toolchains and rootfs; separate VMs provide hard boundaries.
- **Optional harnesses, toolchains & private profiles:** Built-in presets install agent runtimes on
  first boot; a VM can also run with no harness. `~/.config/hegn/profiles/<harness>.toml` injects
  API keys, files, and **copied** (never host-linked) skills into the guest.
- **Login shell & dotfiles:** Choose `bash`, `zsh`, or `fish` per VM. Host startup files in
  `~/.config/hegn/shell/` (`bashrc`, `zshrc`, `config.fish`) are offered for upload on attach
  (skipped per content hash) or copied immediately with `hegn shell sync <vm>`.
- **Guarded network & local LLMs:** Data TAP allows public HTTP(S) and DNS only (LAN, IPv6, and
  guest-to-host are blocked). Expose host-loopback LLM servers (Ollama, llama.cpp, vLLM) via
  `[[local_endpoints]]` or the `,` → **Local LLM** tab.
- **Command guardrails:** Embedded serial terminal input and `hegn check` inspect commands with
  [`tirith-core`](https://crates.io/crates/tirith-core) + workspace deletion guards. Cloned repos
  are scanned before opening.
- **Live snapshots & checkpoints:** Manual snapshots (`n` / `Enter` in TUI) and rolling automatic
  checkpoints save RAM/CPU state with boot-fingerprint validation for fast resume.
- **Full CLI parity:** Every TUI workflow has a non-interactive command with `--json` output and
  explicit exit codes ([CLI reference](docs/cli-reference.md)).

---

## Automatic updates

hegn tracks guest updates for harness CLIs, apt packages and toolchains. The default
`[updates] mode = "prompt"` checks automatically and asks before applying; `"off"` disables
automatic checks and `"security"` applies eligible security updates only while the VM is idle.
Major upgrades are never automatic, `prime-agent` updates stay manual, and custom toolchains opt
in with `update = [...]`. Pre-update backups use reflinks (no full-copy fallback; opt out with
`backup = "none"`), stopped VMs are never booted for updates, and after upgrading hegn restart a
VM or run `hegn vm apply <vm>` to install the current guest helper and shell setup.

```bash
hegn update status             # local policy, pending updates, backups, base-image freshness
hegn update apply --vm <vm>    # apply pending guest updates to a running VM
hegn images update             # advance old default image pins (no automatic VM rebuild)
```

See [Configuration](docs/configuration.md), [TUI guide](docs/tui.md#updates) and the
[CLI reference](docs/cli-reference.md#updates).

---

## Documentation

| Guide | Covers |
| --- | --- |
| [Docs index](docs/README.md) | Overview of all user & developer guides |
| [Installation](docs/installation.md) | Requirements, AUR, release binaries, building from source, upgrades |
| [Getting started](docs/getting-started.md) | First VM, first project, first agent session (TUI & CLI) |
| [TUI guide](docs/tui.md) | Dashboard, Project screen, VM screen, serial terminal, modals |
| [Projects, VMs & workspaces](docs/projects-and-vms.md) | Multi-project VMs, imports, clones/worktrees, read-only exports |
| [Harnesses & profiles](docs/harnesses.md) | Agent presets, toolchain configs, API keys, skill sync, launch commands |
| [Sessions, attach & logs](docs/sessions-and-logs.md) | herdr/tmux integrations, SSH attach, shell dotfiles, serial recovery console, logs |
| [Snapshots](docs/snapshots.md) | Manual snapshots, auto-resume, boot fingerprints |
| [Configuration](docs/configuration.md) | TUI settings editor, `config.toml`, `vm.toml`, `hegn.toml`, env vars |
| [Networking](docs/networking.md) | Control vs data TAP, nftables guard, host firewalls, local LLM endpoints |
| [Security](docs/security.md) | Trust boundaries, guardrails, limits |
| [VM images](docs/vm-images.md) | Pinned kernel/rootfs, SHA-256 verification, guest login |
| [Resource usage](docs/resources.md) | RAM/disk/CPU cost and `hegn benchmark` |
| [CLI reference](docs/cli-reference.md) | All subcommands, flags, `--json`, exit codes |
| [Troubleshooting](docs/troubleshooting.md) | `hegn doctor`, common errors, log locations |
| [Migrating to v2](docs/migration-v2.md) | Upgrading from v1 or pre-SSH v2 |
| [LLM setup guide](docs/llm-setup.md) | Non-interactive setup checklist for coding agents |
| [Architecture](docs/architecture.md) | Codebase map, lifecycle flows, safety invariants |

---

## Requirements

- Linux with KVM (`/dev/kvm`) and Landlock (kernel 6.2+)
- `cloud-hypervisor` and `virtiofsd`
- OpenSSH client (`ssh`, `ssh-keygen`) and `git`
- Building from source: Rust 1.89+ (CI pins 1.99.1) plus `sccache` and `mold`
  on Linux GNU

Run `hegn doctor` (or press `!` in the TUI) to verify everything at once.

---

## Open to contributors

hegn is actively developed (`0.1.0`) and **open to contributions** of all kinds:

- **Bug reports & ideas:** Open an issue with `hegn doctor` output and steps to reproduce.
- **TUI & Rust features:** Check [Architecture](docs/architecture.md) for module layout and safety invariants.
- **Harnesses, toolchain profiles & docs:** Add presets, refine `docs/`, or improve error messages.

Before opening a pull request, read [`AGENTS.md`](AGENTS.md) and run the full check suite locally:

```bash
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo build --release --workspace --locked
```

For fast iteration, check individual crates such as `cargo check -p hegn-tui-ui`
(aliases: `cargo check-tui-ui`, `check-tui-app`, `check-vm`, `check-cli`).

> Expect breaking changes to the config format until `1.0.0`.

---

## License

Licensed under the **GNU General Public License v3.0**. See [`LICENSE`](LICENSE). Contributions are
accepted under the same terms.
