# TUI guide

`hegn` without a subcommand opens the terminal UI. This page lists the keys for each
screen. Press `?` anywhere for searchable context help, or `Space` for the action
palette, which lists every action with its key.

Destructive actions never confirm with `Enter`. Press `y` to confirm, `n` or `Esc`
to cancel. `Enter` leaves a confirmation open.

## Global keys

| Key | Action |
| --- | --- |
| `?` | Context help (type `/` to search) |
| `Space` | Action palette (type to filter, `Enter` runs) |
| `,` | Global settings |
| `P` | Project settings (`hegn.toml`) |
| `!` | Doctor: host checks and setup |
| `q` | Quit on the dashboard (may prompt for the selected VM); back to the dashboard on other screens |
| `Ctrl-C` | Quit (dashboard), following the same VM quit action |

The mouse works too: click a pane or row to select it, double-click to open,
click a hint chip to run its action, and use the wheel to scroll.

## Dashboard

Four panes: projects (`1`), VMs (`2`), details (`3`) and preview (`4`). The
dashboard never boots a VM on its own. Starting a VM happens when you open a
project or press `s` or `A`.

| Key | Action |
| --- | --- |
| `↑`/`↓` or `j`/`k` | Move the selection |
| `1`–`4` | Focus projects / VMs / details / preview |
| `Tab` / `Shift-Tab` | Next / previous pane |
| `/` | Filter projects. `Enter` opens the selection, `Esc` stops typing, `Esc` again clears the filter |
| `Enter` or `o` | Open the project and attach its VM over SSH. On the VMs pane: open the VM screen |
| `v` | Open the VM screen of the selected project |
| `c` | New project (tabs New, Link, Clone) |
| `h` | Link an existing directory (symlink, nothing is copied) |
| `a` | Assign the project to a VM |
| `f` | Fork the project (clone by default; `Tab` switches to worktree) |
| `d` | Delete the project. Asks for the git state, then `y` keeps the files and `f` deletes them |
| `D` | On the VMs pane: delete the VM. Otherwise: detach the project from its VM (files stay) |
| `n` | New VM |
| `S` / `A` | Stop / apply (restart) the VM of the selected project |
| `e` / `g` | Open the project in the editor / lazygit |
| `r` | Refresh |
| `t` | Show the project of the active console session |

In the New, Link and Clone tabs, `1`, `2` and `3` or `←`/`→` switch tabs, `Tab`
moves between fields, and `Enter` submits.

## Project screen

Opened from the dashboard with `Enter`. Four sections on the left: VM (`1`),
snapshots (`2`), health (`3`) and git (`4`). The terminal (serial console) is on the
right.

| Key | Action |
| --- | --- |
| `1`–`4` | Focus VM / snapshots / health / git |
| `Tab` / `Shift-Tab` | Next / previous section |
| `↑`/`↓` or `j`/`k` | Move inside the section |
| `Enter` | VM section: attach the VM over SSH. Snapshots section: restore the selected snapshot |
| `a` | Open the terminal in insert mode (starts the VM if needed) |
| `i` or `t` | Focus the terminal in normal mode |
| `L` | Launch the configured agent or command |
| `M` or `f` | Fork the project |
| `S` / `A` | Stop / apply the VM |
| `v` | Open the VM screen |
| `e` | VM section: edit `vm.toml`. Otherwise: open the project in the editor |
| `g` | Open the project in lazygit |
| `n` | Snapshots section: new snapshot |
| `d` | Snapshots section: delete snapshot. VM section: detach the project |
| `D` | Delete the VM |
| `c` | Git section: create a git checkpoint |
| `r` | Refresh |
| `Esc` | From the terminal back to the sections; from the sections back to the dashboard |
| `←` | Back to the dashboard (in normal mode; the VM keeps running) |
| `Ctrl-B` or `Ctrl-]` | Back to the dashboard from any mode |

## VM screen

Opened with `v` from the dashboard or the project screen. Lists the projects of one
VM and its state. Sections: projects (`1`), snapshots (`2`), tools (`3`) and health
(`4`).

| Key | Action |
| --- | --- |
| `1`–`4` | Focus projects / snapshots / tools / health |
| `Tab` / `Shift-Tab` | Next / previous section |
| `↑`/`↓` or `j`/`k` | Move inside the section |
| `Enter` | Projects: open the member project and attach. Snapshots: restore. Tools: attach over SSH |
| `s` | Attach the VM over SSH, starting it if needed |
| `u` | Check the VM for guest updates online and open the **Updates** modal |
| `S` / `A` | Stop / apply (restart) the VM |
| `a` | Assign an unassigned project to this VM |
| `p` | Make the selected project the primary (default working directory) |
| `f` | Fork the selected project |
| `d` | Projects section: detach the selected project (the VM and other projects stay). Snapshots section: delete the snapshot |
| `n` | Snapshots section: new snapshot. Otherwise: new VM |
| `e` | Edit this VM's `vm.toml` |
| `D` | Delete the VM |
| `r` | Refresh |
| `Esc`, `←` or `q` | Back to the dashboard |

