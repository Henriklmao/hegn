# Migrating to v2

hegn v2 replaces the one-project-per-VM model with **projects + multi-project VMs** and **SSH
sessions over a control TAP**. There is no automatic migration from v1 instances.

---

## Upgrading an existing v2 install to SSH / control TAP

1. **Install OpenSSH client:** Ensure `ssh` and `ssh-keygen` are on `PATH` (`hegn doctor` checks
   both).
2. **Update the network guard to marker v3:**

   ```bash
   sudo hegn network setup --user "$USER" --persist
   ```

   Creates control TAPs (`hegnc0`–`hegnc15`) + control nftables rules (required even for
   `network = "off"`).
3. **Refresh running/stopped VMs:** `hegn vm apply <vm>` (or `hegn vm start <vm>`) regenerates the
   cloud-init seed (v21), configures `sshd`, rotates host keys, and authorizes the per-VM key.
4. **Snapshots & old sessions:** Pre-v3 snapshots (`hegn-snapshot-boot-v3`) are skipped on boot and
   refused on manual restore; take a fresh snapshot after `vm apply`. Use
   `hegn attach --vm <vm> --serial` if an already-running VM predates `guest_ip`/`ssh_user`.

---

## Upgrading to optional harness and separate login shell

`harness` is now optional (`none` or one of the seven agent harnesses), and the
login shell is selected separately with `shell = "bash" | "zsh" | "fish"`
(default `bash`).

- **Legacy `harness = "shell"`:** in `config.toml`, `vm.toml`, `hegn.toml`/project
  metadata and old session records it loads as no harness (`none`). The CLI
  accepts `--harness none`, and `--harness shell` remains a deprecated alias for
  `none` that prints a hint so existing scripts keep working. Pick the shell with
  `--shell bash|zsh|fish` (or `shell` in `config.toml` / `vm.toml`). An old
  `vm.toml` without `shell` uses `bash`.
- **Existing VMs:** run `hegn vm apply <vm>` (or restart the VM) to regenerate
  the cloud-init seed (v21) and re-run provisioning. This installs `zsh`/`fish`
  when selected, sets the login shell for `root`, the effective SSH user and the
  serial autologin user, and writes the fish snippets and PATH file. `hegn vm
  apply` restarts the VM and stops running agents; `hegn open` waits for
  provisioning before SSH.
- **Shell package network:** `zsh`/`fish` are installed by apt during first-boot
  provisioning, so `network = "guarded"` with working DNS is required until
  provisioning completes; `network = "off"` cannot install them.
- **Shell dotfiles:** host sources live in `~/.config/hegn/shell/` (`bashrc`,
  `zshrc`, `config.fish`; override with `shell_dir` or `HEGN_SHELL_DIR`) and are
  copied to the effective SSH user's home (`.bashrc`, `.zshrc`,
  `.config/fish/config.fish`). Interactive attaches (`attach`, `open`, `launch`,
  `vm shell`; SSH or `--serial`; CLI or TUI) prompt when the selected shell's file
  is new or changed: CLI `y/N` default No, TUI Apply/Skip. A skipped file is
  remembered per content hash in `<vms_dir>/<vm>/shell-dotfiles.json` until it
  changes or the state is reset (rebuild/delete or delete the file). Use
  `hegn shell sync <vm>` for an immediate manual copy (SSH required). On serial
  attach, upload uses control-TAP SSH; if SSH is unreachable hegn warns and
  continues serial with the file pending. Changing `shell` in `vm.toml` selects
  that shell's dotfile and asks on the next attach.

---

## Migrating from v1

### What v2 keeps vs ignores

| Item | v2 behaviour |
| --- | --- |
| Deprecated `config.toml` keys | `instances_dir` / `sandboxes_dir` → `vms_dir`; `shared_tag` → `share_tag_prefix`; `guest_mount` → `guest_projects_base` (warns; v1 default migrates to `/projects`) |
| v1 `hegn.toml` keys | `harness`, `packages`, `template` are ignored (move to `vm.toml`); a legacy `harness = "shell"` value reads as `none` |
| v1 `~/.local/share/hegn/instances` | Ignored and protected from import; never auto-deleted |
| v1 snapshots | Listed as `legacy`; never restored or auto-pruned |
| v1 session logs | Remain readable with `hegn logs` |

### Recreating a v1 instance

```bash
hegn vm create my-app --harness opencode --shell bash --vcpus 4 --memory 8192
hegn project import ~/code/my-app --vm my-app
hegn vm start my-app
```

For parallel checkouts of the same repo, use `hegn project fork <project>` (or `f` in the TUI).
Manually installed guest tools must be reinstalled or baked into a custom `rootfs_image`.

### Command mapping

| v1 | v2 |
| --- | --- |
| `hegn instance list` / `status <name>` | `hegn vm list` / `hegn vm show <name>` |
| `hegn instance create <project>` | `hegn vm create <vm>` + `hegn project assign <project> --vm <vm>` |
| `hegn instance start <name>` / `stop <name>` | `hegn vm start <vm>` (or `hegn open <project>`) / `hegn vm stop <vm>` |
| `hegn instance pause` / `resume` | Removed; use `hegn vm restart <vm>` or `hegn snapshot` |
| `hegn instance config <name>` / `delete <name>` | `hegn vm config <vm>` / `hegn vm delete <vm>` |
| `hegn instance clone <project>` | `hegn project fork <project> --name <name>` |

`hegn instance` remains as a hidden command that prints this mapping and exits `1`.
`hegn project create` no longer accepts `--harness` or `--package` (use `hegn vm create`).
