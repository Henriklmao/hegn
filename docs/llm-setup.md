# Installing hegn (checklist for coding agents)

This checklist is for an automated agent installing hegn on a user's Linux
machine. Run each step in order, and only report success from command output you
have seen. For the same information written for people, see
[installation.md](installation.md) and [getting-started.md](getting-started.md).

## Rules

1. **Linux only.** hegn needs `/dev/kvm`, Landlock (kernel 6.2+),
   `cloud-hypervisor`, `virtiofsd`, and the OpenSSH client (`ssh`, `ssh-keygen`).
   If one is missing and cannot be installed, stop and report it. Do not use
   another runtime.
2. **Never weaken the sandbox.** Do not set `security = "off"`, change
   `virtiofs_sandbox`, or remove seccomp or Landlock to get past an error.
3. **Ask before root or system changes.** Package installs, group changes and
   firewall setup need the user's approval. Use `pkexec`, not `sudo`.
4. **Stay non-interactive.** Do not start the TUI (`hegn` with no subcommand),
   `hegn open` or `hegn attach`. They wait for a terminal.
5. **Keep logs private.** Session logs can contain secrets. Do not paste their
   contents into tickets or chat.

## 1. Check the host (read-only)

```bash
uname -m                                          # x86_64 or aarch64
test -r /dev/kvm && test -w /dev/kvm && echo "kvm: ok" || echo "kvm: missing"
id -nG | tr ' ' '\n' | grep -qx kvm && echo "kvm group: ok" || echo "kvm group: missing"
uname -r                                          # need 6.2 or newer for Landlock
command -v ssh ssh-keygen                         # OpenSSH client
df -h ~                                           # need about 2.5 GiB free
```

Gate: `/dev/kvm` is readable and writable. If not, stop and report the output of
`ls -l /dev/kvm`, and whether the host is itself a VM. To fix it, the user must
enable virtualization, then add their account to `kvm`:
`pkexec usermod -aG kvm "$USER"` (requires a new login).

## 2. Install hegn

Pick one path.

**Arch, CachyOS, Manjaro (AUR):**

```bash
paru -S hegn-bin    # pre-built binary, x86_64
paru -S hegn        # build from source, x86_64 and aarch64
paru -S hegn-git    # latest git snapshot
```

The AUR packages depend on `virtiofsd` and `cloud-hypervisor`. Review the
PKGBUILD before installing. Accept the dependency prompt. Do not use
`makepkg -d`.

**Other glibc distributions:** build from source (Rust 1.89 or newer, plus
`sccache` and `mold` on Linux GNU):

```bash
git clone https://github.com/Henriklmao/hegn
cd hegn
cargo build --release --locked
install -Dm755 target/release/hegn ~/.local/bin/hegn
```

Install `virtiofsd` and `cloud-hypervisor` with your distribution's packages,
or the upstream static `cloud-hypervisor-static` binary. hegn finds
`cloud-hypervisor-static` and the usual `virtiofsd` install paths automatically.

Gate: `hegn --version` prints a version.

## 3. Create the configuration

```bash
hegn config init
hegn config path
hegn config show
```

Gate: `hegn config path` points to an existing file, and `hegn config show`
exits `0`. Keep the defaults unless the user asks for changes. Unknown keys are
rejected. See [configuration.md](configuration.md).

## 4. Run the automatic setup

```bash
hegn doctor --fix
```

`--fix` creates directories, writes the default config, downloads and verifies
the pinned images, and sets up the guest network through `pkexec` or `sudo`. The
network step needs root, and the user must answer the password prompt, so ask
the user to run it first. Explain what it changes.

The network setup creates control and data TAP devices for the user and installs
nftables rules. Details are in [networking.md](networking.md).

## 5. Verify

```bash
hegn doctor
hegn images verify
hegn network status
```

Gates:

