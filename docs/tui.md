# TUI guide

The terminal UI opens when you run `hegn` without a subcommand. This page lists
every key and explains what each screen does.

- [Dashboard](#dashboard)
- [Project screen](#project-screen)
- [VM screen](#vm-screen)
- [Help](#help-modal)
- [Snapshots](#snapshot-panel)
- [Terminal](#terminal-guest-serial-console)
- [Doctor](#doctor-modal)
- [Security prompt](#security-modal)
- [Theming](#theming)

Only the focused pane or section shows its actions as clickable hint chips;
inactive panes and sections render no hint row. The footer carries only the four
pane tabs and the global `Space`, `?` and `q` actions. Hovering a chip
highlights it, and keyboard input clears the hover state.

Every action is also reachable with the mouse: click a pane title or section
header to focus it, click a row to select it, double-click a row to open or
attach, and click a hint chip to run its action. Dialogs focus a field when you
click its row, switch tabs by clicking them, and step values by clicking the
left or right side of the value. The mouse wheel scrolls the focused list or
dialog. While a dialog is open it owns the footer; the screen footer behind it
is hidden.

---

## Dashboard

The dashboard is a 2×2 workspace: projects, all VMs, details and preview. Pane
titles carry `[1]`–`[4]` badges (projects, VMs, details, preview); the footer
tabs are unnumbered. It never boots a VM.

Each project row shows a VM badge (`⬢ <vm>` or `unassigned`). The details pane
shows harness, toolchain configs and git state; the preview shows the newest
snapshot and the guest mount path.

| Key | Action |
| --- | --- |
| `1` / `2` / `3` / `4` | Focus projects / VMs / details / preview |
| `↑`/`↓`, `j`/`k` | Move the selection in the focused pane |
| `Enter` (VMs) | Open the selected VM screen |
| `Enter` / `o` (projects, details, preview) | Open the project screen and attach its VM over SSH |
| `s` (VMs) | Attach the selected project's VM over SSH, starting it if needed |
| `/` | Filter projects |
| `v` | Open the selected project's VM screen |
| `c` | Create a project |
| `h` | Import an existing directory (symlink, no copy) |
| `a` | Assign the selected project to a VM |
| `f` | Fork the selected project (clone or worktree) |
| `D` | Delete the selected VM (VM pane) or detach the selected project from its VM |
| `n` | Create a VM |
| `d` | Delete a project. Shows the git status first, then asks whether to delete the files too. |
| `S` / `A` | Stop / apply (restart) the selected project's VM |
| `e` / `g` | Editor / lazygit |
| `r` | Refresh projects and VMs |
| `Space` | Action palette (settings, doctor, images, configs, …) |
| `,` | Global settings |
| `!` | Run doctor |
| `?` | Help |
| `q` | Quit |
| `Tab` / `Shift-Tab` | Cycle panes (forward / backward) |
| `Esc` | Clear the filter |

The action palette lists actions with their shortcuts. Its filter matches both
the label and the shortcut text.

The add-project modal (New, Link and Clone tabs) keeps its own dialog while a
clone runs. If you open another dialog meanwhile, the finished clone is reported
as a toast with its path instead of replacing the dialog you opened.

---

## Project screen

The title bar shows `hegn ▸ <project> · <vm>`, the project path and the VM state.
The page has four numbered sections:

1. VM (state, tool profile, mount path, sibling projects),
2. snapshots,
3. health,
4. git.

The terminal is a single line until you open it.

The split view stacks the four sections on the left at 45 % and puts the
terminal on the right. Selecting or focusing a section keeps that layout; the
terminal only takes the full width when it is too narrow for both columns.

| Key | Action |
| --- | --- |
| `1` / `2` / `3` / `4` | VM / snapshots / health / git |
| `Tab` / `Shift-Tab` | Cycle through the sections (forward / backward) |
| `↑`/`↓`, `j`/`k` | Move inside the focused section |
| `Enter` (VM) | Attach the VM over SSH, starting it if needed |
| `Enter` (snapshots) | Restore the selected snapshot |
| `v` | Open the VM screen (projects, snapshots, tools, health) |
| `i` | Focus the terminal in normal mode |
| `a` | Open the terminal in insert mode (starts the VM if needed) |
| `L` | Launch the configured agent or command in its terminal integration |
| `Esc` | Leave insert mode or terminal focus; again back to the dashboard |
| `←` | Back to the dashboard (the VM keeps running) |
| `Ctrl-B` / `Ctrl-]` | Back to the dashboard from any mode |
| `n` | New snapshot (snapshots section) |
| `M` / `f` | Fork the project into a clone or worktree |
| `S` / `A` | Stop / apply (restart) the VM |
| `d` | Detach the project (VM section) or delete the selected snapshot (snapshots section) |
| `D` | Delete the VM |
| `e` (VM section) | VM settings editor (`vm.toml`) |
| `c` (git section) | Create a git checkpoint |
| `e` / `g` | Editor / lazygit for the project |
| `Space` | Action palette (project settings, global settings, doctor, …) |
| `P` | Project settings (`hegn.toml` + read-only export flag) |
| `,` | Global settings |
| `!` | Run doctor |
| `q` / `Esc` | Back to the dashboard |
| `?` | Help |

`i` focuses the terminal in normal mode; `Esc` returns to the sections.
Pressing a section number, clicking a section or cycling with `Tab`/`Shift-Tab`
only moves focus: the split layout stays, with the sections on the left and the
terminal on the right. When the terminal has focus, no section hints are shown.
On terminals too narrow for both columns, the terminal takes the full width and
the sections are hidden.

The VM section shows the primary marker, read-only status and sibling projects.
`Enter` attaches; the terminal title and header carry `project · vm`.

Destructive actions are never confirmed with `Enter`. Deleting a VM, snapshot or
project, restoring a snapshot, and allowing a flagged command require an explicit
key: `y` for most prompts, `a` for the security prompt. Pressing `Enter` keeps the
confirmation open.

The project delete dialog first shows the branch, the sync state and the number
of changed files. `y` removes the project from the dashboard and keeps its files;
`f` also deletes the directory. An imported project only loses its symlink. Its
original directory is never touched. The project's VM is never deleted here.

---

## VM screen

Press `v` on the dashboard or the project screen to open the VM screen. It has
four numbered sections:

1. Projects (members, kind, read-only and primary markers),
2. snapshots,
3. tools (harness, resources, extra packages, provisioning state),
4. health.

| Key | Action |
| --- | --- |
| `1` / `2` / `3` / `4` | Projects / snapshots / tools / health |
| `Tab` / `Shift-Tab` | Cycle through the sections (forward / backward) |
| `↑`/`↓`, `j`/`k` | Move inside the focused section |
| `Enter` (projects) | Open the member project and attach the VM over SSH |
| `Enter` (snapshots) | Restore the selected snapshot |
| `Enter` (tools) | Attach the VM over SSH, starting it if needed |
| `s` | Attach the VM over SSH, starting it if needed |
| `S` / `A` | Stop / apply (restart) the VM |
| `p` | Make the selected project the primary (default attach directory) |
| `a` | Assign an unassigned project to this VM |
| `f` | Fork the selected project into a clone or worktree |
| `d` (projects) | Detach the selected project; the VM and other members stay |
| `d` (snapshots) | Delete the selected snapshot |
| `D` | Delete the VM |
| `n` (snapshots) | New snapshot |
| `n` | Create another VM |
| `e` | Edit this VM's `vm.toml` |
| `Space` | Action palette (global settings, doctor, images, …) |
| `,` | Global settings |
| `!` | Run doctor |
| `r` | Refresh VMs, projects and snapshots |
| `Esc` / `←` / `q` | Back to the dashboard |
| `?` | Help |

Creating a VM (`n` on the dashboard, or `n` outside the snapshots section here)
opens a form for name, harness, vCPUs, memory and extra packages. Editing an
existing VM uses `e`, which opens `vm.toml` in the settings editor.

Keys that act on a VM that is not implied by an open project — delete, VM
settings and launch — use the VM screen's open VM, or the VM whose console is
attached. A VM that merely appears in the dashboard list is not treated as
selected: those actions ask you to select a VM instead of acting on the first
entry in the list. Stop and apply still act on the open project's VM or the
selected dashboard row.

Assigning a project opens a candidate list and a read-only toggle. The first
project assigned to an empty VM applies automatically without a prompt, so the
VM boots and its harness setup starts immediately. Later assignments ask whether
to restart the VM now with `hegn vm apply`. Answer `n`/`Esc` to apply later; the
health section then shows `apply required · hegn vm apply <vm>` until an apply
succeeds. Forking opens the
fork modal: `Tab` toggles between the isolated clone default and the nested
worktree, `Enter` creates it, and `Esc` cancels. Detaching asks for confirmation
and never deletes project files.

Deleting a VM asks twice. The first confirmation names the harness and member
count and states that external projects are unassigned, never deleted. The
second offers `y` to delete files (the VM directory and managed workspaces) or
`n` to keep files (unassign every project and leave the VM directory in place).
`Esc` cancels.

There is no separate VM list screen. Projects are the dashboard rows, and the VM
screen lists the members of one VM.

---

## Help modal

Open it with `?`. Type `/` to search keys, mouse gestures, actions and CLI commands.
Every word you type must match.

- `Esc` stops searching and keeps the results.
- A second `Esc` clears the query.
- A third `Esc` closes the modal.

On narrow terminals the key sits on its own line and the description below it. A
scrollbar appears when the list is taller than the window. Drag it with the mouse,
or use `↑`/`↓`, `j`/`k` and `PgUp`/`PgDn`.

| Key | Action |
| --- | --- |
| `/` | Search the keybinding list |
| `Esc` | Stop searching, then clear the query, then close |
| `↑`/`↓`, `j`/`k` | Scroll the list |
| `PgUp` / `PgDn` | Scroll one page |

The doctor and security modals scroll the same way. Mouse wheel and dragging
work in every modal that overflows. All modals size themselves to the terminal
and keep their buttons visible, wrapping them onto another row when needed.
Long SSH attach failures open the same scrollable error modal instead of a
one-line toast, so the full recovery hint stays readable.

---

## Snapshot panel

| Key | Action |
| --- | --- |
| `Enter` | Restore the selected snapshot |
| `n` | Create a snapshot |
| `d` | Delete the selected snapshot |

A restore runs in the background: a toast reports `restoring snapshot <name>…`,
the console reattaches when it finishes, and a failure is reported as a toast
instead of blocking the UI.

More on snapshots in [Snapshots](snapshots.md).

---

## Terminal (guest serial console)

The embedded terminal is a pane inside the project screen and stays on the
**serial console**. It opens in **normal** mode. In normal mode, keys are hegn
shortcuts and nothing reaches the guest. Press `i` or `a` to enter **insert**
mode and type commands. `Esc` returns to normal mode, and then to the section
headers. The pane stays open. Every mode buffers the line and checks it before
it is sent; the legacy raw label uses the same inspected path, so there is no
unchecked passthrough.

The TUI does not embed SSH, tabs or a VT emulator. `Enter`/`s` open an
external SSH session in the current terminal; each one gets its own guest PTY.
The session starts in the selected member's guest directory and exports
`HEGN_PROJECT`/`HEGN_WORKSPACE`; with no project selected it falls back to the
VM primary, and a VM without a primary member stays in `$HOME`. A missing mount
does not kill the session: the `cd` prints one warning and the shell or command
continues from the current directory. Only one attach runs at a time: a second
`Enter`/`s` for the same VM says the attach is already in progress, and a queued
attach is dropped with `attach target changed` if you switch project or VM
before sshd is ready.
The serial pane is still there for boot, provisioning, recovery and checked
input. If a running VM has no `guest_ip`/`ssh_user` in its session record, the
TUI reports it and points at `hegn attach --vm <vm> --serial`.

| Key | Action |
| --- | --- |
| `i` / `t` | Focus the terminal in normal mode |
| `a` | Open the terminal in insert mode |
| `L` | Launch the configured agent or command |
| `Esc` | Insert → normal. Normal → section headers. |
| `←` | Return to the dashboard (the VM keeps running) |
| `M` / `f` | Fork the open project into a clone or worktree |
| `Enter` | In insert mode: check the command with `tirith-core`, then send it |
| `Space` → Attach external console (from the sections) | Leave the TUI and open an external SSH session via `hegn attach` |
| `Ctrl-B` / `Ctrl-]` | Return to the dashboard from any mode |
| `PgUp` / `PgDn` | Scroll the output |
| `Ctrl-L` | Clear the scrollback |

The output pane shows the live scrollback. Line endings from the serial console
are handled correctly, so every line the guest printed stays visible.

---

## Doctor modal

| Key | Action |
| --- | --- |
| `s` | Set up everything that is shown as missing (after a confirmation) |
| `d` | Download and verify the missing VM images (in the background) |
| `r` | Run all checks again |
| `Esc` / `q` | Close |

The doctor opens on the first start when setup is available or a required check
fails. It also opens after a VM start or attach failure.

`s` is the one setup entry point. It repairs root-owned or unreadable state from
an earlier sudo run, creates missing directories and the config, downloads the
pinned images, and applies the control/guarded network through `pkexec`
(preferred when installed) or `sudo` when needed. The report also checks
`ssh`/`ssh-keygen`, the
network marker and the control TAPs. Every step can be repeated safely. Image downloads run in
the background, and a notification in the bottom-right corner shows the progress.
The same work is available from the command line as `hegn doctor --fix`.

Optional findings are marked `!`. That includes lazygit, `$EDITOR` and the legacy
v1 checks. They never make the report fail, and no legacy state is deleted.

---

## Security modal

| Key | Action |
| --- | --- |
| `a` | Allow the flagged command once |
| `c` | Create a git checkpoint, then allow the command |
| `d` / `Esc` | Deny the command |

`Enter` never allows a flagged command. It leaves the prompt open. Every action
is available as a chip in the modal. More about the checks in
[Security](security.md).

---

## Theming

The TUI uses your terminal's own foreground and background colours and its ANSI
palette. hegn does not paint a full-screen background. Your existing dark or light
terminal theme therefore works unchanged. Only selected rows, badges and
diagnostic cells use a small ANSI background colour.
