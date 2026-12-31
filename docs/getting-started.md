# Getting started

From a fresh install to a coding agent running inside a VM. Each step shows the TUI
way first and the CLI command second. The keys are listed in the [TUI guide](tui.md).

## 1. Set up the host

**TUI:** run `hegn`. If something is missing, the doctor opens. Press `s`, then `y`.

**CLI:**

```bash
hegn doctor --fix
```

This checks the host (including `ssh` and `ssh-keygen`), repairs root-owned state
left by an earlier `sudo` run, creates directories and the default config, downloads
and verifies the pinned VM images, and configures the network. Root rights are
requested through `pkexec` when it is installed, otherwise `sudo`.

## 2. Create a VM

A VM is a named tool profile: an optional harness, a login shell, resources and
a private rootfs. Creating it does not boot it.

**TUI:** press `n` on the dashboard. Fill in name, harness (`none` or an agent),
shell (`Bash`, `Zsh` or `Fish`), vCPUs, memory and toolchain configs (`Space`
toggles), then `Enter` on *Create*.

**CLI:**

```bash
hegn vm create dev --harness opencode --shell zsh --vcpus 4 --memory 8192 --package jq
```

| Flag | Meaning |
| --- | --- |
| `--harness <name>` | Optional coding agent installed in the VM (`none` for no harness). Presets: see [Harnesses](harnesses.md) |
| `--shell <shell>` | Login shell: `bash` (default), `zsh` or `fish`; `zsh`/`fish` are installed on first boot |
| `--vcpus <N>` | 1–32 |
| `--memory <MIB>` | 128–262144 |
| `--package <name>` | Extra apt package on top of the preset. Repeatable |
| `--profile <slug>` | Named toolchain config. Repeatable or comma-separated |

The VM config is written to `<vms_dir>/dev/vm.toml`.

## 3. Create or import a project

**TUI:** press `c` on the dashboard, enter a name, pick a VM with `←`/`→` (the
first choice leaves the project unassigned), then `Enter`. To use a repository that
already exists elsewhere, press `h` and enter its path.

**CLI:**

```bash
hegn project create my-app --vm dev
hegn project import ~/code/existing --vm dev
```

- `create` makes a directory under `projects_root` (default `~/Projects/hegn`) with
  `AGENTS.md`, `README.md` and a git repository.
- `--vm` assigns the project to an existing VM. Without it, hegn asks whether to
  create a one-member VM named after the project. `--solo` does that without asking.
- `import` never moves or copies the directory. It creates a symlink under
  `projects_root`.

A VM can hold several projects that share its toolchain. See
[Projects and VMs](projects-and-vms.md).

## 4. Open the TUI and start the agent

**TUI:**

```bash
hegn
```

Select the project and press `Enter`. hegn opens the project screen and attaches
the VM over SSH, starting it first if needed. Press `L` to launch the configured
agent. Where it opens (embedded, external, tmux or herdr) is explained in
[Sessions, attach and logs](sessions-and-logs.md).

**CLI equivalents:**

```bash
hegn open my-app          # boot if needed, wait for SSH, open a shell in the project
hegn launch my-app        # start the configured agent in the VM
hegn attach --vm dev --serial   # serial console, for boot or recovery (Ctrl-B detaches)
```

`hegn open` leaves the project on the branch that is already checked out. Set
`auto_branch = true` in `config.toml` (`,` in the TUI) to have hegn create an
isolated `agent/hegn-session-*` branch first.

The full command list is in the [CLI reference](cli-reference.md).

## First boot

The first start takes longer than later ones. The TUI shows progress, and
`hegn open` waits until the guest is ready. Under the hood the guest installs the
selected shell packages and, when configured, the harness's runtime and CLI (see
[Harnesses](harnesses.md)). A dotfile in `~/.config/hegn/shell/` (`bashrc`,
`zshrc`, `config.fish`) can be copied into the VM at attach time.

- Your project is available in the guest at `/projects/<name>`.
- The VM's primary project is the default working directory. Change it with
  `hegn vm primary dev my-app` or `p` on the VM screen.
- Changing the VM's assignments or config needs a restart. `hegn vm apply dev`
  does that. The TUI asks you when it is needed.

## Next steps

- [TUI guide](tui.md): every key on every screen.
- [Projects and VMs](projects-and-vms.md): assign, fork, detach and delete.
- [Harnesses](harnesses.md): presets, toolchain profiles and launch commands.
- [Security](security.md): how flagged commands are checked.
- [Troubleshooting](troubleshooting.md): when something does not start.