- `hegn doctor` exits `0`. Required checks include `cloud-hypervisor`, `virtiofsd`,
  `ssh`, `ssh-keygen`, `git`, `kvm`, `landlock`, `kernel image`, `rootfs image`,
  `projects root`, `permissions`, `backend` and `network guard`. If `permissions`
  fails, `hegn doctor --fix` repairs owner modes. If `landlock` fails, report
  the kernel version and stop.
- `hegn images verify` exits `0`.
- `hegn network status` reports the guard as ready. If the host already uses
  `10.213.0.0/24` or `10.214.0.0/24`, stop and report the conflict. Do not weaken
  the rules.

## 6. Smoke-test a VM

```bash
hegn vm create smoke --harness none
hegn vm start smoke
hegn vm show smoke --json
hegn vm stop smoke
```

Gate: `vm show` reports the VM as running after `start`, and `stop` exits `0`.
A "started" message without a running VM is not success.

If `start` fails, read the logs in the VM run directory:

```bash
cat ~/.local/share/hegn/vms/smoke/run/hegn.log
cat ~/.local/share/hegn/vms/smoke/run/cloud-hypervisor.log
```

Harness values for `--harness`: `none`, `opencode`, `claude-code`, `codex`,
`pi`, `prime-agent`, `aider`, `gemini-cli`. The legacy spelling `--harness shell`
is accepted as an alias for `none` and prints a hint. Pick the login shell
separately with `--shell bash|zsh|fish` (default `bash`). Harnesses and shells
are described in [harnesses.md](harnesses.md).

## 7. Create a project

```bash
hegn project create my-project --vm smoke
hegn project info my-project
```

Pass `--vm` or `--solo`. Without either, `project create` asks interactively.
The project directory is created under `projects_root` (default
`~/Projects/hegn`). See [projects-and-vms.md](projects-and-vms.md).

Remove the smoke test once the user has what they need:

```bash
hegn vm delete smoke --yes --delete-files
```

## 8. Hand over

Tell the user to open the TUI in a terminal:

```bash
hegn
```

Then report back. Include the actual output of each gate:

- distribution and architecture (`/etc/os-release`, `uname -m`);
- installation path and `hegn --version`;
- `hegn doctor` and `hegn images verify` results;
- config path (`hegn config path`);
- anything skipped or left for the user, for example a `kvm` group change that
  needs a new login, or a network setup that needs the user's password.

## Troubleshooting

| Symptom | Cause | Action |
| --- | --- | --- |
| `cloud-hypervisor binary … was not found` | VMM missing or not on `PATH` | Install it, or set `HEGN_CLOUD_HYPERVISOR_BIN`. `cloud-hypervisor-static` is found automatically. |
| `virtiofsd … was not found` | package missing | Install `virtiofsd`, or set `HEGN_VIRTIOFSD_BIN`. |
| `Landlock is not active` | kernel older than 6.2 or Landlock disabled | Use a newer kernel. Do not disable `landlock`. |
| `/dev/kvm` missing or permission denied | virtualization off, or user not in `kvm` | Fix firmware or hypervisor settings, add the group, and log in again. |
| Download refuses to run | no SHA-256 for a custom image | Restore the pinned images, or use `--allow-unverified` only when the user asks. |
| Attach fails after a reboot | stale run directory or missing network marker | Run `hegn vm show <vm>`; if the marker shows `suspended`, `hegn attach` restores it. Re-run `hegn doctor --fix` for the network marker. Remove a run directory only if no VMM is running. |
| `hegn check` exits `1` | command blocked by policy | Report the finding. Do not work around it or change `security`. |

Exit codes: `hegn doctor` exits `1` when a required check fails. `hegn check`
exits `0` for allow, `1` for block and `2` for warn.

## Paths

| Path | Purpose |
| --- | --- |
| `~/.config/hegn/config.toml` | configuration |
| `~/.local/state/hegn/` | state and logs (private) |
| `~/.local/share/hegn/images/` | pinned kernel and rootfs |
| `~/.local/share/hegn/vms/<vm>/` | VM config, run directory, rootfs and workspaces |
| `~/Projects/hegn/` | default `projects_root` |
