# hegn documentation

User and developer documentation for **hegn**. For a quick overview, see the
[project README](../README.md).

The **TUI (`hegn`)** is the primary way to use hegn. Every workflow also has a scriptable CLI
counterpart documented in the [CLI reference](cli-reference.md).

## Start & daily use

| Document | What you find there |
| --- | --- |
| [Installation](installation.md) | Host requirements, AUR, release binaries, source builds, upgrades |
| [Getting started](getting-started.md) | Host setup, first VM, first project, first agent session |
| [TUI guide](tui.md) | Every screen, keybinding, mouse gesture, and modal |
| [Projects, VMs & workspaces](projects-and-vms.md) | Multi-project VMs, imports, clones vs worktrees, read-only exports |
| [Sessions, attach & logs](sessions-and-logs.md) | herdr/tmux tabs, SSH sessions, serial recovery console, logs |

## Configuration & features

| Document | What you find there |
| --- | --- |
| [Harnesses & profiles](harnesses.md) | Agent presets, toolchain profiles, API keys, skill sync, launch commands |
| [Configuration](configuration.md) | TUI settings editor, `config.toml`, `vm.toml`, `hegn.toml`, env vars |
| [Snapshots](snapshots.md) | Manual snapshots, automatic resume, boot fingerprints |
| [Networking](networking.md) | Control TAP, guarded data TAP, host firewalls, local LLM endpoints |
| [Security](security.md) | Isolation model, `tirith-core` guardrails, known limits |
| [VM images](vm-images.md) | Pinned kernel/rootfs, SHA-256 checks, guest login |

## Reference & troubleshooting

| Document | What you find there |
| --- | --- |
| [CLI reference](cli-reference.md) | All commands, flags, `--json` output, exit codes |
| [Troubleshooting](troubleshooting.md) | `hegn doctor`, permission repairs, network/SSH fixes, log paths |
| [Resource usage](resources.md) | Memory, disk, CPU cost, and `hegn benchmark` |
| [Migrating to v2](migration-v2.md) | Upgrading from v1 or pre-SSH v2 |
| [LLM setup guide](llm-setup.md) | Non-interactive setup checklist for coding agents |

## Contributors

| Document | What you find there |
| --- | --- |
| [Architecture](architecture.md) | Codebase map, lifecycle flows, safety invariants, CI |
| [Multi-project VMs](design/multi-project-vms.md) | Design record for multi-project VMs, SSH, clones/worktrees, snapshots |

## Core model in four sentences

- **VM is the boundary:** A VM hosts zero or more projects and shares one kernel, rootfs, toolchain,
  and guest user (`ssh_user`). Separate VMs give hard isolation.
- **One export per project:** Each project is exported separately via sandboxed `virtiofsd` to
  `/projects/<slug>`. Membership lives privately in `~/.local/state/hegn/projects.toml`.
- **SSH by default, serial for recovery:** Interactive attaches and herdr/tmux launches open
  parallel SSH sessions over an isolated control TAP; `--serial` opens the boot/recovery console.
- **No VM, no work:** A missing VM, hypervisor, or network guard is always a hard error — hegn
  never falls back to running on the host.
