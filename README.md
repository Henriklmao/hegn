<div align="center">

<!-- Icon: add docs/assets/icon.png, then restore the <img width="128" alt="hegn icon"> tag here. -->

# hegn

**Run your coding agents in their own virtual machines.**

[![CI](https://github.com/Henriklmao/hegn/actions/workflows/rust.yml/badge.svg)](https://github.com/Henriklmao/hegn/actions/workflows/rust.yml)
[![Release](https://img.shields.io/github/v/release/Henriklmao/hegn)](https://github.com/Henriklmao/hegn/releases)
[![License: GPL v3](https://img.shields.io/badge/license-GPLv3-blue.svg)](LICENSE)

</div>

<!-- Screenshots: add docs/assets/preview-dashboard.png and docs/assets/preview-session.png, then restore the centered <p align="center"> image block here. -->

*hegn* is Norwegian/Danish for "fence" or "enclosure". That is what it does: it
keeps your coding agents and research projects in a secure enclosure. Agents run
inside Cloud Hypervisor VMs, and each project is exported to a VM through its own
sandboxed `virtiofsd`, so an agent can work on your code without reaching the
rest of your system.

A VM can host several projects and installs its toolchain once. Projects in the
same VM can read each other's files, so the VM, not the project, is the trust
boundary.

---

## Table of contents

- [Why hegn?](#why-hegn)
- [Features](#features)
- [Installation](#installation)
- [Quick start](#quick-start)
- [Documentation](#documentation)
- [Requirements](#requirements)
- [Status](#status)
- [Contributing](#contributing)
- [License](#license)

---

## Why hegn?

Coding agents run commands, read files and install packages. You should not have
to trust them with your whole machine. hegn gives every project a boundary:

- **Real isolation.** Each VM runs in [Cloud Hypervisor](https://www.cloudhypervisor.org/)
  with its own kernel and disk. Every project you assign is exported separately,
  at `/projects/<slug>`, so an agent sees only the VMs and projects you chose.
- **No VM, no work.** hegn never falls back to running things on your host. If the
  VM cannot start, hegn tells you what to fix.
- **Checked commands.** Commands typed in the hegn terminal are inspected before
  they reach the VM. Risky ones can be blocked or need your approval.
- **Save and resume.** A running VM can be snapshotted and restored in seconds.

---

## Features

- **Many projects per VM.** Assign several repositories to one VM and share its
  harness, toolchain and rootfs. Each project is still its own sandboxed
  `virtiofsd` export; the VM trust boundary is documented in
  [Security](docs/security.md#projects-in-one-vm-are-mutually-visible).
- **Explicit membership.** `hegn project assign` adds a project to a VM, and
  `hegn vm` controls the VM. The membership registry is private: an agent inside
  the VM cannot change it.
- **Parallel workspaces.** Fork a project into an independent clone (the default)
  or, opt-in, a nested git worktree. See
  [Projects, VMs and workspaces](docs/projects-and-vms.md#parallel-workspaces).
- **Ready-made harnesses** for OpenCode, Claude Code, Codex, pi, Prime Agent, Aider
  and Gemini CLI. Each VM installs its harness tools automatically on first boot.
- **Toolchain configs.** Add named, reusable toolchains such as Rust, Python,
  Node, Svelte, Go, C/C++, Java and a data/ML base on top of any harness
  (`hegn vm create --profile rust,svelte`). Override or add your own in
  `profiles/configs/<slug>.toml`.
- **Profiles** pass API keys, config files and skills into the VM. Skills are
  copied into the per-VM profile, never linked to your host skill folders, so the
  guest cannot change the real skill folders.
- **Snapshots** save and restore the full VM state. A boot fingerprint prevents a
  restore from silently using stale membership. Automatic checkpoints let a
  restart resume instead of cold booting.
- **Guarded network.** The guest can reach the public web and DNS. The local
  network and your host stay closed, except for the local LLM endpoints you
  configure.
- **Command guardrails** based on [`tirith-core`](https://crates.io/crates/tirith-core)
  and hegn's own checks. Every project mount (for example `/projects/<slug>`) is
  a guarded workspace root.
- **Terminal UI and CLI.** Everything in the TUI also works as a command, with
  `--json` output for scripts.
- **SSH sessions and a recovery console.** Every VM has a private control TAP for
  SSH. Each attach gets its own guest PTY, so several terminals, tmux panes or
  full-screen TUIs run in parallel. Inside herdr or tmux the TUI opens a new
  tab or window for an attach and keeps running; `hegn attach` itself always
  uses the current terminal. The serial console stays available with
  `hegn attach --vm <vm> --serial` for boot and recovery; the control link has no
  egress.
- **Private logs** of every session, with terminal control sequences removed when
  you read them.

See [Features in detail](docs/README.md) for the full list.

### Keyboard overview

| Key | Action |
| --- | --- |
| `1`–`4` | Focus the pane or project/VM section with that number |
| `Space` | Action palette (settings, doctor, VM config, delete, fork, …) |
| `?` | Context-grouped help with keys, mouse gestures and CLI equivalents |
| `Enter` | Primary action in the focused pane (open, attach, restore, submit) |
| `Tab` / `Shift-Tab` | Cycle panes, sections or form fields |
| `Esc` / `q` | Back to the dashboard; `q` quits only on the dashboard |
| `/` | Filter projects |
| `i` | Focus the project terminal in normal mode |

Only the focused pane or section shows its own clickable hint chips; inactive
ones show none. The footer carries only the pane tabs and the global actions.
Dashboard pane titles carry `[1]`–`[4]` badges; the dashboard footer tabs are
unnumbered. Function keys are no longer used.

---

## Installation

On Arch Linux, install from the AUR:

```bash
paru -S hegn-bin   # pre-built binary
# or
paru -S hegn       # build from source
```

Other distributions can use the release binaries or build from source. Details,
upgrade notes and an install guide for LLM agents are in
[Installation](docs/installation.md).

---

## Quick start

```bash
# 1. Check the host and prepare everything hegn needs (asks for sudo when required)
hegn doctor --fix

# 2. Create a VM with a harness
hegn vm create dev --harness opencode

# 3. Create a project and assign it to the VM
hegn project create my-app --vm dev

# 4. Open the terminal UI and start the VM from there
hegn
```

Add an existing project in one of three ways:

```bash
# New: create a seeded directory, git repository, AGENTS.md and README
hegn project create my-app --vm dev

# Link: keep the project where it is and add a symlink to the picker
hegn project import ~/code/existing --vm dev

# Clone: fetch over HTTPS or SSH into ~/Projects/hegn, then scan it
hegn project clone https://github.com/example/project.git --vm dev
```

In the TUI, press `→` (or `c` for New and `h` for Link) to open the unified
add-project modal. The Clone tab disables hooks, LFS smudging and local protocol
access, scans the result and shows a report with an explicit Delete action.

From the command line, the same steps look like this:

```bash
hegn vm start dev
hegn attach --vm dev            # SSH session
hegn attach --vm dev --serial   # serial console (boot/recovery)
```

`exit` or `Ctrl-D` ends an SSH session; `Ctrl-B` detaches from the serial
console. The VM keeps running in both cases. The full walkthrough is in
[Getting started](docs/getting-started.md).

---

## Documentation

| Topic | What you find there |
| --- | --- |
| [Installation](docs/installation.md) | Requirements, install methods, upgrading |
| [Getting started](docs/getting-started.md) | First VM, first project, harness presets |
| [Projects, VMs and workspaces](docs/projects-and-vms.md) | Membership, imports, forks, read-only exports |
| [Harnesses and profiles](docs/harnesses.md) | API keys, skills, launch commands and terminal integrations |
| [Sessions, attach and logs](docs/sessions-and-logs.md) | SSH sessions, the serial console, session logs |
| [Configuration](docs/configuration.md) | `config.toml`, `vm.toml`, project settings, the settings editor |
| [TUI guide](docs/tui.md) | All keyboard shortcuts and screens |
| [Snapshots](docs/snapshots.md) | Manual snapshots, fingerprints and automatic resume |
| [Networking](docs/networking.md) | The SSH control TAP, guarded network, local LLM servers, firewalls |
| [VM images](docs/vm-images.md) | Kernel and rootfs, checksums, guest login |
| [Security](docs/security.md) | How isolation works and what it does not cover |
| [Troubleshooting](docs/troubleshooting.md) | Common problems and where the logs are |
| [CLI reference](docs/cli-reference.md) | All commands, flags and exit codes |
| [Resource usage](docs/resources.md) | Memory, disk and CPU cost, measured numbers |
| [Migrating to v2](docs/migration-v2.md) | Hard cut from one-project-per-VM, legacy state |
| [Architecture](docs/architecture.md) | Design, modules and invariants for contributors |
| [LLM setup guide](docs/llm-setup.md) | Step-by-step installation for coding agents |

---

## Requirements

- Linux with KVM (`/dev/kvm`)
- Cloud Hypervisor and virtiofsd
- A kernel with Landlock (Linux 6.2 or newer)
- OpenSSH client (`ssh`, `ssh-keygen`)
- git

`hegn doctor` checks all of these. The complete list is in
[Installation](docs/installation.md#requirements).

---

## Status

hegn is early (`0.1.0`). The CLI, the security engine, snapshots, SSH attach, the
serial console and the TUI work today. Expect changes to the configuration
format until the first stable release.

---

## Contributing

Contributions are welcome. If you have an idea, found a bug, or want to improve
the docs, open an issue or a pull request. The working agreement for this
repository is in [`AGENTS.md`](AGENTS.md).

---

## License

hegn is licensed under the GNU General Public License v3.0. See [`LICENSE`](LICENSE).
Contributions are accepted under the same terms.