Detaching a project never deletes its files. Worktrees inherit their parent's VM,
so they cannot be made primary or detached on their own.

## Terminal (serial console)

The terminal on the project screen is the VM's serial console. It is for boot
progress, provisioning and recovery. It opens in **normal** mode, where keys are
hegn shortcuts and nothing is sent to the guest.

| Key | Action |
| --- | --- |
| `i` or `a` | Insert mode: typed text is collected on a command line |
| `Enter` (insert) | Check the command with tirith-core, then send it. Warn or block opens the security prompt |
| `Esc` | Insert mode to normal mode; normal mode to the sections |
| `Ctrl-C` / `Ctrl-D` | Send interrupt / end-of-input to the guest (insert mode) |
| `Ctrl-U` | Clear the command line (insert mode) |
| `Ctrl-L` | Clear the scrollback |
| `PgUp` / `PgDn` | Scroll the output |
| `Home` / `End` | Oldest / newest output |
| `Ctrl-B` or `Ctrl-]` | Back to the dashboard |

For a shell in the guest, use `Enter` or `s` on the VM section or the VM screen, or
the palette item *Attach external console*. That opens an external SSH session and
suspends the TUI until you exit. See [Sessions, attach and logs](sessions-and-logs.md).

## Dialogs

### Updates

hegn tracks guest updates for harness CLIs, apt packages and toolchains and
surfaces them in the TUI:

- **Settings:** the global settings editor (`,`) has an **Updates** page on key
  `4` (or `]`) for update mode, check interval, attach prompt, backup mode,
  backup retention and `allow_major`. The VM editor (`e`) shows **Update mode**
  and **Update interval** as optional per-VM overrides: unset values display
  **inherit** and follow the global policy.
- **Badges:** the dashboard VM row shows `↑N` for pending guest updates
  (harness, packages, toolchains) and `↻` while an apply is in flight. Host-only
  notes (base image, host tools) do not create a badge.
- **VM screen:** `u` runs a check (with progress) and opens the modal. The
  **Tools** and **Health** sections show the update line (harness versions,
  last check, last result) and a base-image hint; an outdated base image
  recommends `hegn vm rebuild`, while unknown provenance is not flagged.
- **Palette:** **Check for updates** (`u` on the VM screen), **Apply updates…**
  and **Update status** (read-only view of the persisted state).

The **Updates** modal lists the categories and versions:

| Key | Action |
| --- | --- |
| `↑`/`↓` or `k`/`j` | Move between rows |
| `Enter` or `Space` | Toggle the selected category (or major opt-in) |
| `m` | Toggle **Allow major updates** (off by default unless `allow_major` is configured) |
| `a` | Apply the selected categories |
| `Esc` or `n` | Close the modal |

Categories with available updates are preselected. Pressing `a` with no
category selected shows an error and stays open. Manual applies cover all
package updates; major harness upgrades require the `m` toggle (or `--major` /
`allow_major`). A successful apply closes the modal and resumes any attach that
was waiting; a failure keeps the modal open with the error. While an apply is
running, toggles are ignored and progress is shown. Closing the modal records
the current update fingerprint in `prompted_fingerprint`, so it does not reopen
for the same set of updates; a new fingerprint opens it again.

**Attach gating:** before an embedded/SSH attach or project VM start, if the
effective mode is not `off`, `prompt_on_attach` is enabled, and the stored
fingerprint differs from `prompted_fingerprint`, the TUI opens the modal first.
A fresh stored check opens immediately; a stale or missing check opens with a
spinner and requests a background check. If that check finds no new fingerprint
(or the helper is missing/errors), the modal closes and the attach continues. A
new fingerprint waits for your decision. Closing the modal resumes the held
attach.

**Background worker:** for a running VM whose effective mode is not `off`,
`hegn` starts the detached `hegn __updatewatch --vm <vm>` worker. It checks at
`check_interval_hours` (with backoff on failure) and, in `mode = "security"`,
applies eligible security package and non-major harness patch updates only
while the VM is idle. Stopped VMs are never booted for checks or updates, and
the worker exits when the VM stops or is deleted. After upgrading hegn, restart
a running VM (or `hegn vm apply <vm>`) so cloud-init installs the current guest
helper.

### Shell dotfile

Before an attach or project VM start, if the host dotfile for the VM's shell
(`~/.config/hegn/shell/<bashrc|zshrc|config.fish>` or `shell_dir`) changed since
the last decision, the **Shell dotfile** modal shows the source path, shell and
guest target.

