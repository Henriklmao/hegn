# Troubleshooting

Start with **Doctor**: press `!` in the TUI (then `s` → `y` to auto-fix) or run `hegn doctor` /
`hegn doctor --fix` from the CLI.

---

## A VM does not start

1. Run `hegn doctor` (the TUI opens Doctor automatically on start failure).
2. Read the VM logs in `~/.local/share/hegn/vms/<vm>/run/`:
   - `hegn.log` (lifecycle & start errors)
   - `cloud-hypervisor.log` (VMM errors)
   - `console-relay.log` (serial relay errors)
   - `autosave.log` (checkpoint worker errors)
3. Check guest boot output: `hegn logs show <name>` (or `hegn logs list --vm <vm>`).

### Common start errors

| Error / symptom | Fix |
| --- | --- |
| `VM '<vm>' has no projects` | Assign one: `a` in TUI or `hegn project assign <project> --vm <vm>` |
| `member directory ... missing` | Restore the directory or unassign it (`D` / `hegn project unassign`) |
| `duplicate project path` / `nested inside` | Keep only one of the overlapping projects assigned |
| `already exported by running VM` | Stop the other VM (`S` / `hegn vm stop`) |
| `above max_projects_per_vm` | Unassign projects or raise the limit (max 32) |
| `primary project ... is not an exported member` | Set primary (`p` on VM screen or `hegn vm primary <vm> <project>`) |
| Network marker missing/outdated (or missing after reboot) | Run `hegn doctor --fix` or `sudo hegn network setup --user "$USER" --persist` |
| `ssh` / `ssh-keygen` missing | Install the OpenSSH client |
| Stale `session.json` metadata | Re-run start/stop/restore; hegn archives stale files to `run/stale-<ts>/` automatically |
| Root-owned `profile/bundle/files` | Next start replaces empty dirs automatically; non-empty prints the exact `sudo rm -rf` path |
| `preset install finished but '...' is not on PATH` / apt failure | Check `network = "guarded"` and DNS; inspect `hegn logs show <name>` |

---

## A VM cold-boots after a host reboot

A reboot stops every VM. To checkpoint running VMs during shutdown, install the systemd user unit:

1. Run `hegn doctor --fix` (or `!` → `s` → `y` in the TUI).
2. Enable lingering so the user manager still exists while you are logged out:
   `loginctl enable-linger "$USER"` (may require admin).
3. Confirm the `shutdown hook` line in `hegn doctor`; it should say the unit is installed.

A cold boot can still be expected: automatic resume only restores the newest checkpoint whose
**boot fingerprint** matches, and `snapshot_keep` may have pruned the right one. Seed invalidation
(project membership, `hegn vm apply`, network mode, SSH user, …) also forces a cold boot. See
[Snapshots](snapshots.md#checkpoint-on-host-shutdown).

## Attach after a host reboot

After a host reboot the network marker and TAP slice are gone, so a restore can
fail even though the VM itself is healthy. Run `hegn doctor --fix` (or re-run
`sudo hegn network setup --user "$USER" --persist`) before retrying.

If the VM was checkpointed on host shutdown, suspended by idle-suspend, or
suspended by quit-with-snapshot, `hegn attach` restores it from the checkpoint
named in `suspended.json` (reasons `shutdown`, `idle` and `quit`). If that
checkpoint no longer matches the current config or project membership, the guest
cold-boots; run `hegn vm apply <vm>` after membership changes to make the next
resume explicit. A VM stopped without a marker is not started by `attach`; use
`hegn vm start <vm>`.

---

## Permission denied after a `sudo` run

Running `hegn` under `sudo` can leave root-owned files inside `~/.local/state/hegn`,
`~/.local/share/hegn`, or `~/.config/hegn`.

- **Recommended fix:** Run `hegn doctor --fix` (or `!` → `s` in TUI). It detects owner/mode issues
  (`permissions` check) and hands ownership back to your user via `pkexec` or `sudo` without
  following symlinks.
- **Manual fix:**

  ```bash
  sudo chown -R -h -P --preserve-root "$(id -u):$(id -g)" -- \
    ~/.local/state/hegn ~/.local/share/hegn ~/.config/hegn
  ```

> [!CAUTION]
> Never delete `~/.local/state/hegn/network/hegnN.owner` or
> `~/.local/share/hegn/vms/<vm>/seed-generation` to silence permission errors — `hegn doctor --fix`
> restores ownership while preserving their slot/seed counters.

Always run `hegn` as your normal user; only network setup and `doctor --fix` elevate privileges.

---

## A project is not mounted

Changing membership while a VM runs does not hot-plug shares:

```bash
hegn vm apply <vm>   # or press A in the TUI (restarts VM and stops running agents)
```

Inside the guest, mounts live in a marked `/etc/fstab` block managed by `hegn-mounts.service`.
Failed mounts log `hegn:` errors to the serial boot log and lower `mounts=<ok>/<total>` in
`hegn-health`.

---

## Shell dotfile prompt or changed dotfile not installed

Before an interactive attach (`hegn attach`, `hegn open`, `hegn launch`,
`hegn vm shell`; SSH or `--serial`; CLI or TUI), hegn checks the host dotfile for
the VM's current shell in `~/.config/hegn/shell/` (`bashrc`, `zshrc` or
`config.fish`; override with `shell_dir` or `HEGN_SHELL_DIR`). If it exists and
its content hash or target differs from the last decision, hegn prompts. The CLI
prompt is `y/N` with default **No**; the TUI shows a shell-dotfile modal with
**Apply** / **Skip**.

