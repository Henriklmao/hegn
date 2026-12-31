//! Rendering of the cloud-init `user-data` and `meta-data` documents.
//!
//! The user-data is a single YAML cloud-config that creates the `hegn` account,
//! mounts every exported project at its own guest path below
//! `guest_projects_base` (no `/workspace` symlink), installs the provisioner,
//! update helper, health check and serial autologin units, and optionally
//! exports local endpoints and applies the harness profile on every boot.
//!
//! hegn owns one marked block in the guest `/etc/fstab`
//! (`# >>> hegn mounts` … `# <<< hegn mounts`) and every virtiofs row below the
//! guest projects base. `hegn-mounts.service` runs on every boot, drops every
//! virtiofs row below that base from `/etc/fstab`, rewrites hegn's block from
//! the current plan, unmounts every existing virtiofs mount below the base
//! (including a member mounted with a stale tag or mode), and mounts each
//! planned member afresh. Creating a mount target or mounting it is never
//! silenced: each failure prints a `hegn:` line on stderr, the remaining mounts
//! still run, and the mount step exits non-zero so cloud-init and systemd show
//! the error.
//!
//! Every login path — the TUI `attach`, the serial console and SSH — starts in
//! `$HOME`. A profile snippet therefore `cd`s into the primary member's guest
//! path only when the shell is still in `$HOME` and that path is a real
//! mountpoint; otherwise it stays in `$HOME` and prints one hint.
//!
//! A VM provisioned by an older seed still carries the legacy `/workspace`
//! symlink in its rootfs; cloud-init never deletes files that vanished from
//! user-data, so `runcmd` removes it once when it is still a real symlink.

use hegn_agent::profile::{PROFILE_GUEST_MOUNT, PROFILE_SHARE_TAG, ProfileShare, apply_script};
use hegn_agent::provision::{
    CLAUDE_HOOKS_INSTALLER_PATH, HERDR_NOTIFY_PATH, HERDR_SHELL_HOOK_PATH,
    OPENCODE_PLUGIN_RELATIVE_PATH, OPENCODE_PLUGIN_TEMPLATE_PATH, ProvisionPlan,
    claude_hooks_installer, herdr_notify_script, herdr_shell_hook, opencode_herdr_plugin,
};
use hegn_agent::update::UpdatePlan;
use hegn_config::Harness;
use hegn_config::vm::SshUser;
use hegn_shared::text::{fish_quote, shell_quote};

use super::network::EndpointEnv;
use super::seed::{MountSpec, SeedIdentity};

pub(super) fn meta_data(instance_id: &str, vm: &str) -> String {
    format!("instance-id: {instance_id}\nlocal-hostname: {vm}\n")
}

#[cfg(test)]
#[allow(clippy::too_many_arguments)]
pub(super) fn user_data(
    mounts: &[MountSpec],
    primary_guest: &str,
    provision: &ProvisionPlan,
    update: &UpdatePlan,
    profile: Option<&ProfileShare>,
    endpoints: Option<&EndpointEnv>,
    credential_hardening: bool,
    identity: &SeedIdentity<'_>,
) -> String {
    user_data_with_id(
        mounts,
        primary_guest,
        provision,
        update,
        profile,
        endpoints,
        credential_hardening,
        "0",
        identity,
    )
}