| Key | Action |
| --- | --- |
| `y` or `a` | Apply: upload over SSH in the background and record `applied` |
| `n`, `s` or `Esc` | Skip: remember the current content hash as `skipped` |
| `j`/`k`, `↑`/`↓`, `PgDn`/`PgUp` | Scroll long dotfiles on small terminals |

The held attach resumes immediately after the decision; an Apply upload runs
in the background (the attach owns any VM boot and its provisioning progress).
A failed upload shows an error toast, does not record `applied`, and the next
attach asks again. Once skipped, the same content is not asked again until the
file changes. See [Shell dotfiles](sessions-and-logs.md#shell-dotfiles).

### Quit prompt

When you quit while a running VM is targeted, the TUI follows that VM's
`quit_action` (in `vm.toml`, seeded from `config.toml`):

- `leave` quits immediately and keeps the VM running.
- `suspend` suspends the VM with a snapshot and quits only after the VM has
  stopped. The suspend writes `suspended.json` with reason `quit`, so
  `hegn attach` restores the checkpoint instead of booting a fresh guest.
- `ask` (the default) opens the quit prompt.

The target is chosen in this order: the attached console, the open VM screen,
then the dashboard VM selection. Other running VMs are never touched. With no
running target, `q` quits immediately as before.

*Stop with snapshot* on the quit prompt follows the same `suspend` path: the TUI
checkpoints the VM, writes `suspended.json` with reason `quit`, waits for the VM
to stop and only then exits. The TUI stays open if the suspend fails, and a later
`hegn attach` restores the checkpoint.

| Key | Action |
| --- | --- |
| `↑`/`↓` or `j`/`k` | Switch between *Leave running* and *Stop with snapshot* |
| `Enter` | Confirm the highlighted action |
| `Space` | Toggle *Remember for this VM* |
| `n` or `l` | Choose *Leave running* and quit |
| `s` | Choose *Stop with snapshot* and quit |
| `Esc` or `q` | Cancel and stay in the TUI (the VM keeps running) |

*Remember for this VM* saves the choice to that VM's `vm.toml`; the global
`config.toml` is not changed. If the choice cannot be saved, an error modal opens
and the TUI stays open so you can retry.

### Confirmations

`y` confirms, `n` or `Esc` cancels. Used for deleting projects, VMs and snapshots,
restoring a snapshot and applying a VM after an assignment.

Deleting a VM asks twice. The second question is `y` to delete the VM directory and
its workspaces, or `n` to keep the files and only unassign the projects.

### Help (`?`)

| Key | Action |
| --- | --- |
| `/` | Search keys, mouse gestures, actions and CLI commands. Every word must match |
| `Esc` | Stop searching, keep the results. Press again to clear the query, again to close |
| `↑`/`↓`, `j`/`k`, `PgUp`/`PgDn` | Scroll |
| `q`, `?` or `Enter` | Close |

### Doctor (`!`)

The doctor opens automatically on first start when something is missing, and after
a VM start or attach fails.

| Key | Action |
| --- | --- |
| `s` | Set up everything that is missing (confirm with `y`). Same as `hegn doctor --fix` |
| `d` | Download and verify the missing VM images, in the background |
| `r` | Run all checks again |
| `↑`/`↓`, `PgUp`/`PgDn` | Scroll |
| `Esc` or `q` | Close |

Setup may ask for root rights through `pkexec` (or `sudo` if `pkexec` is not
installed). Optional findings are marked with `!` and never fail the report.

### Shell completions (first start)

On the first TUI launch in `bash`, `zsh`, or `fish` (when `$SHELL` matches one of
them and completions are not installed yet), hegn asks once whether to install CLI
completions for that shell (`y` installs, `n`/`Esc` skips). If the doctor opens
first, the completions prompt appears once the doctor closes. You can install or
print completions anytime later with `hegn completions`. The generated scripts
complete project, VM, snapshot and harness names dynamically when `hegn` is on
`PATH`.

### Security prompt

Shown when a terminal command is flagged, or when a clone is rated as a warning.

| Key | Action |
| --- | --- |
| `a` | Allow this command once |
| `c` | Create a git checkpoint, then allow the command |
| `d` or `Esc` | Deny the command |

`Enter` does not allow a flagged command; the prompt stays open. More in
[Security](security.md).

### Snapshots

On the project or VM screen, in the snapshots section:

| Key | Action |
| --- | --- |
| `n` | Create a snapshot |
| `Enter` | Restore the selected snapshot (asks for `y`) |
| `d` | Delete the selected snapshot (asks for `y`) |

A restore runs in the background. The console reconnects when it finishes. See
[Snapshots](snapshots.md).