- **Skip is remembered.** A skipped file is not asked again until its content
  changes (new hash). State is stored per VM in
  `~/.local/share/hegn/vms/<vm>/shell-dotfiles.json` (`0600`). Delete that file
  (or run `hegn vm rebuild` / `hegn vm delete`) to prompt again.
- **Apply manually:** `hegn shell sync <vm>` copies the current shell's dotfile
  immediately and requires SSH. It is also the non-interactive way to apply a
  pending file.
- **Non-interactive attach:** hegn prints a hint and leaves the file pending
  rather than blocking.
- **Serial attach:** the upload runs over the control-TAP SSH channel. If SSH is
  unreachable, hegn warns and continues the serial session; the file remains
  pending. Retry when SSH works or run `hegn shell sync <vm>`.
- **Upload failed:** the error is shown as a toast/dialog or CLI error and is not
  recorded as `applied`; the next attach asks again. Check SSH connectivity and
  `hegn doctor`.
- **Changing `shell` in `vm.toml`:** the new shell has a different dotfile
  (`bashrc` -> `~/.bashrc`, `zshrc` -> `~/.zshrc`, `config.fish` ->
  `~/.config/fish/config.fish` in the effective SSH user's home). The next attach
  asks for the new file; decisions are kept per shell.
- **Source rejected:** the host file must be a regular file of at most 1 MiB; a
  symlink to a regular file is allowed, directories/FIFOs/devices are rejected.
  Put the file in `shell_dir` with the fixed name for the selected shell.

---

## Shell changed or zsh/fish missing

`harness` is optional (`none` or an agent) and the login shell is selected
separately with `shell = "bash" | "zsh" | "fish"` in `config.toml` and
`vm.toml`.

- **Existing VMs:** run `hegn vm apply <vm>` (or restart the VM) to regenerate
  the cloud-init seed (v21) and re-run provisioning. This installs `zsh`/`fish`
  when selected, sets the login shell for `root`, the effective SSH user and the
  serial autologin user, and writes the fish snippets and PATH file. `hegn vm
  apply` restarts the VM and stops running agents. `hegn open` waits for
  provisioning before opening SSH.
- **Shell package install fails:** `zsh`/`fish` are installed by apt on first
  boot, so the VM needs `network = "guarded"` with working DNS during
  provisioning. Check the serial log with `hegn logs list --vm <vm>` and
  `hegn logs show <name>`.
- **Legacy `harness = "shell"`:** in `config.toml`, `vm.toml`, `hegn.toml`/project
  metadata and old session records it now reads as no harness (`none`). The CLI
  accepts `--harness shell` as a deprecated alias for `--harness none` and prints
  a hint; use `--shell bash|zsh|fish` to choose the login shell.
- **`hegn vm shell <vm>`:** runs the configured harness, or a maintenance login
  shell when the VM has no harness (or the `shell` launch selector is used).
- **Serial login still bash:** the provisioner sets the login shell after
  installing the package. Run `hegn vm apply <vm>` or restart the VM and wait for
  provisioning to finish.

---

## SSH cannot connect

`hegn` attaches over SSH on the control TAP (`hegnc<i>`) and never falls back to serial silently.

| Message | Fix |
| --- | --- |
| `Connection refused` | Wait for boot/cloud-init to finish, or run `A` / `hegn vm apply <vm>` |
| `Permission denied (publickey)` | Run `A` / `hegn vm apply <vm>` (regenerates seed) or `hegn vm rebuild <vm>` (new client key) |
| `Host key verification failed` | Run `A` / `hegn vm apply <vm>` (clears `known_hosts` and rotates host keys) |
| `Permission denied` on `ssh/known_hosts` | Re-run start/`apply` as your normal user (clears root-owned cache) |
| `missing guest_ip` / `missing ssh_user` | Pre-SSH session record: attach with `hegn attach --vm <vm> --serial`, then run `hegn vm apply <vm>` |
| SSH fails while data network works | Check `hegn doctor` for marker v3 & control TAPs; inspect `sudo nft list table inet hegn` |

Recovery path: `hegn attach --vm <vm> --serial` (or embedded terminal in the TUI).

---

## Landlock is not active

Cloud Hypervisor always runs with Landlock enabled. If `hegn doctor` reports `landlock` failing,
boot a Linux 6.2+ kernel with Landlock enabled (there is no switch to turn it off).

---

## Guest has no network

`Temporary failure in name resolution` usually means a host firewall (`ufw`, `firewalld`,
`iptables`) was enabled or reset after hegn's network setup. Re-run:

```bash
sudo hegn network setup --user "$USER" --persist
```

Note: `ping` (ICMP), LAN IPs, and IPv6 are blocked by design (`hegn-egress-drop` in `dmesg`). Test
with `curl` or `apt`. See [Networking](networking.md).

---

## Legacy v1 findings in `hegn doctor`

Optional `!` findings (`legacy instance dirs`, `legacy snapshots`, `legacy project keys`,
`deprecated config keys`) never fail `hegn doctor` and never delete anything. See
[Migrating to v2](migration-v2.md).