/// Render the cloud-config for a concrete cloud-init instance id.
///
/// The id also tags the provision marker, so a new seed re-runs the harness
/// setup while an unchanged seed stays idempotent.
#[allow(clippy::too_many_arguments)]
pub(super) fn user_data_with_id(
    mounts: &[MountSpec],
    primary_guest: &str,
    provision: &ProvisionPlan,
    update: &UpdatePlan,
    profile: Option<&ProfileShare>,
    endpoints: Option<&EndpointEnv>,
    credential_hardening: bool,
    provision_id: &str,
    identity: &SeedIdentity<'_>,
) -> String {
    let vm = identity.vm;
    let project = identity.project;
    let workspace = identity.workspace;
    let ssh_user = identity.ssh_user;
    let ssh_public_key = identity.ssh_public_key;
    let harness = provision.harness.map(Harness::label).unwrap_or("none");
    let permit_root_login = if ssh_user == SshUser::Root {
        "prohibit-password"
    } else {
        "no"
    };
    let sshd_config = format!(
        "Port 22\n\
         AddressFamily inet\n\
         PasswordAuthentication no\n\
         KbdInteractiveAuthentication no\n\
         PubkeyAuthentication yes\n\
         AuthenticationMethods publickey\n\
         PermitRootLogin {permit_root_login}\n\
         AllowUsers {user}\n\
         AuthorizedKeysFile /etc/ssh/authorized_keys/%u\n\
         UseDNS no\n\
         AllowAgentForwarding no\n\
         AllowTcpForwarding no\n\
         X11Forwarding no\n\
         PermitTunnel no\n\
         GatewayPorts no\n\
         PermitUserEnvironment no\n\
         MaxAuthTries 3\n\
         MaxSessions 10\n\
         AcceptEnv HEGN_*\n",
        user = ssh_user.as_str()
    );
    // Only the selected account keeps a key file. The other names are
    // reserved cloud-image accounts, so a key left behind by a previous seed
    // must not survive.
    let stale_keys = ["root", "hegn", "ubuntu"]
        .iter()
        .filter(|user| **user != ssh_user.as_str())
        .map(|user| format!("/etc/ssh/authorized_keys/{user}"))
        .collect::<Vec<_>>()
        .join(" ");
    let identity_script = format!(
        "# Generated by hegn: guest identity for SSH and the serial console.\n\
         export HEGN_VM={vm}\n\
         export HEGN_PROJECT={project}\n\
         export HEGN_HARNESS={harness}\n\
         export HEGN_WORKSPACE={workspace}\n\
         case $- in\n\
         \x20 *i*)\n\
         \x20   if [ -n \"${{PS1:-}}\" ]; then\n\
         \x20     PS1=\"({vm_prompt}) $PS1\"\n\
         \x20   fi\n\
         \x20   ;;\n\
         esac\n",
        vm = shell_quote(vm),
        project = shell_quote(project),
        harness = shell_quote(harness),
        workspace = shell_quote(workspace),
        vm_prompt = vm,
    );
    let motd = format!(
        "hegn · {project} · {workspace}\nVM {vm} · harness {harness}\n\n\
         Serial recovery: hegn attach --vm {vm} --serial\n"
    );
    let issue = format!("hegn · {project} · {workspace}\nVM {vm} · harness {harness}\n");
    let script = indent(&provision.script_with_id(provision_id), 6);
    let update_script = indent(&update.script(), 6);
    let update_unit = indent(&update.systemd_unit(), 6);
    let endpoint_file = match endpoints {
        Some(env) => format!(
            "  - path: /etc/profile.d/hegn-endpoints.sh\n\
             \x20   permissions: '0644'\n\
             \x20   content: |\n{}\n\
             \x20 - path: /etc/fish/conf.d/hegn-endpoints.fish\n\
             \x20   permissions: '0644'\n\
             \x20   content: |\n{}\n",
            indent(&env.posix, 6),
            indent(&env.fish, 6)
        ),
        None => String::new(),
    };
    let profile_file = match profile {
        Some(_) => {
            let apply = indent(
                &apply_script(ssh_user, SshUser::serial_autologin(credential_hardening)),
                6,
            );
            format!(
                "  - path: /usr/local/sbin/hegn-apply-profile\n\
                 \x20   permissions: '0700'\n\
                 \x20   content: |\n{apply}\n"
            )
        }
        None => String::new(),
    };
    // Guest side of the herdr bridge. The plugin is written to a root-owned
    // template and then installed into the active SSH user's home as that
    // user, so root never writes through paths inside an unprivileged home.
    let ssh_home = match ssh_user {
        SshUser::Root => "/root",
        SshUser::Hegn => "/home/hegn",
        SshUser::Ubuntu => "/home/ubuntu",
    };
    let ssh_user_name = ssh_user.as_str();
    let claude_hooks_path = CLAUDE_HOOKS_INSTALLER_PATH;
    let opencode_config = format!("{ssh_home}/.config");
    let opencode_dir = format!("{opencode_config}/opencode");
    let opencode_plugins_dir = format!("{opencode_dir}/plugins");
    let opencode_plugin_path = format!("{ssh_home}/{OPENCODE_PLUGIN_RELATIVE_PATH}");
    let opencode_plugin_template = OPENCODE_PLUGIN_TEMPLATE_PATH;
    let herdr_notify_file = indent(&herdr_notify_script(), 6);
    let herdr_shell_file = indent(&herdr_shell_hook(), 6);
    let claude_hooks_file = indent(&claude_hooks_installer(ssh_home), 6);
    let opencode_plugin_file = indent(opencode_herdr_plugin(), 6);
    let herdr_files = format!(
        r#"  - path: {herdr_notify_path}
    permissions: '0755'
    owner: root:root
    content: |
{herdr_notify}
  - path: {herdr_shell_hook_path}
    permissions: '0644'
    owner: root:root
    content: |
{herdr_shell}
  - path: {claude_hooks_path}
    permissions: '0755'
    owner: root:root
    content: |
{claude_hooks}
  - path: {opencode_plugin_template}
    permissions: '0644'
    owner: root:root
    content: |
{opencode_plugin}
"#,
        herdr_notify_path = HERDR_NOTIFY_PATH,
        herdr_notify = herdr_notify_file,
        herdr_shell_hook_path = HERDR_SHELL_HOOK_PATH,
        herdr_shell = herdr_shell_file,
        claude_hooks_path = CLAUDE_HOOKS_INSTALLER_PATH,
        claude_hooks = claude_hooks_file,
        opencode_plugin_template = opencode_plugin_template,
        opencode_plugin = opencode_plugin_file,
    );
    let guest_base = primary_guest
        .rsplit_once('/')
        .map(|(base, _)| base)
        .filter(|base| !base.is_empty())
        .unwrap_or("/projects");
    let mounts_script = indent(&mount_script(mounts, guest_base, profile.is_some()), 6);
    let safe_directories: String = mounts
        .iter()
        .map(|mount| format!("      directory = {}\n", mount.guest_path))
        .collect();
    let mount_checks: String = mounts
        .iter()
        .map(|mount| {
            format!(
                "      if mountpoint -q {target} 2>/dev/null && awk -v tag={tag} -v target={target} '$1 == tag && $2 == target && $3 == \"virtiofs\" {{ found = 1 }} END {{ exit !found }}' /proc/self/mounts; then\n        mounts_ok=$((mounts_ok + 1))\n      fi\n",
                tag = shell_quote(&mount.tag),
                target = shell_quote(&mount.guest_path),
            )
        })
        .collect();
    // The login snippet and the health script interpolate the primary member
    // into shell, so it is quoted there like every other guest path; the hint
    // is quoted as a whole so `$HOME` stays literal text.
    let primary_shell = shell_quote(primary_guest);
    let primary_missing_text =
        format!("hegn: {primary_guest} is not mounted; staying in $HOME (run 'hegn vm status')");
    let primary_missing = shell_quote(&primary_missing_text);
    let primary_fish = fish_quote(primary_guest);
    let primary_missing_fish = fish_quote(&primary_missing_text);
    let workspace_fish_script = format!(
        "# Generated by hegn: enter the primary project only when it is an\n\
         # interactive session, the primary is a real mountpoint and the shell is\n\
         # still in $HOME, so non-interactive fish commands and explicit cd always win.\n\
         if status is-interactive\n\
         \x20   if test \"$PWD\" = \"$HOME\"\n\
         \x20       if mountpoint -q {primary_fish}\n\
         \x20           cd {primary_fish}\n\
         \x20       else\n\
         \x20           echo {primary_missing_fish} >&2\n\
         \x20       end\n\
         \x20   end\n\
         end\n"
    );
    let identity_fish_script = format!(
        "# Generated by hegn: guest identity for SSH and the serial console.\n\
         set -gx HEGN_VM {vm}\n\
         set -gx HEGN_PROJECT {project}\n\
         set -gx HEGN_HARNESS {harness}\n\
         set -gx HEGN_WORKSPACE {workspace}\n\
         if status is-interactive\n\
         \x20   if functions -q fish_prompt; and not functions -q __hegn_original_fish_prompt\n\
         \x20       functions -c fish_prompt __hegn_original_fish_prompt\n\
         \x20       function fish_prompt\n\
         \x20           set -l __hegn_prompt (__hegn_original_fish_prompt | string collect -N --allow-empty)\n\
         \x20           printf '(%s) ' {vm}\n\
         \x20           printf '%s' \"$__hegn_prompt\"\n\
         \x20       end\n\
         \x20   end\n\
         end\n",
        vm = fish_quote(vm),
        project = fish_quote(project),
        harness = fish_quote(harness),
        workspace = fish_quote(workspace),
    );
    // virtiofsd enforces read-only exports; marking the guest mount read-only
    // as well keeps write attempts failing with a clear error instead of the
    // daemon's permission error.
    let (serial_user, sudo_rule) = if credential_hardening {
        ("hegn", "ALL=(ALL) ALL")
    } else {
        ("root", "ALL=(ALL) NOPASSWD:ALL")
    };
    let authorized_keys_path = format!("/etc/ssh/authorized_keys/{}", ssh_user.as_str());
    let sshd_file = indent(&sshd_config, 6);
    let authorized_key_file = indent(ssh_public_key, 6);
    let identity_file = indent(&identity_script, 6);
    let workspace_fish_file = indent(&workspace_fish_script, 6);
    let identity_fish_file = indent(&identity_fish_script, 6);
    let motd_file = indent(&motd, 6);
    let issue_file = indent(&issue, 6);
    format!(
        r#"#cloud-config
users:
  - default
  - name: hegn
    groups: [sudo]
    # Stays /bin/bash until provisioning has installed zsh/fish; the
    # provisioner then switches the login shell for root and the SSH user.
    shell: /bin/bash
    sudo: {sudo_rule}
    lock_passwd: true
write_files:
  - path: /etc/gitconfig
    permissions: '0644'
    content: |
      [safe]
{safe_directories}  - path: /etc/profile.d/hegn-workspace.sh
    permissions: '0644'
    content: |
      # Generated by hegn: enter the primary project only when it is a real
      # mountpoint and the login shell is still in $HOME, so an explicit cd
      # always wins. The file keeps its old name so a re-seed overwrites the
      # previous snippet in place.
      if [ "$PWD" = "$HOME" ]; then
        if mountpoint -q {primary_shell} 2>/dev/null; then
          cd {primary_shell}
        else
          echo {primary_missing} >&2
        fi
      fi
  - path: /etc/fish/conf.d/hegn-workspace.fish
    permissions: '0644'
    owner: root:root
    content: |
{workspace_fish_file}
{endpoint_file}{profile_file}{herdr_files}  - path: /etc/ssh/sshd_config.d/60-hegn.conf
    permissions: '0644'
    owner: root:root
    content: |
{sshd_file}
  - path: {authorized_keys_path}
    permissions: '0600'
    owner: root:root
    content: |
{authorized_key_file}
  - path: /etc/motd
    permissions: '0644'
    content: |
{motd_file}
  - path: /etc/issue
    permissions: '0644'
    content: |
{issue_file}
  - path: /etc/profile.d/99-hegn-identity.sh
    permissions: '0644'
    content: |
{identity_file}
  - path: /etc/fish/conf.d/99-hegn-identity.fish
    permissions: '0644'
    owner: root:root
    content: |
{identity_fish_file}
  - path: /etc/systemd/system/serial-getty@ttyS0.service.d/autologin.conf
    permissions: '0644'
    content: |
      [Service]
      ExecStart=
      ExecStart=-/sbin/agetty --autologin {serial_user} --keep-baud 115200,38400,9600 %I $TERM
  - path: /etc/systemd/system/serial-getty@ttyAMA0.service.d/autologin.conf
    permissions: '0644'
    content: |
      [Service]
      ExecStart=
      ExecStart=-/sbin/agetty --autologin {serial_user} --keep-baud 115200,38400,9600 %I $TERM
  - path: /usr/local/sbin/hegn-mounts
    permissions: '0700'
    content: |
{mounts_script}
  - path: /etc/systemd/system/hegn-mounts.service
    permissions: '0644'
    content: |
      [Unit]
      Description=hegn project mounts
      After=local-fs.target
      Wants=local-fs.target
      Before=hegn-provision.service hegn-health.service

      [Service]
      Type=oneshot
      RemainAfterExit=yes
      ExecStart=/usr/local/sbin/hegn-mounts
      StandardOutput=journal+console
      StandardError=journal+console
      TimeoutStartSec=0

      [Install]
      WantedBy=multi-user.target
  - path: /usr/local/sbin/hegn-provision
    permissions: '0700'
    content: |
{script}
  - path: /etc/systemd/system/hegn-provision.service
    permissions: '0644'
    content: |
      [Unit]
      Description=hegn harness provisioning
      Wants=network-online.target
      After=network-online.target

      [Service]
      Type=oneshot
      ExecStart=/usr/local/sbin/hegn-provision
      RemainAfterExit=yes
      StandardOutput=journal+console
      StandardError=journal+console
      TimeoutStartSec=0

      [Install]
      WantedBy=multi-user.target
  - path: /usr/local/sbin/hegn-update
    permissions: '0700'
    owner: root:root
    content: |
{update_script}
  - path: /etc/systemd/system/hegn-update.service
    permissions: '0644'
    owner: root:root
    content: |
{update_unit}
  - path: /usr/local/sbin/hegn-health
    permissions: '0700'
    content: |
      #!/bin/bash
      set -u
      export DEBIAN_FRONTEND=noninteractive
      checked=$(date +%s)
      count=unknown
      reason=ok
      provision=unknown
      mounts_ok=0
      mounts_total={mount_count}
{mount_checks}      if systemctl is-failed --quiet hegn-provision.service 2>/dev/null; then
        provision=failed
      elif systemctl is-active --quiet hegn-provision.service 2>/dev/null; then
        provision=running
      else
        provision=ok
      fi
      if [ -d /var/lib/apt/lists ] && [ -z "$(find /var/lib/apt/lists -maxdepth 0 -mmin -360 2>/dev/null)" ]; then
        if ! apt-get update -qq >/run/hegn-health.log 2>&1; then
          reason=offline
        fi
      fi
      if [ "$reason" = ok ]; then
        count=$(apt-get -s upgrade 2>/dev/null | grep -c '^Inst ' || true)
        [ -n "$count" ] || count=unknown
      fi
      echo "hegn-health v3 apt=$count checked=$checked reason=$reason provision=$provision mounts=$mounts_ok/$mounts_total"
  - path: /etc/systemd/system/hegn-health.service
    permissions: '0644'
    content: |
      [Unit]
      Description=hegn apt health
      Wants=network-online.target
      After=network-online.target hegn-provision.service

      [Service]
      Type=oneshot
      ExecStart=/usr/local/sbin/hegn-health
      StandardOutput=journal+console
      StandardError=journal+console
      TimeoutStartSec=300

      [Install]
      WantedBy=multi-user.target
  - path: /usr/local/sbin/hegn-maintenance
    permissions: '0700'
    content: |
      #!/bin/bash
      set -u
      sync_clock() {{
        # A restored snapshot resumes the guest clock from the moment the
        # checkpoint was written. Cloud Hypervisor's RTC is backed by the host
        # realtime clock, so read it even when the guarded network blocks NTP.
        for clock in hwclock /sbin/hwclock /usr/sbin/hwclock; do
          if command -v "$clock" >/dev/null 2>&1; then
            "$clock" --hctosys --utc >/dev/null 2>&1 || "$clock" --hctosys >/dev/null 2>&1 || true
            return
          fi
        done
      }}
      sync_entropy() {{
        # virtio-rng is backed by the host's /dev/urandom. Mix fresh bytes into
        # the kernel CRNG after every resume so a snapshot never replays stale
        # random output.
        if [ -c /dev/hwrng ]; then
          for _ in 1 2 3 4; do
            dd if=/dev/hwrng of=/dev/urandom bs=512 count=1 2>/dev/null || break
          done
        fi
      }}
      refresh() {{ sync_clock; sync_entropy; }}
      if [ "${{1:-}}" = "--daemon" ]; then
        while true; do
          refresh
          sleep 15
        done
      else
        refresh
      fi
  - path: /etc/systemd/system/hegn-maintenance.service
    permissions: '0644'
    content: |
      [Unit]
      Description=hegn clock and entropy refresh
      After=dev-rtc0.device dev-hwrng.device

      [Service]
      Type=simple
      ExecStart=/usr/local/sbin/hegn-maintenance --daemon
      Restart=always
      RestartSec=5
      StandardOutput=null
      StandardError=journal+console

      [Install]
      WantedBy=multi-user.target
runcmd:
  # A rootfs provisioned by an older seed still holds the legacy symlink.
  # Only a real legacy symlink is removed, never a directory of that name.
  - if [ -L /workspace ]; then rm -f /workspace; fi
  - rm -f /etc/ssh/sshd_config.d/50-cloud-init.conf
  - rm -f {stale_keys}
  - install -d -m 0755 -o root -g root /etc/ssh/authorized_keys
  - chown root:root {authorized_keys_path} && chmod 0600 {authorized_keys_path}
  - set -e; rm -f /etc/ssh/ssh_host_*; ssh-keygen -A; sshd -t; systemctl enable ssh; systemctl restart ssh
  - systemctl daemon-reload || true
  - if [ -e /dev/ttyS0 ]; then systemctl enable serial-getty@ttyS0.service || true; systemctl restart serial-getty@ttyS0.service || true; else systemctl disable serial-getty@ttyS0.service || true; fi
  - if [ -e /dev/ttyAMA0 ]; then systemctl enable serial-getty@ttyAMA0.service || true; systemctl restart serial-getty@ttyAMA0.service || true; else systemctl disable serial-getty@ttyAMA0.service || true; fi
  - 'runuser -u {ssh_user_name} -- install -d -m 0755 {opencode_config} {opencode_dir} {opencode_plugins_dir} || echo "hegn: OpenCode plugin directory setup failed" >&2'
  - 'runuser -u {ssh_user_name} -- install -m 0644 {opencode_plugin_template} {opencode_plugin_path} || echo "hegn: OpenCode plugin install failed" >&2'
  - systemctl enable hegn-mounts.service || true
  - /usr/local/sbin/hegn-mounts
  - systemctl enable --now hegn-provision.service || true
  - '{claude_hooks_path} {ssh_home} || echo "hegn: Claude hooks merge failed" >&2'
  - systemctl enable --now hegn-update.service || true
  - systemctl enable hegn-health.service || true
  - systemctl start --no-block hegn-health.service || true
  - systemctl enable --now hegn-maintenance.service || true
"#,
        mount_count = mounts.len(),
    )
}

fn indent(text: &str, spaces: usize) -> String {
    let padding = " ".repeat(spaces);
    text.lines()
        .map(|line| format!("{padding}{line}"))
        .collect::<Vec<_>>()
        .join("\n")
}

/// First line of the block hegn owns in the guest `/etc/fstab`.
const FSTAB_BEGIN: &str = "# >>> hegn mounts";
/// Last line of the block hegn owns in the guest `/etc/fstab`.
const FSTAB_END: &str = "# <<< hegn mounts";

/// awk program that drops hegn's block and every virtiofs row below the base.
///
/// Lines outside the block are printed verbatim, except for any virtiofs row
/// whose mountpoint is below the guest projects base. Those rows belong to
/// hegn even when they came from an older seed or cloud-init's legacy `mounts`
/// feature; keeping one for a planned path would collide with the marked block
/// during early boot and could bind the wrong share tag or read-only mode.
///
/// The program buffers the file first so a malformed fstab is refused instead
/// of silently swallowing everything after a stray marker: an unterminated or
/// unmatched marker exits non-zero and the caller leaves the file untouched.
/// Markers are compared with trailing whitespace and carriage returns removed,
/// so an editor that re-saves the block still replaces it instead of appending
/// a second copy on every boot.
const FSTAB_PURGE_AWK: &str = r#"function trim(line) {
    sub(/[ \t\r]+$/, "", line)
    return line
}
{ lines[NR] = $0 }
END {
    depth = 0
    for (n = 1; n <= NR; n++) {
        marker = trim(lines[n])
        if (marker == begin) {
            depth++
        } else if (marker == end) {
            if (depth == 0) {
                print "hegn: stray fstab block end marker" > "/dev/stderr"
                exit 3
            }
            depth--
        }
    }
    if (depth != 0) {
        print "hegn: unterminated fstab block marker" > "/dev/stderr"
        exit 3
    }
    inblock = 0
    for (n = 1; n <= NR; n++) {
        marker = trim(lines[n])
        if (marker == begin) { inblock = 1; continue }
        if (marker == end) { inblock = 0; continue }
        if (inblock) continue
        line = lines[n]
        if (line !~ /^[ \t]*#/ && split(line, field) >= 3 && field[3] == "virtiofs" && index(field[2], prefix) == 1) continue
        print line
    }
}"#;

/// awk program that lists virtiofs mountpoints below the base.
const VIRTIOFS_BELOW_AWK: &str = r#"$3 == "virtiofs" && index($2, prefix) == 1 { print $2 }"#;

/// Mount options for one fstab row. `nofail` keeps boot from hanging on a
/// missing share; a read-only member also fails writes in the guest.
fn fstab_options(mount: &MountSpec) -> &'static str {
    if mount.read_only {
        "defaults,nofail,ro"
    } else {
        "defaults,nofail"
    }
}

/// The complete marked block hegn owns in the guest `/etc/fstab`.
fn fstab_block(mounts: &[MountSpec]) -> String {
    let mut block = String::with_capacity(64 + mounts.len() * 64);
    block.push_str(FSTAB_BEGIN);
    block.push('\n');
    for mount in mounts {
        block.push_str(&format!(
            "{} {} virtiofs {} 0 0\n",
            mount.tag,
            mount.guest_path,
            fstab_options(mount)
        ));
    }
    block.push_str(FSTAB_END);
    block.push('\n');
    block
}

/// Render `/usr/local/sbin/hegn-mounts`.
///
/// The script unmounts stale members and rewrites hegn's fstab block from the
/// current plan before creating every target and mounting it. Nothing is
/// silenced with `|| true`: each failure prints a `hegn:` line on stderr with
/// the tag, target and status, the remaining mounts still run, and the script
/// exits non-zero when anything failed.
fn mount_script(mounts: &[MountSpec], base: &str, profile: bool) -> String {
    let block = fstab_block(mounts);
    let base_dir = shell_quote(base);
    let mkdir_targets = mounts
        .iter()
        .map(|mount| {
            format!(
                "mkdir -p -- {} || report cannot create mount target {} for tag {} \"(status $?)\"\n",
                shell_quote(&mount.guest_path),
                shell_quote(&mount.guest_path),
                shell_quote(&mount.tag)
            )
        })
        .collect::<String>();
    let profile_mkdir = if profile {
        format!(
            "mkdir -p -- {} || report cannot create mount target {} for tag {} \"(status $?)\"\n",
            shell_quote(PROFILE_GUEST_MOUNT),
            shell_quote(PROFILE_GUEST_MOUNT),
            shell_quote(PROFILE_SHARE_TAG)
        )
    } else {
        String::new()
    };
    let mount_steps = mounts
        .iter()
        .map(|mount| {
            let flag = if mount.read_only { "-o ro " } else { "" };
            format!(
                "mount -t virtiofs {flag}{} {} || report mount tag {} at {} failed \"(status $?)\"\n",
                shell_quote(&mount.tag),
                shell_quote(&mount.guest_path),
                shell_quote(&mount.tag),
                shell_quote(&mount.guest_path),
            )
        })
        .collect::<String>();
    let profile_mount = if profile {
        let target = shell_quote(PROFILE_GUEST_MOUNT);
        let tag = shell_quote(PROFILE_SHARE_TAG);
        format!(
            "if ! mountpoint -q {target}; then\n\
             \x20 mount -t virtiofs {tag} {target} || report mount tag {tag} at {target} failed \"(status $?)\"\n\
             fi\n"
        )
    } else {
        String::new()
    };
    format!(
        r#"#!/bin/bash
# Generated by hegn: rewrite the hegn fstab block and mount the exported
# projects. Every failure is reported on stderr; one failed mount never stops
# the remaining mounts or unrelated boot work.
set -u
base={base_dir}
fstab=/etc/fstab
begin={begin}
end={end}
failed=0
report() {{
  echo "hegn: $*" >&2
  failed=1
}}
# Unmount every virtiofs mount below the base before mounting the current
# plan. A stale fstab row or reordered membership can leave a share mounted at
# an old tag, path or read-only mode; reusing that mountpoint would hide the
# mismatch from mountpoint checks and send writes to the wrong project. A busy
# mount is detached lazily; when even that fails the stale mount stays and the
# unit fails, so a revoked member can never disappear from the fstab while its
# files stay reachable quietly.
if [ -r /proc/self/mounts ]; then
  while IFS= read -r target; do
    [ -n "$target" ] || continue
    if ! umount -- "$target" 2>/dev/null; then
      if umount -l -- "$target" 2>/dev/null; then
        echo "hegn: lazily detached $target" >&2
      else
        report could not unmount "$target"
      fi
    fi
  done < <(awk -v prefix="$base/" '{VIRTIOFS_BELOW_AWK}' /proc/self/mounts)
fi
# Rebuild the whole fstab next to it and rename it into place, so an
# interrupted boot never leaves a truncated /etc/fstab. The awk program
# refuses a malformed hegn block instead of dropping the rest of the file;
# when it does, $fstab is left untouched and the unit fails.
tmp=$(mktemp -p /etc .hegn-fstab.XXXXXX) || tmp=
if [ -z "$tmp" ]; then
  report cannot create a temporary fstab file
else
  if awk -v begin="$begin" -v end="$end" -v prefix="$base/" '{FSTAB_PURGE_AWK}' "$fstab" > "$tmp"; then
    cat >> "$tmp" <<'HEGN_FSTAB'
{block}HEGN_FSTAB
    if chmod 0644 "$tmp" 2>/dev/null && mv -f -- "$tmp" "$fstab"; then
      tmp=
    else
      report cannot replace the fstab "(status $?)"
    fi
  else
    report cannot rewrite the fstab "(status $?)"
  fi
  if [ -n "$tmp" ]; then
    rm -f -- "$tmp"
  fi
fi
# Create the base and every target before anything mounts into it.
mkdir -p -- "$base" || report cannot create project base "$base" "(status $?)"
{mkdir_targets}{profile_mkdir}# Mount every planned member afresh; a failure is reported and the remaining
# mounts still run. The step exits non-zero when anything failed.
{mount_steps}{profile_mount}exit "$failed"
"#,
        begin = shell_quote(FSTAB_BEGIN),
        end = shell_quote(FSTAB_END),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use hegn_config::Harness;
    use std::path::PathBuf;

    fn plan() -> ProvisionPlan {
        ProvisionPlan::new(None, &[]).unwrap()
    }

    fn update_plan(harness: Option<Harness>) -> UpdatePlan {
        let dir = tempfile::tempdir().unwrap();
        let temp_config = hegn_config::Config {
            profiles_dir: dir.path().join("profiles"),
            vms_dir: dir.path().join("vms"),
            projects_root: dir.path().join("projects"),
            ..hegn_config::Config::default()
        };
        std::fs::create_dir_all(&temp_config.profiles_dir).unwrap();
        UpdatePlan::for_vm(
            &temp_config,
            &hegn_config::vm::VmConfig {
                name: "demo".into(),
                harness,
                ..Default::default()
            },
        )
        .unwrap()
    }

    fn identity() -> SeedIdentity<'static> {
        SeedIdentity {
            vm: "demo",
            project: "parser",
            workspace: "/home/henrik/projects/parser",
            ssh_user: SshUser::Root,
            ssh_public_key: "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAITestKeyMaterial hegn:demo",
        }
    }

    fn identity_for(user: SshUser) -> SeedIdentity<'static> {
        SeedIdentity {
            ssh_user: user,
            ..identity()
        }
    }

    fn mounts() -> Vec<MountSpec> {
        vec![
            MountSpec {
                tag: "hegn-prj-0".into(),
                guest_path: "/projects/parser".into(),
                read_only: false,
            },
            MountSpec {
                tag: "hegn-prj-1".into(),
                guest_path: "/projects/cli".into(),
                read_only: true,
            },
        ]
    }

    #[test]
    fn meta_data_is_a_single_instance_block() {
        let version = crate::seed::SEED_VERSION;
        let id = format!("hegn-demo-v{version}-0123456789ab");
        let meta = meta_data(&id, "demo");
        assert_eq!(meta, format!("instance-id: {id}\nlocal-hostname: demo\n"));
        assert_eq!(meta.lines().count(), 2);
    }

    #[test]
    fn every_member_gets_a_marked_fstab_row_and_a_loud_mount() {
        let data = user_data(
            &mounts(),
            "/projects/parser",
            &plan(),
            &update_plan(None),
            None,
            None,
            false,
            &identity(),
        );
        assert!(
            data.contains(
                "      # >>> hegn mounts\n\
                 \x20     hegn-prj-0 /projects/parser virtiofs defaults,nofail 0 0\n\
                 \x20     hegn-prj-1 /projects/cli virtiofs defaults,nofail,ro 0 0\n\
                 \x20     # <<< hegn mounts\n"
            ),
            "every member needs a marked fstab row: {data}"
        );
        assert!(
            data.contains(
                "mkdir -p -- /projects/parser || report cannot create mount target /projects/parser"
            ),
            "mkdir must quote the mount and report failures: {data}"
        );
        assert!(
            data.contains(
                "mount -t virtiofs hegn-prj-0 /projects/parser || report mount tag hegn-prj-0 at /projects/parser"
            ),
            "mount must quote both values and report failures: {data}"
        );
        assert!(
            data.contains(
                "mount -t virtiofs -o ro hegn-prj-1 /projects/cli || report mount tag hegn-prj-1 at /projects/cli"
            ),
            "{data}"
        );
        assert!(
            !data.contains("ln -sfn"),
            "no /workspace symlink may be created: {data}"
        );
    }

    #[test]
    fn git_safe_directories_cover_every_mount() {
        let data = user_data(
            &mounts(),
            "/projects/parser",
            &plan(),
            &update_plan(None),
            None,
            None,
            false,
            &identity(),
        );
        for path in ["/projects/parser", "/projects/cli"] {
            assert!(
                data.contains(&format!("      directory = {path}\n")),
                "missing safe.directory {path}: {data}"
            );
        }
        assert!(
            !data.contains("      directory = /workspace\n"),
            "safe.directory must not list /workspace: {data}"
        );
        let safe_entries = data
            .lines()
            .filter(|line| line.trim_start().starts_with("directory = "))
            .collect::<Vec<_>>();
        assert_eq!(safe_entries.len(), 2, "{data}");
    }

    #[test]
    fn update_helper_and_unit_are_written_and_enabled() {
        let update = update_plan(Some(Harness::Codex));
        let data = user_data(
            &mounts(),
            "/projects/parser",
            &plan(),
            &update,
            None,
            None,
            false,
            &identity(),
        );
        assert!(
            data.contains(
                "  - path: /usr/local/sbin/hegn-update\n    permissions: '0700'\n    owner: root:root\n    content: |\n"
            ),
            "{data}"
        );
        assert!(
            data.contains(
                "  - path: /etc/systemd/system/hegn-update.service\n    permissions: '0644'\n    owner: root:root\n    content: |\n"
            ),
            "{data}"
        );
        let provision_enable = data
            .find("  - systemctl enable --now hegn-provision.service || true\n")
            .expect("the provisioner must be enabled");
        let update_enable = data
            .find("  - systemctl enable --now hegn-update.service || true\n")
            .expect("the update helper must be enabled");
        assert!(
            provision_enable < update_enable,
            "the update helper is enabled after mounts and provisioning: {data}"
        );
        let script = update.script();
        assert!(
            script.contains(&format!("PLAN_ID='{}'", update.plan_id())),
            "{script}"
        );
        assert!(
            data.contains(&format!("      PLAN_ID='{}'", update.plan_id())),
            "{data}"
        );
        assert!(data.contains("hegn-update:"), "{data}");
        for line in script.lines().filter(|line| !line.is_empty()) {
            assert!(
                data.contains(&format!("      {line}")),
                "script line {line:?} escaped the YAML block: {data}"
            );
        }
        for line in update
            .systemd_unit()
            .lines()
            .filter(|line| !line.is_empty())
        {
            assert!(
                data.contains(&format!("      {line}")),
                "unit line {line:?} escaped the YAML block: {data}"
            );
        }
    }

    #[test]
    fn guest_maintenance_syncs_the_clock_and_reseeds_the_rng() {
        let data = user_data(
            &mounts(),
            "/projects/parser",
            &plan(),
            &update_plan(None),
            None,
            None,
            false,
            &identity(),
        );
        assert!(
            data.contains("  - path: /usr/local/sbin/hegn-maintenance\n    permissions: '0700'\n"),
            "{data}"
        );
        assert!(data.contains("--hctosys --utc"), "{data}");
        assert!(data.contains("dd if=/dev/hwrng of=/dev/urandom"), "{data}");
        assert!(
            data.contains("systemctl enable --now hegn-maintenance.service"),
            "{data}"
        );
    }

    #[test]
    fn credential_hardening_is_opt_in() {
        let relaxed = user_data(
            &mounts(),
            "/projects/parser",
            &plan(),
            &update_plan(None),
            None,
            None,
            false,
            &identity(),
        );
        assert!(relaxed.contains("--autologin root"), "{relaxed}");
        assert!(
            relaxed.contains("sudo: ALL=(ALL) NOPASSWD:ALL"),
            "{relaxed}"
        );

        let hardened = user_data(
            &mounts(),
            "/projects/parser",
            &plan(),
            &update_plan(None),
            None,
            None,
            true,
            &identity(),
        );
        assert!(hardened.contains("--autologin hegn"), "{hardened}");
        assert!(!hardened.contains("--autologin root"), "{hardened}");
        assert!(hardened.contains("sudo: ALL=(ALL) ALL"), "{hardened}");
        assert!(!hardened.contains("NOPASSWD"), "{hardened}");
        assert!(hardened.contains("lock_passwd: true"), "{hardened}");
    }

    #[test]
    fn read_only_members_are_ro_in_both_the_mount_table_and_runcmd() {
        let writable = user_data(
            &mounts(),
            "/projects/parser",
            &plan(),
            &update_plan(None),
            None,
            None,
            false,
            &identity(),
        );
        assert!(
            writable.contains("hegn-prj-0 /projects/parser virtiofs defaults,nofail 0 0"),
            "{writable}"
        );
        assert!(
            writable.contains("hegn-prj-1 /projects/cli virtiofs defaults,nofail,ro 0 0"),
            "{writable}"
        );
        assert!(
            writable.contains(
                "mount -t virtiofs hegn-prj-0 /projects/parser || report mount tag hegn-prj-0 at /projects/parser"
            ),
            "{writable}"
        );
        assert!(
            writable.contains(
                "mount -t virtiofs -o ro hegn-prj-1 /projects/cli || report mount tag hegn-prj-1 at /projects/cli"
            ),
            "{writable}"
        );
    }

    #[test]
    fn endpoint_snippets_are_indented_under_a_private_write_file() {
        let endpoints = EndpointEnv {
            posix: "# Generated by hegn; do not edit.\nexport HEGN_ENDPOINT_OLLAMA=\"http://10.213.0.1:11434\""
                .to_string(),
            fish: "# Generated by hegn; do not edit.\nset -gx HEGN_ENDPOINT_OLLAMA \"http://10.213.0.1:11434\""
                .to_string(),
        };
        let data = user_data(
            &mounts(),
            "/projects/parser",
            &plan(),
            &update_plan(None),
            None,
            Some(&endpoints),
            false,
            &identity(),
        );
        assert!(
            data.contains(
                "  - path: /etc/profile.d/hegn-endpoints.sh\n    permissions: '0644'\n    content: |\n"
            ),
            "{data}"
        );
        assert!(
            data.contains(
                "  - path: /etc/fish/conf.d/hegn-endpoints.fish\n    permissions: '0644'\n    content: |\n"
            ),
            "{data}"
        );
        for line in endpoints.posix.lines() {
            assert!(
                data.contains(&format!("      {line}")),
                "endpoint line {line:?} must stay inside the YAML block: {data}"
            );
        }
        for line in endpoints.fish.lines() {
            assert!(
                data.contains(&format!("      {line}")),
                "fish endpoint line {line:?} must stay inside the YAML block: {data}"
            );
        }
    }

    #[test]
    fn profile_payload_uses_the_reserved_tag_and_a_private_script() {
        let profile = ProfileShare {
            bundle_dir: PathBuf::from("/tmp/bundle"),
            manifest_id: "c".repeat(64),
        };
        let data = user_data(
            &mounts(),
            "/projects/parser",
            &plan(),
            &update_plan(None),
            Some(&profile),
            None,
            false,
            &identity(),
        );
        assert!(
            data.contains(
                "  - path: /usr/local/sbin/hegn-apply-profile\n    permissions: '0700'\n"
            ),
            "{data}"
        );
        for (source, target) in [
            ("$PROFILE/env.sh", "/etc/profile.d/hegn-profile.sh"),
            ("$PROFILE/env.fish", "/etc/fish/conf.d/hegn-profile.fish"),
        ] {
            assert!(
                data.contains(&format!(
                    "          if [ -L {target} ]; then rm -f -- {target}; fi\n"
                )),
                "the apply script must unlink a planted symlink at {target}: {data}"
            );
            assert!(
                data.contains(&format!(
                    "          install -m 0600 -o root -g root \"{source}\" {target}\n"
                )),
                "the {target} environment snippet must be private to root: {data}"
            );
        }
        assert!(
            !data.contains("install -m 0644 \"$PROFILE/env."),
            "profile secrets must not be world-readable: {data}"
        );
        assert!(
            data.contains(
                "mount -t virtiofs hegn-profile /run/hegn/profile || report mount tag hegn-profile at /run/hegn/profile"
            ),
            "{data}"
        );
        assert!(
            data.contains("mkdir -p -- /run/hegn/profile || report cannot create mount target /run/hegn/profile"),
            "{data}"
        );
        assert!(
            !data.contains("[ 'hegn-profile', '/run/hegn/profile', virtiofs"),
            "the profile share must not add an unmarked cloud-init mount row: {data}"
        );
    }

    #[test]
    fn profile_environment_snippets_are_scoped_to_the_ssh_user() {
        let profile = ProfileShare {
            bundle_dir: PathBuf::from("/tmp/bundle"),
            manifest_id: "c".repeat(64),
        };
        for (user, hardening, mode, group) in [
            (SshUser::Root, false, "0600", "root"),
            (SshUser::Hegn, false, "0640", "hegn"),
            (SshUser::Hegn, true, "0640", "hegn"),
            (SshUser::Ubuntu, false, "0640", "ubuntu"),
            // Hardening keeps the serial login on hegn; both admin accounts
            // share the image's sudo group so both can read the env snippets.
            (SshUser::Ubuntu, true, "0640", "sudo"),
        ] {
            let data = user_data(
                &mounts(),
                "/projects/parser",
                &plan(),
                &update_plan(None),
                Some(&profile),
                None,
                hardening,
                &identity_for(user),
            );
            for (source, target) in [
                ("$PROFILE/env.sh", "/etc/profile.d/hegn-profile.sh"),
                ("$PROFILE/env.fish", "/etc/fish/conf.d/hegn-profile.fish"),
            ] {
                assert!(
                    data.contains(&format!(
                        "          install -m {mode} -o root -g {group} \"{source}\" {target}\n"
                    )),
                    "{user:?} (hardening {hardening}) must install {target} as {mode} root:{group}: {data}"
                );
                assert!(
                    data.contains(&format!(
                        "          if [ -L {target} ]; then rm -f -- {target}; fi\n"
                    )),
                    "{target} must unlink a planted final symlink: {data}"
                );
            }
            assert!(
                !data.lines().any(|line| {
                    line.trim_start().starts_with("install -m 0644 ")
                        && (line.contains("hegn-profile.sh") || line.contains("hegn-profile.fish"))
                }),
                "profile environment snippets must not be world-readable: {data}"
            );
        }
    }

    #[test]
    fn login_shell_enters_the_primary_project_only_from_home() {
        let data = user_data(
            &mounts(),
            "/projects/parser",
            &plan(),
            &update_plan(None),
            None,
            None,
            false,
            &identity(),
        );
        assert!(
            data.contains("  - path: /etc/profile.d/hegn-workspace.sh\n    permissions: '0644'\n"),
            "{data}"
        );
        let guard = concat!(
            "      if [ \"$PWD\" = \"$HOME\" ]; then\n",
            "        if mountpoint -q /projects/parser 2>/dev/null; then\n",
            "          cd /projects/parser\n",
            "        else\n",
        );
        assert!(
            data.contains(guard),
            "the fallback must only fire from $HOME and only into a mountpoint: {data}"
        );
        assert!(
            data.contains(
                "          echo 'hegn: /projects/parser is not mounted; staying in $HOME"
            ),
            "a missing mount must be reported instead of silently staying put: {data}"
        );
        assert!(!data.contains("cd '/workspace'"), "{data}");
    }

    #[test]
    fn the_fstab_block_is_marked_and_drops_unplanned_members() {
        let data = user_data(
            &mounts(),
            "/projects/parser",
            &plan(),
            &update_plan(None),
            None,
            None,
            false,
            &identity(),
        );
        let begin = data.rfind(FSTAB_BEGIN).expect("block start marker");
        let end = data.rfind(FSTAB_END).expect("block end marker");
        assert!(begin < end, "{data}");
        let block = &data[begin..end + FSTAB_END.len()];
        assert!(block.contains("hegn-prj-0 /projects/parser virtiofs defaults,nofail 0 0"));
        assert!(block.contains("hegn-prj-1 /projects/cli virtiofs defaults,nofail,ro 0 0"));
        for line in block
            .lines()
            .filter(|line| !line.trim_start().starts_with('#'))
        {
            assert!(line.contains("nofail"), "every row keeps nofail: {line}");
        }

        let only_parser = user_data(
            &mounts()[..1],
            "/projects/parser",
            &plan(),
            &update_plan(None),
            None,
            None,
            false,
            &identity(),
        );
        let begin = only_parser.rfind(FSTAB_BEGIN).expect("block start marker");
        let end = only_parser.rfind(FSTAB_END).expect("block end marker");
        let block = &only_parser[begin..end];
        assert!(block.contains("hegn-prj-0 /projects/parser"), "{block}");
        assert!(
            !block.contains("/projects/cli"),
            "an unplanned member must vanish from the block: {block}"
        );
    }

    #[test]
    fn the_fstab_purge_keeps_foreign_lines_and_drops_stale_rows() {
        use std::io::Write as _;
        use std::process::{Command, Stdio};

        let input = concat!(
            "# /etc/fstab: static file system information.\n",
            "UUID=1234 / ext4 defaults 0 1\n",
            "# >>> hegn mounts\n",
            "hegn-prj-0 /projects/parser virtiofs defaults,nofail 0 0\n",
            "hegn-prj-1 /projects/cli virtiofs defaults,nofail,ro 0 0\n",
            "# <<< hegn mounts\n",
            "hegn-prj-9 /projects/gone virtiofs defaults,nofail 0 0\n",
            "hegn-prj-1 /projects/parser virtiofs defaults,nofail,ro 0 0\n",
            "tmpfs /projects/cache tmpfs defaults 0 0\n",
            "server:/export /mnt/nfs nfs defaults 0 0\n",
        );
        let mut child = Command::new("awk")
            .args([
                "-v",
                "begin=# >>> hegn mounts",
                "-v",
                "end=# <<< hegn mounts",
                "-v",
                "prefix=/projects/",
                FSTAB_PURGE_AWK,
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("awk is required for the fstab rewrite");
        child
            .stdin
            .as_mut()
            .unwrap()
            .write_all(input.as_bytes())
            .unwrap();
        let output = child.wait_with_output().unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(
            String::from_utf8(output.stdout).unwrap(),
            concat!(
                "# /etc/fstab: static file system information.\n",
                "UUID=1234 / ext4 defaults 0 1\n",
                "tmpfs /projects/cache tmpfs defaults 0 0\n",
                "server:/export /mnt/nfs nfs defaults 0 0\n",
            ),
            "the old block and every virtiofs row below the base must vanish, foreign rows must stay"
        );
    }

    #[test]
    fn mount_failures_are_loud_and_exit_non_zero_without_aborting_the_rest() {
        let data = user_data(
            &mounts(),
            "/projects/parser",
            &plan(),
            &update_plan(None),
            None,
            None,
            false,
            &identity(),
        );
        assert!(
            data.contains("report() {\n        echo \"hegn: $*\" >&2"),
            "{data}"
        );
        assert!(data.contains("failed=1"), "{data}");
        assert!(data.contains("exit \"$failed\""), "{data}");
        for tag in ["hegn-prj-0", "hegn-prj-1"] {
            assert!(
                data.contains(&format!("mount tag {tag} at")),
                "a mount failure must name the tag {tag}: {data}"
            );
        }
        for line in data.lines() {
            if line.contains("mount -t virtiofs") || line.trim_start().starts_with("mkdir -p") {
                assert!(
                    !line.contains("|| true"),
                    "mount and mkdir failures must not be silenced: {line}"
                );
            }
        }
        assert!(
            !data.contains("mkdir -p -- /projects/parser || true"),
            "{data}"
        );
    }

    #[test]
    fn the_mount_script_is_valid_bash() {
        for profile in [false, true] {
            let script = mount_script(&mounts(), "/projects", profile);
            let output = std::process::Command::new("bash")
                .arg("-n")
                .arg("-c")
                .arg(&script)
                .output()
                .expect("bash is required for the mount script");
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
        }
    }

    #[test]
    fn the_mount_step_runs_on_every_boot() {
        let data = user_data(
            &mounts(),
            "/projects/parser",
            &plan(),
            &update_plan(None),
            None,
            None,
            false,
            &identity(),
        );
        assert!(
            data.contains(
                "  - path: /etc/systemd/system/hegn-mounts.service\n    permissions: '0644'\n"
            ),
            "{data}"
        );
        assert!(
            data.contains("ExecStart=/usr/local/sbin/hegn-mounts"),
            "{data}"
        );
        assert!(data.contains("WantedBy=multi-user.target"), "{data}");
        assert!(
            data.contains("systemctl enable hegn-mounts.service"),
            "{data}"
        );
        assert!(data.contains("  - /usr/local/sbin/hegn-mounts\n"), "{data}");
    }

    #[test]
    fn the_base_directory_is_created_before_the_first_mount() {
        let data = user_data(
            &mounts(),
            "/projects/parser",
            &plan(),
            &update_plan(None),
            None,
            None,
            false,
            &identity(),
        );
        let base = data
            .find("mkdir -p -- \"$base\"")
            .expect("the base must be created by the mount script");
        let first_target = data
            .find("mkdir -p -- /projects/parser")
            .expect("targets are created before mounting");
        let first_mount = data
            .find("mount -t virtiofs hegn-prj-0 /projects/parser")
            .expect("the first member is mounted");
        assert!(
            base < first_target && first_target < first_mount,
            "base and targets must exist before the first mount: {data}"
        );
    }

    #[test]
    fn the_script_unmounts_stale_members_before_rewriting_fstab() {
        let data = user_data(
            &mounts(),
            "/projects/parser",
            &plan(),
            &update_plan(None),
            None,
            None,
            false,
            &identity(),
        );
        let umount = data.find("umount -- \"$target\"").expect("stale unmount");
        let scan = data
            .find("/proc/self/mounts")
            .expect("the script scans the live mounts");
        let rewrite = data
            .find("cat >> \"$tmp\"")
            .expect("the block is rewritten every boot");
        assert!(scan < umount && umount < rewrite, "{data}");
        assert!(
            !data.contains("is_planned"),
            "every virtiofs mount below the base must be unmounted, not just unplanned ones: {data}"
        );
        assert!(data.contains("could not unmount \"$target\""), "{data}");
        assert!(
            data.contains("umount -l -- \"$target\""),
            "a busy stale mount must be detached lazily before the unit fails: {data}"
        );
        assert!(
            data.contains("mktemp -p /etc .hegn-fstab.XXXXXX"),
            "the rewrite needs a temporary file on the same filesystem: {data}"
        );
        assert!(
            data.contains("mv -f -- \"$tmp\" \"$fstab\""),
            "the fstab must be replaced by rename, never truncated in place: {data}"
        );
        assert!(
            !data.contains("cat \"$tmp\" > \"$fstab\""),
            "an in-place truncation can leave an empty /etc/fstab: {data}"
        );
    }

    #[test]
    fn a_malformed_hegn_block_is_refused_instead_of_eating_the_file() {
        use std::io::Write as _;
        use std::process::{Command, Stdio};

        let run = |input: &str| {
            let mut child = Command::new("awk")
                .args([
                    "-v",
                    "begin=# >>> hegn mounts",
                    "-v",
                    "end=# <<< hegn mounts",
                    "-v",
                    "prefix=/projects/",
                    "-v",
                    "planned=/projects/parser",
                    FSTAB_PURGE_AWK,
                ])
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .expect("awk is required for the fstab rewrite");
            child
                .stdin
                .as_mut()
                .unwrap()
                .write_all(input.as_bytes())
                .unwrap();
            child.wait_with_output().unwrap()
        };

        for input in [
            "UUID=1234 / ext4 defaults 0 1\n# >>> hegn mounts\nhegn-prj-0 /projects/parser virtiofs defaults 0 0\n",
            "UUID=1234 / ext4 defaults 0 1\n# <<< hegn mounts\n",
        ] {
            let output = run(input);
            assert!(
                !output.status.success(),
                "a malformed block must fail the rewrite: {input}"
            );
            assert!(
                output.stdout.is_empty(),
                "nothing may be printed when the block is malformed: {input}"
            );
        }
    }

    #[test]
    fn trailing_whitespace_in_a_marker_still_replaces_the_block() {
        use std::io::Write as _;
        use std::process::{Command, Stdio};

        let input = "UUID=1234 / ext4 defaults 0 1\n# >>> hegn mounts  \nhegn-prj-0 /projects/parser virtiofs defaults,nofail 0 0\n# <<< hegn mounts\r\n";
        let mut child = Command::new("awk")
            .args([
                "-v",
                "begin=# >>> hegn mounts",
                "-v",
                "end=# <<< hegn mounts",
                "-v",
                "prefix=/projects/",
                FSTAB_PURGE_AWK,
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("awk is required for the fstab rewrite");
        child
            .stdin
            .as_mut()
            .unwrap()
            .write_all(input.as_bytes())
            .unwrap();
        let output = child.wait_with_output().unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(
            String::from_utf8(output.stdout).unwrap(),
            "UUID=1234 / ext4 defaults 0 1\n",
            "a re-saved marker must not append a second block"
        );
    }

    #[test]
    fn the_profile_snippet_guards_on_a_mountpoint_and_hints_otherwise() {
        let data = user_data(
            &mounts(),
            "/projects/parser",
            &plan(),
            &update_plan(None),
            None,
            None,
            false,
            &identity(),
        );
        assert!(
            data.contains("if mountpoint -q /projects/parser 2>/dev/null; then"),
            "{data}"
        );
        assert!(
            data.contains("echo 'hegn: /projects/parser is not mounted; staying in $HOME"),
            "a missing mount needs exactly one hint line: {data}"
        );
    }

    #[test]
    fn the_rendered_user_data_has_no_workspace_symlink() {
        let profile = ProfileShare {
            bundle_dir: PathBuf::from("/tmp/bundle"),
            manifest_id: "c".repeat(64),
        };
        let endpoints = EndpointEnv {
            posix: "export HEGN_ENDPOINT_OLLAMA=\"http://10.213.0.1:11434\"".to_string(),
            fish: "set -gx HEGN_ENDPOINT_OLLAMA \"http://10.213.0.1:11434\"".to_string(),
        };
        let configurations = [
            (None, None),
            (Some(&profile), None),
            (None, Some(&endpoints)),
            (Some(&profile), Some(&endpoints)),
        ];
        for (profile, endpoints) in configurations {
            for primary in ["/projects/parser", "/projects/cli"] {
                let data = user_data(
                    &mounts(),
                    primary,
                    &plan(),
                    &update_plan(None),
                    profile,
                    endpoints,
                    false,
                    &identity(),
                );
                assert!(!data.contains("ln -sfn"), "{data}");
                assert!(
                    data.contains(&format!("if mountpoint -q {primary} 2>/dev/null; then")),
                    "the fallback must target the primary member only when it is a mountpoint: {data}"
                );
                assert!(
                    !data.contains("      directory = /workspace\n"),
                    "safe.directory must not list /workspace: {data}"
                );
                assert!(!data.contains("cd '/workspace'"), "{data}");
                assert!(
                    data.contains("  - if [ -L /workspace ]; then rm -f /workspace; fi\n"),
                    "the legacy symlink cleanup must be present: {data}"
                );
                assert_eq!(
                    data.matches("/workspace").count(),
                    2,
                    "only the guarded cleanup line may mention /workspace: {data}"
                );
            }
        }
    }

    #[test]
    fn the_embedded_provision_script_is_fully_indented() {
        let plan = ProvisionPlan::new(Some(Harness::Opencode), &[]).unwrap();
        let data = user_data(
            &mounts(),
            "/projects/parser",
            &plan,
            &update_plan(Some(Harness::Opencode)),
            None,
            None,
            false,
            &identity(),
        );
        assert!(
            data.contains("  - path: /usr/local/sbin/hegn-provision\n    permissions: '0700'\n"),
            "{data}"
        );
        for line in plan.script().lines() {
            assert!(
                data.contains(&format!("      {line}")),
                "script line {line:?} escaped the YAML block: {data}"
            );
        }
    }

    #[test]
    fn sshd_drop_in_has_the_expected_hardening_and_no_listen_address() {
        let data = user_data(
            &mounts(),
            "/projects/parser",
            &plan(),
            &update_plan(None),
            None,
            None,
            false,
            &identity(),
        );
        for line in [
            "Port 22",
            "AddressFamily inet",
            "PasswordAuthentication no",
            "KbdInteractiveAuthentication no",
            "PubkeyAuthentication yes",
            "AuthenticationMethods publickey",
            "PermitRootLogin prohibit-password",
            "AllowUsers root",
            "AuthorizedKeysFile /etc/ssh/authorized_keys/%u",
            "UseDNS no",
            "AllowAgentForwarding no",
            "AllowTcpForwarding no",
            "X11Forwarding no",
            "PermitTunnel no",
            "GatewayPorts no",
            "PermitUserEnvironment no",
            "MaxAuthTries 3",
            "MaxSessions 10",
            "AcceptEnv HEGN_*",
        ] {
            assert!(
                data.lines().any(|candidate| candidate.trim() == line),
                "missing sshd line {line:?}: {data}"
            );
        }
        assert!(!data.contains("ListenAddress"), "{data}");
        assert!(
            data.contains(
                "  - path: /etc/ssh/sshd_config.d/60-hegn.conf\n    permissions: '0644'\n    owner: root:root\n"
            ),
            "{data}"
        );
    }

    #[test]
    fn the_selected_ssh_user_gets_the_only_authorized_key() {
        let data = user_data(
            &mounts(),
            "/projects/parser",
            &plan(),
            &update_plan(None),
            None,
            None,
            true,
            &identity_for(SshUser::Hegn),
        );
        assert!(data.contains("PermitRootLogin no"), "{data}");
        assert!(
            !data.contains("PermitRootLogin prohibit-password"),
            "{data}"
        );
        assert!(data.contains("AllowUsers hegn"), "{data}");
        assert!(
            data.contains(
                "  - path: /etc/ssh/authorized_keys/hegn\n    permissions: '0600'\n    owner: root:root\n    content: |\n      ssh-ed25519 "
            ),
            "{data}"
        );
        assert!(
            data.contains("rm -f /etc/ssh/authorized_keys/root /etc/ssh/authorized_keys/ubuntu"),
            "stale keys of the other accounts must be removed: {data}"
        );
        assert!(
            !data.contains("rm -f /etc/ssh/authorized_keys/hegn"),
            "{data}"
        );
        assert!(
            data.contains("install -d -m 0755 -o root -g root /etc/ssh/authorized_keys"),
            "{data}"
        );
        assert!(
            data.contains(
                "chown root:root /etc/ssh/authorized_keys/hegn && chmod 0600 /etc/ssh/authorized_keys/hegn"
            ),
            "{data}"
        );

        let ubuntu = user_data(
            &mounts(),
            "/projects/parser",
            &plan(),
            &update_plan(None),
            None,
            None,
            false,
            &identity_for(SshUser::Ubuntu),
        );
        assert!(ubuntu.contains("AllowUsers ubuntu"), "{ubuntu}");
        assert!(ubuntu.contains("PermitRootLogin no"), "{ubuntu}");
        assert!(
            ubuntu.contains("rm -f /etc/ssh/authorized_keys/root /etc/ssh/authorized_keys/hegn"),
            "{ubuntu}"
        );
    }

    #[test]
    fn cloud_init_drops_the_competing_sshd_config_and_rotates_host_keys() {
        let data = user_data(
            &mounts(),
            "/projects/parser",
            &plan(),
            &update_plan(None),
            None,
            None,
            false,
            &identity(),
        );
        assert!(
            data.contains("  - rm -f /etc/ssh/sshd_config.d/50-cloud-init.conf\n"),
            "{data}"
        );
        assert!(
            data.contains(
                "  - set -e; rm -f /etc/ssh/ssh_host_*; ssh-keygen -A; sshd -t; systemctl enable ssh; systemctl restart ssh\n"
            ),
            "{data}"
        );
        assert!(!data.contains("sshd -t || true"), "{data}");
    }

    #[test]
    fn serial_getty_is_only_enabled_for_an_existing_console_device() {
        let data = user_data(
            &mounts(),
            "/projects/parser",
            &plan(),
            &update_plan(None),
            None,
            None,
            false,
            &identity(),
        );
        for device in ["ttyS0", "ttyAMA0"] {
            assert!(
                data.contains(&format!(
                    "  - if [ -e /dev/{device} ]; then systemctl enable serial-getty@{device}.service || true; systemctl restart serial-getty@{device}.service || true; else systemctl disable serial-getty@{device}.service || true; fi\n"
                )),
                "missing conditional serial getty setup for {device}: {data}"
            );
        }
    }

    #[test]
    fn motd_issue_and_profile_export_the_guest_identity() {
        let data = user_data(
            &mounts(),
            "/projects/parser",
            &plan(),
            &update_plan(None),
            None,
            None,
            false,
            &identity(),
        );
        assert!(
            data.contains("  - path: /etc/motd\n    permissions: '0644'\n    content: |\n      hegn · parser · /home/henrik/projects/parser\n      VM demo · harness none\n"),
            "{data}"
        );
        assert!(
            data.contains("  - path: /etc/issue\n    permissions: '0644'\n    content: |\n      hegn · parser · /home/henrik/projects/parser\n      VM demo · harness none\n"),
            "{data}"
        );
        assert!(
            data.contains(
                "  - path: /etc/profile.d/99-hegn-identity.sh\n    permissions: '0644'\n"
            ),
            "{data}"
        );
        assert!(
            data.contains(
                "  - path: /etc/fish/conf.d/99-hegn-identity.fish\n    permissions: '0644'\n    owner: root:root\n    content: |\n"
            ),
            "{data}"
        );
        for line in [
            "export HEGN_VM=demo",
            "export HEGN_PROJECT=parser",
            "export HEGN_HARNESS=none",
            "export HEGN_WORKSPACE=/home/henrik/projects/parser",
            "set -gx HEGN_VM demo",
            "set -gx HEGN_PROJECT parser",
            "set -gx HEGN_HARNESS none",
            "set -gx HEGN_WORKSPACE /home/henrik/projects/parser",
            "printf '(%s) ' demo",
            "PS1=\"(demo) $PS1\"",
        ] {
            assert!(data.contains(line), "missing {line:?}: {data}");
        }

        let opencode = user_data(
            &mounts(),
            "/projects/parser",
            &ProvisionPlan::new(Some(Harness::Opencode), &[]).unwrap(),
            &update_plan(Some(Harness::Opencode)),
            None,
            None,
            false,
            &identity(),
        );
        assert!(
            opencode.contains("      VM demo · harness OpenCode\n"),
            "{opencode}"
        );
        assert!(
            opencode.contains("export HEGN_HARNESS=OpenCode"),
            "{opencode}"
        );
        assert!(
            opencode.contains("set -gx HEGN_HARNESS OpenCode"),
            "{opencode}"
        );
    }

    #[test]
    fn identity_values_are_shell_quoted() {
        let identity = SeedIdentity {
            vm: "demo",
            project: "my project",
            workspace: "/home/henrik/my project",
            ..identity()
        };
        let data = user_data(
            &mounts(),
            "/projects/parser",
            &plan(),
            &update_plan(None),
            None,
            None,
            false,
            &identity,
        );
        assert!(data.contains("export HEGN_PROJECT='my project'"), "{data}");
        assert!(
            data.contains("export HEGN_WORKSPACE='/home/henrik/my project'"),
            "{data}"
        );
    }

    #[test]
    fn indent_pads_blank_lines_and_does_not_invent_content() {
        assert_eq!(indent("first\n\nlast\n", 2), "  first\n  \n  last");
        assert_eq!(indent("", 4), "");
        assert_eq!(indent("one line", 1), " one line");
    }

    #[test]
    fn herdr_hooks_and_opencode_plugin_are_installed_for_root() {
        let data = user_data(
            &mounts(),
            "/projects/parser",
            &plan(),
            &update_plan(Some(Harness::Opencode)),
            None,
            None,
            false,
            &identity(),
        );
        for (path, mode) in [
            ("/usr/local/bin/hegn-herdr-notify", "0755"),
            ("/etc/profile.d/hegn-herdr.sh", "0644"),
            ("/usr/local/libexec/hegn-install-claude-hooks", "0755"),
            (OPENCODE_PLUGIN_TEMPLATE_PATH, "0644"),
        ] {
            assert!(
                data.contains(&format!(
                    "  - path: {path}\n    permissions: '{mode}'\n    owner: root:root\n    content: |\n"
                )),
                "missing {path}: {data}"
            );
        }
        for forbidden in [
            "  - path: /root/.config/opencode/plugins/hegn-herdr.js\n",
            "  - path: /home/hegn/.config/opencode/plugins/hegn-herdr.js\n",
            "  - path: /home/ubuntu/.config/opencode/plugins/hegn-herdr.js\n",
        ] {
            assert!(
                !data.contains(forbidden),
                "the OpenCode plugin must be written to the root-owned template, not a home: {data}"
            );
        }
        assert!(data.contains("HEGN_HERDR_BRIDGE"), "{data}");
        assert!(data.contains("7337;hegn-herdr;v1;"), "{data}");
        assert!(data.contains("DEFAULT_HOME=/root"), "{data}");
        let runcmd_merge = "  - '/usr/local/libexec/hegn-install-claude-hooks /root || echo \"hegn: Claude hooks merge failed\" >&2'\n";
        assert!(data.contains(runcmd_merge), "{data}");
        let provision = data
            .rfind("  - systemctl enable --now hegn-provision.service || true\n")
            .expect("provision service must be started");
        let merge = data
            .rfind(runcmd_merge)
            .expect("hooks must be merged in runcmd");
        assert!(
            provision < merge,
            "the runcmd merge must run after provisioning applied the profile: {data}"
        );
        let apply = data
            .find("/usr/local/sbin/hegn-apply-profile ||")
            .expect("the provision script applies the profile");
        let merge_in_script = data
            .find("/usr/local/libexec/hegn-install-claude-hooks ||")
            .expect("the provision script merges the Claude hooks");
        assert!(
            apply < merge_in_script,
            "the provision script must merge hooks after applying the profile: {data}"
        );
        for needle in [
            "UserPromptSubmit",
            "PreToolUse",
            "PermissionRequest",
            "Notification",
            "Stop",
            "SessionEnd",
            "hegn-herdr-notify state claude working",
            "hegn-herdr-notify state claude blocked",
            "hegn-herdr-notify state claude idle",
            "hegn-herdr-notify release claude",
            "session.status",
            "session.idle",
            "permission.updated",
            "permission.ask",
            "permission.replied",
        ] {
            assert!(data.contains(needle), "missing {needle:?}: {data}");
        }
        assert!(
            data.contains(
                "  - 'runuser -u root -- install -d -m 0755 /root/.config /root/.config/opencode /root/.config/opencode/plugins || echo \"hegn: OpenCode plugin directory setup failed\" >&2'\n"
            ),
            "{data}"
        );
        assert!(
            data.contains(
                "  - 'runuser -u root -- install -m 0644 /usr/local/share/hegn/opencode-herdr.js /root/.config/opencode/plugins/hegn-herdr.js || echo \"hegn: OpenCode plugin install failed\" >&2'\n"
            ),
            "{data}"
        );
        assert!(
            !data
                .lines()
                .any(|line| line.contains("chown") && line.contains(".config")),
            "root must not chown paths inside a user home: {data}"
        );
        assert!(
            !data.contains("chmod 0644 /root/.config/opencode/plugins/hegn-herdr.js"),
            "{data}"
        );
    }

    #[test]
    fn herdr_hooks_follow_the_hardened_ssh_user_home() {
        let data = user_data(
            &mounts(),
            "/projects/parser",
            &plan(),
            &update_plan(Some(Harness::Opencode)),
            None,
            None,
            true,
            &identity_for(SshUser::Hegn),
        );
        assert!(
            data.contains(
                "  - path: /usr/local/share/hegn/opencode-herdr.js\n    permissions: '0644'\n    owner: root:root\n    content: |\n"
            ),
            "the OpenCode plugin template must stay root-owned: {data}"
        );
        for forbidden in [
            "  - path: /home/hegn/.config/opencode/plugins/hegn-herdr.js\n",
            "  - path: /root/.config/opencode/plugins/hegn-herdr.js\n",
        ] {
            assert!(
                !data.contains(forbidden),
                "the plugin must not be written directly into a home: {data}"
            );
        }
        assert!(data.contains("DEFAULT_HOME=/home/hegn"), "{data}");
        assert!(
            data.contains(
                "  - '/usr/local/libexec/hegn-install-claude-hooks /home/hegn || echo \"hegn: Claude hooks merge failed\" >&2'\n"
            ),
            "{data}"
        );
        assert!(
            data.contains(
                "  - 'runuser -u hegn -- install -d -m 0755 /home/hegn/.config /home/hegn/.config/opencode /home/hegn/.config/opencode/plugins || echo \"hegn: OpenCode plugin directory setup failed\" >&2'\n"
            ),
            "{data}"
        );
        assert!(
            data.contains(
                "  - 'runuser -u hegn -- install -m 0644 /usr/local/share/hegn/opencode-herdr.js /home/hegn/.config/opencode/plugins/hegn-herdr.js || echo \"hegn: OpenCode plugin install failed\" >&2'\n"
            ),
            "{data}"
        );
        assert!(
            !data
                .lines()
                .any(|line| line.contains("chown") && line.contains(".config")),
            "root must not chown paths inside a non-root home: {data}"
        );
        assert!(
            !data.contains("chmod 0644 /home/hegn/.config/opencode/plugins/hegn-herdr.js"),
            "{data}"
        );
        // The global helper and shell hook remain root-owned for both users.
        assert!(
            data.contains(
                "  - path: /usr/local/bin/hegn-herdr-notify\n    permissions: '0755'\n    owner: root:root\n"
            ),
            "{data}"
        );
        assert!(
            data.contains(
                "  - path: /etc/profile.d/hegn-herdr.sh\n    permissions: '0644'\n    owner: root:root\n"
            ),
            "{data}"
        );
    }

    fn write_file_content(user_data: &str, path: &str) -> String {
        let entry = format!("  - path: {path}\n");
        let start = user_data
            .find(&entry)
            .unwrap_or_else(|| panic!("missing write_files entry {path}: {user_data}"))
            + entry.len();
        let rest = &user_data[start..];
        let marker = "    content: |\n";
        let content_start = rest
            .find(marker)
            .unwrap_or_else(|| panic!("missing content block for {path}: {user_data}"))
            + marker.len();
        rest[content_start..]
            .lines()
            .take_while(|line| line.starts_with("      "))
            .map(|line| &line[6..])
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn assert_fish_parses(name: &str, script: &str) {
        let Ok(output) = std::process::Command::new("fish")
            .arg("-n")
            .arg("-c")
            .arg(script)
            .output()
        else {
            return;
        };
        assert!(
            output.status.success(),
            "fish rejected {name}: {}\n{script}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    fn assert_posix_parses(name: &str, script: &str) {
        let output = std::process::Command::new("bash")
            .arg("-n")
            .arg("-c")
            .arg(script)
            .output()
            .expect("bash is required for the POSIX snippet check");
        assert!(
            output.status.success(),
            "bash rejected {name}: {}\n{script}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    #[test]
    fn fish_snippets_are_written_with_the_expected_contents() {
        let data = user_data(
            &mounts(),
            "/projects/parser",
            &plan(),
            &update_plan(None),
            None,
            None,
            false,
            &identity(),
        );
        assert!(
            data.contains(
                "  - path: /etc/fish/conf.d/hegn-workspace.fish\n    permissions: '0644'\n    owner: root:root\n    content: |\n"
            ),
            "{data}"
        );
        assert!(
            data.contains(
                "  - path: /etc/fish/conf.d/99-hegn-identity.fish\n    permissions: '0644'\n    owner: root:root\n    content: |\n"
            ),
            "{data}"
        );
        let primary = "/projects/parser";
        let missing =
            format!("hegn: {primary} is not mounted; staying in $HOME (run 'hegn vm status')");
        let expected_workspace = format!(
            "# Generated by hegn: enter the primary project only when it is an\n\
             # interactive session, the primary is a real mountpoint and the shell is\n\
             # still in $HOME, so non-interactive fish commands and explicit cd always win.\n\
             if status is-interactive\n\
             \x20   if test \"$PWD\" = \"$HOME\"\n\
             \x20       if mountpoint -q {primary}\n\
             \x20           cd {primary}\n\
             \x20       else\n\
             \x20           echo {missing} >&2\n\
             \x20       end\n\
             \x20   end\n\
             end",
            primary = fish_quote(primary),
            missing = fish_quote(&missing),
        );
        assert_eq!(
            write_file_content(&data, "/etc/fish/conf.d/hegn-workspace.fish"),
            expected_workspace
        );
        let expected_identity = format!(
            "# Generated by hegn: guest identity for SSH and the serial console.\n\
             set -gx HEGN_VM {vm}\n\
             set -gx HEGN_PROJECT {project}\n\
             set -gx HEGN_HARNESS {harness}\n\
             set -gx HEGN_WORKSPACE {workspace}\n\
             if status is-interactive\n\
             \x20   if functions -q fish_prompt; and not functions -q __hegn_original_fish_prompt\n\
             \x20       functions -c fish_prompt __hegn_original_fish_prompt\n\
             \x20       function fish_prompt\n\
             \x20           set -l __hegn_prompt (__hegn_original_fish_prompt | string collect -N --allow-empty)\n\
             \x20           printf '(%s) ' {vm}\n\
             \x20           printf '%s' \"$__hegn_prompt\"\n\
             \x20       end\n\
             \x20   end\n\
             end",
            vm = fish_quote("demo"),
            project = fish_quote("parser"),
            harness = fish_quote("none"),
            workspace = fish_quote("/home/henrik/projects/parser"),
        );
        assert_eq!(
            write_file_content(&data, "/etc/fish/conf.d/99-hegn-identity.fish"),
            expected_identity
        );
        assert!(data.contains("shell: /bin/bash"), "{data}");
    }

    #[test]
    fn fish_workspace_snippet_is_silent_for_noninteractive_commands() {
        let Ok(version) = std::process::Command::new("fish").arg("--version").output() else {
            return;
        };
        if !version.status.success() {
            return;
        }
        let primary = "/projects/hegn-unknown-primary";
        let data = user_data(
            &mounts(),
            primary,
            &plan(),
            &update_plan(None),
            None,
            None,
            false,
            &identity(),
        );
        let workspace_fish = write_file_content(&data, "/etc/fish/conf.d/hegn-workspace.fish");
        let home = tempfile::tempdir().unwrap();
        let snippet = home.path().join("hegn-workspace.fish");
        std::fs::write(&snippet, &workspace_fish).unwrap();
        let script = format!("source {}\npwd\n", fish_quote(snippet.to_str().unwrap()));
        let output = std::process::Command::new("fish")
            .args(["--no-config", "-c", &script])
            .current_dir(home.path())
            .env("HOME", home.path())
            .env("PWD", home.path())
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            output.status.success(),
            "fish failed: {stderr}\nstdout: {stdout}"
        );
        assert_eq!(
            stdout.trim_end(),
            home.path().to_str().unwrap(),
            "non-interactive fish must stay in $HOME: {stdout:?}\nstderr: {stderr:?}"
        );
        assert!(
            stderr.is_empty(),
            "non-interactive fish must not print the workspace warning: {stderr:?}"
        );
    }

    #[test]
    fn fish_prompt_wrapper_preserves_status_and_multiline_output() {
        let Ok(version) = std::process::Command::new("fish").arg("--version").output() else {
            return;
        };
        if !version.status.success() {
            return;
        }
        let data = user_data(
            &mounts(),
            "/projects/parser",
            &plan(),
            &update_plan(None),
            None,
            None,
            false,
            &identity(),
        );
        let identity_fish = write_file_content(&data, "/etc/fish/conf.d/99-hegn-identity.fish");
        let dir = tempfile::tempdir().unwrap();
        let snippet = dir.path().join("99-hegn-identity.fish");
        std::fs::write(&snippet, &identity_fish).unwrap();
        let script = format!(
            "function fish_prompt\n\
             \x20   printf 'status=%s\\nsecond-line' $status\n\
             end\n\
             source {}\n\
             false\n\
             fish_prompt\n",
            fish_quote(snippet.to_str().unwrap()),
        );
        let output = std::process::Command::new("fish")
            .args(["--no-config", "-i", "-c", &script])
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            output.status.success(),
            "fish wrapper failed: {stderr}\nstdout: {stdout}"
        );
        assert!(
            stdout.contains("(demo) status=1\nsecond-line"),
            "wrapper must preserve original status and multiline prompt: {stdout:?}\nstderr: {stderr}"
        );
    }

    #[test]
    fn hostile_identity_and_workspace_values_are_fish_quoted() {
        let hostile_project = "proj $(touch /tmp/pwn) ' \" \\";
        let hostile_workspace = "/home/user/$HOME/space 'quoted' \\slash";
        let hostile_identity = SeedIdentity {
            project: hostile_project,
            workspace: hostile_workspace,
            ..identity()
        };
        let hostile_primary = "/projects/evil $(id) 'q' \\ path";
        let data = user_data(
            &mounts(),
            hostile_primary,
            &plan(),
            &update_plan(None),
            None,
            None,
            false,
            &hostile_identity,
        );
        let identity_fish = write_file_content(&data, "/etc/fish/conf.d/99-hegn-identity.fish");
        assert!(
            identity_fish.lines().any(|line| {
                line == format!("set -gx HEGN_PROJECT {}", fish_quote(hostile_project))
            }),
            "project must be fish-quoted: {identity_fish}"
        );
        assert!(
            identity_fish.lines().any(|line| {
                line == format!("set -gx HEGN_WORKSPACE {}", fish_quote(hostile_workspace))
            }),
            "workspace must be fish-quoted: {identity_fish}"
        );
        let workspace_fish = write_file_content(&data, "/etc/fish/conf.d/hegn-workspace.fish");
        let missing = format!(
            "hegn: {hostile_primary} is not mounted; staying in $HOME (run 'hegn vm status')"
        );
        assert!(
            workspace_fish.lines().any(|line| {
                line == format!("        if mountpoint -q {}", fish_quote(hostile_primary))
            }),
            "primary mount must be fish-quoted: {workspace_fish}"
        );
        assert!(
            workspace_fish
                .lines()
                .any(|line| line == format!("            echo {} >&2", fish_quote(&missing))),
            "warning must be fish-quoted as a whole: {workspace_fish}"
        );
        assert_ne!(fish_quote(hostile_project), hostile_project);
        assert_ne!(fish_quote(hostile_workspace), hostile_workspace);
        assert_fish_parses("hostile identity", &identity_fish);
        assert_fish_parses("hostile workspace", &workspace_fish);
    }

    #[test]
    fn rendered_shell_snippets_parse_as_posix_and_fish() {
        let endpoints = EndpointEnv {
            posix: "# Generated by hegn; do not edit.\nexport HEGN_ENDPOINT_OLLAMA=\"http://10.213.0.1:11434\""
                .to_string(),
            fish: "# Generated by hegn; do not edit.\nset -gx HEGN_ENDPOINT_OLLAMA \"http://10.213.0.1:11434\""
                .to_string(),
        };
        let data = user_data(
            &mounts(),
            "/projects/parser",
            &plan(),
            &update_plan(None),
            None,
            Some(&endpoints),
            false,
            &identity(),
        );
        for path in [
            "/etc/profile.d/hegn-workspace.sh",
            "/etc/profile.d/99-hegn-identity.sh",
            "/etc/profile.d/hegn-endpoints.sh",
        ] {
            let script = write_file_content(&data, path);
            assert!(!script.is_empty(), "empty POSIX snippet {path}");
            assert_posix_parses(path, &script);
        }
        for path in [
            "/etc/fish/conf.d/hegn-workspace.fish",
            "/etc/fish/conf.d/99-hegn-identity.fish",
            "/etc/fish/conf.d/hegn-endpoints.fish",
        ] {
            let script = write_file_content(&data, path);
            assert!(!script.is_empty(), "empty fish snippet {path}");
            assert_fish_parses(path, &script);
        }
    }

    // Ubuntu/Debian's /etc/zsh/zprofile sources /etc/profile, which loads
    // /etc/profile.d/*.sh, so the POSIX snippets also cover zsh logins.
    #[test]
    fn posix_snippets_under_profile_d_cover_bash_and_zsh() {
        let endpoints = EndpointEnv {
            posix: "export HEGN_ENDPOINT_OLLAMA=\"http://10.213.0.1:11434\"".to_string(),
            fish: "set -gx HEGN_ENDPOINT_OLLAMA \"http://10.213.0.1:11434\"".to_string(),
        };
        let data = user_data(
            &mounts(),
            "/projects/parser",
            &plan(),
            &update_plan(None),
            None,
            Some(&endpoints),
            false,
            &identity(),
        );
        for path in [
            "/etc/profile.d/hegn-workspace.sh",
            "/etc/profile.d/99-hegn-identity.sh",
            "/etc/profile.d/hegn-endpoints.sh",
        ] {
            assert!(
                data.contains(&format!("  - path: {path}\n")),
                "missing profile.d snippet {path}: {data}"
            );
        }
    }

    #[test]
    fn embedded_provisioner_writes_the_fish_path_snippet() {
        let data = user_data(
            &mounts(),
            "/projects/parser",
            &plan(),
            &update_plan(None),
            None,
            None,
            false,
            &identity(),
        );
        assert!(
            data.contains("/etc/fish/conf.d/hegn-path.fish"),
            "the provisioner must install the fish PATH snippet: {data}"
        );
        assert!(
            data.contains("set -gx PATH /root/.local/bin /usr/local/bin $PATH"),
            "the fish PATH snippet must keep the existing PATH: {data}"
        );
        let path_line = data
            .lines()
            .map(str::trim)
            .find(|line| line.starts_with("set -gx PATH "))
            .expect("the fish PATH line must be embedded in the provision script");
        assert_fish_parses("/etc/fish/conf.d/hegn-path.fish", path_line);
    }
}
