//! The generated first-boot install script.
//!
//! The script is kept as plain shell so it can be inspected in the NoCloud seed
//! and re-run manually when debugging a guest. Only validated package names and
//! static command strings are interpolated.

use hegn_config::Shell;
use hegn_shared::text::shell_quote;

use super::helpers::package_helpers;
use super::presets::ProvisionPlan;

impl ProvisionPlan {
    /// The complete first-boot script. Kept as plain shell so it can be
    /// inspected in the seed and re-run manually when debugging a guest.
    pub fn script(&self) -> String {
        self.script_with_id("0")
    }

    /// The first-boot script tagged with the seed identity.
    ///
    /// The marker stores this id instead of being empty. A new cloud-init
    /// instance (for example after `hegn vm apply` advanced the seed
    /// generation) removes the old marker and provisions the harness again,
    /// while an unchanged seed remains idempotent.
    pub fn script_with_id(&self, provision_id: &str) -> String {
        let legacy_upgrade = if self.shell == Shell::Bash && self.toolchain_commands.is_empty() {
            let mut checks = String::new();
            for package in &self.packages {
                checks.push_str(&format!(
                    "  dpkg-query -W -f='${{Status}}' {package} 2>/dev/null | grep -q 'install ok installed' || plan_ok=0\n"
                ));
            }
            if let Some(harness) = self.harness {
                checks.push_str(&format!(
                    "  command -v {} >/dev/null 2>&1 || plan_ok=0\n",
                    harness.command()
                ));
            }
            format!(
                r#"if [ -e "$MARKER" ] && [ ! -f "$PACKAGE_MARKER" ]; then
  # Upgrade from a hegn version without a package marker: keep the existing,
  # already provisioned setup instead of hitting the network again, but only
  # when the installed packages and harness still satisfy the requested plan.
  # Run this before the seed-identity cleanup below, because an upgrade changes
  # the provision id and would otherwise remove the marker first. Only bash
  # takes this shortcut; zsh/fish still install their package and run usermod
  # below, and plans with toolchain configs fall through to a real install.
  plan_ok=1
{checks}  if [ "$plan_ok" = 1 ]; then
    echo "$PACKAGE_HASH" > "$PACKAGE_MARKER"
    echo "$PROFILE_HASH" > "$PROFILE_MARKER"
    echo "$PROVISION_ID" > "$MARKER"
    echo "hegn: recorded the existing package set"
    progress ready
    exit 0
  fi
  echo "hegn: installed state does not match the requested preset; provisioning again"
fi
"#
            )
        } else {
            String::new()
        };
        let mut script = format!(
            r#"#!/bin/bash
set -euo pipefail
export DEBIAN_FRONTEND=noninteractive
export PATH="/root/.local/bin:/usr/local/bin:$PATH"
MARKER={marker}
PACKAGE_MARKER={package_marker}
PROFILE_MARKER={profile_marker}
PACKAGE_HASH={package_hash}
PROFILE_HASH={profile_hash}
PROVISION_ID={provision_id}

progress() {{
  printf 'hegn-progress: {{"stage":"%s"}}\n' "$1"
}}

provision_failed() {{
  code=$?
  if [ "$code" -ne 0 ]; then
    printf 'hegn-progress: {{"stage":"failed","code":%s}}\n' "$code"
  fi
}}
trap provision_failed EXIT

{helpers}

grow_rootfs() {{
  root_source=$(findmnt -n -o SOURCE / 2>/dev/null || true)
  if [ -z "$root_source" ] || ! command -v growpart >/dev/null 2>&1; then
    return 0
  fi
  root_name=$(basename "$root_source")
  parent=$(lsblk -n -o PKNAME "$root_source" 2>/dev/null | head -n 1 || true)
  partnum=$(cat "/sys/class/block/$root_name/partition" 2>/dev/null || true)
  if [ -z "$parent" ] || [ -z "$partnum" ]; then
    return 0
  fi
  echo "hegn: growing the root filesystem"
  growpart "/dev/$parent" "$partnum" || true
  resize2fs "$root_source" || true
}}

install -d -m 0755 /var/lib/hegn
progress prepare
if [ -x /usr/local/sbin/hegn-apply-profile ]; then
  echo "hegn: applying harness profile"
  /usr/local/sbin/hegn-apply-profile || echo "hegn: profile apply failed" >&2
fi
if [ -x /usr/local/libexec/hegn-install-claude-hooks ]; then
  /usr/local/libexec/hegn-install-claude-hooks || echo "hegn: Claude hooks merge failed" >&2
fi
install -d -m 0755 /etc/profile.d /etc/fish/conf.d /usr/local/bin
# Installers often use ~/.local/bin. Make those tools available to the serial
# root login and the hegn user without a re-login.
if [ -d /root/.local/bin ]; then
  for tool in /root/.local/bin/*; do
    [ -e "$tool" ] || continue
    ln -sf "$tool" "/usr/local/bin/$(basename "$tool")"
  done
fi
cat >/etc/profile.d/hegn-path.sh <<'HEGN_PATH'
export PATH="/root/.local/bin:/usr/local/bin:$PATH"
HEGN_PATH
chmod 0644 /etc/profile.d/hegn-path.sh
cat >/etc/fish/conf.d/hegn-path.fish <<'HEGN_FISH_PATH'
set -gx PATH /root/.local/bin /usr/local/bin $PATH
HEGN_FISH_PATH
chmod 0644 /etc/fish/conf.d/hegn-path.fish
{legacy_upgrade}if [ -f "$MARKER" ] && [ "$(cat "$MARKER" 2>/dev/null || true)" != "$PROVISION_ID" ]; then
  # The cloud-init instance changed (for example after `hegn vm apply`). Drop
  # the marker so the harness setup runs again for this seed.
  echo "hegn: seed identity changed; re-running provisioning"
  rm -f "$MARKER"
fi
if [ -e "$MARKER" ] && [ -f "$PACKAGE_MARKER" ] && [ "$(cat "$PACKAGE_MARKER")" = "$PACKAGE_HASH" ]; then
  echo "hegn: preset already provisioned"
  progress ready
  exit 0
fi
progress grow
grow_rootfs
progress network
if ! apt_network_ready; then
  echo "hegn: warning: DNS is not ready yet" >&2
fi
echo "hegn: installing preset packages"
progress apt-update
if ! apt_update; then
  echo "hegn: apt-get update failed" >&2
  exit 1
fi
dpkg --configure -a || true
progress packages
"#,
            marker = Self::marker(),
            package_marker = Self::package_marker(),
            profile_marker = Self::profile_marker(),
            package_hash = self.package_hash(),
            profile_hash = self.profile_hash(),
            provision_id = shell_quote(provision_id),
            helpers = package_helpers(),
            legacy_upgrade = legacy_upgrade,
        );
        if !self.packages.is_empty() {
            script.push_str("apt_install ");
            script.push_str(&self.packages.join(" "));
            script.push_str(" || { echo \"hegn: package installation failed\" >&2; exit 1; }\n");
        }
        for user in dedupe_users(&self.login_users) {
            script.push_str("usermod -s ");
            script.push_str(self.shell.login_path());
            script.push(' ');
            script.push_str(user);
            script.push_str(" || { echo \"hegn: failed to set login shell\" >&2; exit 1; }\n");
        }
        if !self.toolchain_commands.is_empty() {
            script.push_str(
                r#"if [ -f "$PROFILE_MARKER" ] && [ "$(cat "$PROFILE_MARKER" 2>/dev/null || true)" = "$PROFILE_HASH" ]; then
  # Everything the toolchain commands depend on is unchanged, so keep the
  # installed toolchains instead of downloading them again.
  echo "hegn: toolchain configs unchanged"
else
progress toolchains
echo "hegn: installing toolchain configs"
"#,
            );
            for command in &self.toolchain_commands {
                script.push_str(command);
                script.push('\n');
            }
            script.push_str(
                r#"echo "$PROFILE_HASH" > "$PROFILE_MARKER"
fi
"#,
            );
        }
        script.push_str(
            r#"echo "$PACKAGE_HASH" > "$PACKAGE_MARKER"
apt-get clean || true
if [ -e "$MARKER" ]; then
  echo "hegn: harness already installed; package list updated"
  progress ready
  exit 0
fi
"#,
        );

        if self.needs_node {
            script.push_str(
                r#"progress node
if ! command -v node >/dev/null 2>&1 || [ "$(node -p 'process.versions.node.split(".")[0]')" -lt 22 ]; then
  echo "hegn: installing Node.js 22 from NodeSource"
  install -d -m 0700 /var/lib/hegn
  nodesource_script=$(mktemp /var/lib/hegn/nodesource.XXXXXX.sh)
  curl -fsSL --proto '=https' --proto-redir '=https' --retry 3 https://deb.nodesource.com/setup_22.x -o "$nodesource_script"
  bash "$nodesource_script"
  rm -f -- "$nodesource_script"
  apt_install nodejs || { echo "hegn: Node.js installation failed" >&2; exit 1; }
fi
"#,
            );
        }

        if let Some(harness) = self.harness {
            if !self.commands.is_empty() {
                script.push_str("progress harness\n");
                script.push_str("echo \"hegn: installing ");
                script.push_str(harness.label());
                script.push_str("\"\n");
                for command in &self.commands {
                    script.push_str(command);
                    script.push('\n');
                }
            }
            script.push_str(&format!(
                "if ! command -v {} >/dev/null 2>&1; then\n\
                   echo \"hegn: preset install finished but '{}' is not on PATH\" >&2\n\
                   exit 1\n\
                 fi\n",
                harness.command(),
                harness.command()
            ));
        }

        script.push_str(
            r#"printf '%s\n' "$PROVISION_ID" > "$MARKER"
progress ready
echo "hegn: preset ready"
"#,
        );
        script
    }
}

fn dedupe_users(users: &[String]) -> Vec<&str> {
    let mut unique = Vec::new();
    for user in users {
        if !unique.contains(&user.as_str()) {
            unique.push(user.as_str());
        }
    }
    unique
}

#[cfg(test)]
mod tests {
    use super::*;
    use hegn_config::{Harness, Shell};

    #[test]
    fn script_is_idempotent_and_writes_a_marker() {
        let script = ProvisionPlan::new(Some(Harness::ClaudeCode), &[])
            .unwrap()
            .script();
        assert!(script.contains(ProvisionPlan::marker()));
        assert!(script.contains(ProvisionPlan::package_marker()));
        assert!(script.contains(ProvisionPlan::profile_marker()));
        assert!(script.contains("if [ -e \"$MARKER\" ]"));
        assert!(script.contains("@anthropic-ai/claude-code"));
        assert!(script.contains("install -y --no-install-recommends"));
        assert!(script.contains("grow_rootfs"));
        assert!(script.contains("apt_network_ready"));
    }

    #[test]
    fn claude_hooks_are_merged_after_the_profile_apply() {
        let script = ProvisionPlan::new(Some(Harness::ClaudeCode), &[])
            .unwrap()
            .script();
        let apply = script
            .find("/usr/local/sbin/hegn-apply-profile ||")
            .expect("the provisioner applies the profile");
        let merge = script
            .find("/usr/local/libexec/hegn-install-claude-hooks")
            .expect("the provisioner merges the Claude hooks");
        assert!(
            apply < merge,
            "the Claude hooks must be merged after the profile apply: {script}"
        );
        assert!(
            script.contains(
                "/usr/local/libexec/hegn-install-claude-hooks || echo \"hegn: Claude hooks merge failed\" >&2"
            ),
            "{script}"
        );
    }

    #[test]
    fn the_script_markers_match_the_plan_fingerprints() {
        let plan = rust_plan();
        let script = plan.script_with_id("hegn-demo-v13-test");

        assert!(
            script.contains(&format!("PACKAGE_HASH={}", plan.package_hash())),
            "{script}"
        );
        assert!(
            script.contains(&format!("PROFILE_HASH={}", plan.profile_hash())),
            "{script}"
        );
        assert!(
            script.contains("\"$PACKAGE_HASH\" > \"$PACKAGE_MARKER\""),
            "the provision fingerprint is stored in the guest: {script}"
        );
        assert!(
            script.contains("\"$PROFILE_HASH\" > \"$PROFILE_MARKER\""),
            "the toolchain fingerprint is stored in the guest: {script}"
        );
    }

    #[test]
    fn the_script_skips_unchanged_toolchains_before_installing_them() {
        let plan = rust_plan();
        let script = plan.script();

        let check = script
            .find("$(cat \"$PROFILE_MARKER\" 2>/dev/null || true)\" = \"$PROFILE_HASH\"")
            .expect("the guest must compare the profile marker");
        let unchanged = script
            .find("hegn: toolchain configs unchanged")
            .expect("a skipped toolchain stage must be announced");
        let install = script
            .find("hegn: installing toolchain configs")
            .expect("the toolchain commands stay in the script");
        let rewrite = script[install..]
            .find("\"$PROFILE_HASH\" > \"$PROFILE_MARKER\"")
            .expect("a toolchain run must refresh the marker");
        let rewrite = install + rewrite;
        assert!(check < unchanged && unchanged < install && install < rewrite);

        for command in &plan.toolchain_commands {
            let position = script.find(command).expect("every toolchain command runs");
            assert!(
                install < position && position < rewrite,
                "the toolchain command must stay inside the install branch"
            );
        }

        // A plan without toolchain commands cannot skip anything, so the
        // marker check must not be emitted at all.
        let none = ProvisionPlan::new(None, &[]).unwrap().script();
        assert!(!none.contains("toolchain configs unchanged"), "{none}");
    }

    /// A plan with real toolchain configs, resolved from a profile store.
    fn rust_plan() -> ProvisionPlan {
        let dir = tempfile::tempdir().unwrap();
        let config = hegn_config::Config {
            profiles_dir: dir.path().join("profiles"),
            ..hegn_config::Config::default()
        };
        std::fs::create_dir_all(&config.profiles_dir).unwrap();
        let vm = hegn_config::vm::VmConfig {
            name: "demo".into(),
            profiles: vec!["rust".into()],
            ..hegn_config::vm::VmConfig::default()
        };
        ProvisionPlan::for_vm(&config, &vm).unwrap()
    }

    #[test]
    fn provision_id_is_written_to_the_marker_and_forces_a_rerun() {
        let plan = ProvisionPlan::new(Some(Harness::Opencode), &[]).unwrap();
        let first = plan.script_with_id("hegn-demo-v13-aaaa");
        let second = plan.script_with_id("hegn-demo-v13-bbbb");
        assert!(first.contains("PROVISION_ID=hegn-demo-v13-aaaa"), "{first}");
        assert!(first.contains("re-running provisioning"), "{first}");
        assert!(
            first.contains("printf '%s\\n' \"$PROVISION_ID\" > \"$MARKER\""),
            "{first}"
        );
        assert_ne!(first, second);
        assert_eq!(plan.script(), plan.script_with_id("0"));
    }

    #[test]
    fn provision_script_is_valid_bash() {
        let mut scripts: Vec<(&str, String)> = Harness::ALL
            .into_iter()
            .map(|harness| {
                (
                    harness.label(),
                    ProvisionPlan::new(Some(harness), &["jq".into()])
                        .unwrap()
                        .script(),
                )
            })
            .collect();
        scripts.push(("none", ProvisionPlan::new(None, &[]).unwrap().script()));
        scripts.push(("fish", shell_plan(Shell::Fish, true, None, None).script()));
        scripts.push((
            "zsh",
            shell_plan(Shell::Zsh, false, None, Some(Harness::Opencode)).script(),
        ));
        // A plan with toolchains renders the extra profile-marker branch, so
        // that shape must be syntax checked as well.
        scripts.push(("rust toolchains", rust_plan().script()));

        for (label, script) in scripts {
            let output = std::process::Command::new("bash")
                .arg("-n")
                .arg("-c")
                .arg(&script)
                .output()
                .expect("bash is required for the provisioning script");
            assert!(
                output.status.success(),
                "{label}: {}",
                String::from_utf8_lossy(&output.stderr)
            );
        }
    }

    #[test]
    fn user_packages_appear_only_as_validated_apt_arguments() {
        use hegn_config::safe_package_name;

        let plan = ProvisionPlan::new(None, &["tmux".into()]).unwrap();
        let script = plan.script();
        let install_lines: Vec<_> = script
            .lines()
            .filter(|line| line.starts_with("apt_install "))
            .collect();
        assert_eq!(install_lines.len(), 1, "{script}");
        let arguments = install_lines[0]
            .strip_prefix("apt_install ")
            .unwrap()
            .split(" || {")
            .next()
            .unwrap();
        assert_eq!(arguments.split(' ').next_back(), Some("tmux"));
        assert!(
            arguments.split(' ').all(safe_package_name),
            "every argument must be a validated package name: {arguments}"
        );
        let occurrences: Vec<_> = script
            .lines()
            .filter(|line| line.contains("tmux"))
            .collect();
        assert_eq!(
            occurrences,
            vec![
                "  dpkg-query -W -f='${Status}' tmux 2>/dev/null | grep -q 'install ok installed' || plan_ok=0",
                "apt_install git curl ca-certificates ripgrep fd-find less jq tmux || { echo \"hegn: package installation failed\" >&2; exit 1; }",
            ],
            "the user package must only appear as a validated check or apt argument: {script}"
        );
    }

    #[test]
    fn the_script_is_deterministic_for_identical_plans() {
        let plan = ProvisionPlan::new(Some(Harness::Opencode), &["tmux".into()]).unwrap();
        let first = plan.script();
        assert_eq!(first, plan.script());
        assert_eq!(
            first,
            ProvisionPlan::new(Some(Harness::Opencode), &["tmux".into()])
                .unwrap()
                .script()
        );
        assert!(first.contains(&plan.package_hash()));
        assert_eq!(first.matches(&plan.package_hash()).count(), 1);
    }

    fn shell_plan(
        shell: Shell,
        hardening: bool,
        ssh_user: Option<hegn_config::vm::SshUser>,
        harness: Option<Harness>,
    ) -> ProvisionPlan {
        let dir = tempfile::tempdir().unwrap();
        let mut config = hegn_config::Config {
            profiles_dir: dir.path().join("profiles"),
            ..hegn_config::Config::default()
        };
        config.guest_credential_hardening = hardening;
        std::fs::create_dir_all(&config.profiles_dir).unwrap();
        let vm = hegn_config::vm::VmConfig {
            name: "demo".into(),
            harness,
            shell,
            ssh_user,
            ..hegn_config::vm::VmConfig::default()
        };
        vm.validate().unwrap();
        ProvisionPlan::for_vm(&config, &vm).unwrap()
    }

    #[test]
    fn login_shell_is_set_for_root_ssh_user_and_serial_autologin_deduped() {
        let bash = shell_plan(Shell::Bash, false, None, None).script();
        assert!(
            bash.contains(
                "usermod -s /bin/bash root || { echo \"hegn: failed to set login shell\" >&2; exit 1; }"
            ),
            "{bash}"
        );
        assert!(!bash.contains("usermod -s /bin/bash root root"), "{bash}");

        let fish = shell_plan(Shell::Fish, true, None, None).script();
        let fish_usermod: Vec<_> = fish
            .lines()
            .filter(|line| line.starts_with("usermod -s /usr/bin/fish "))
            .collect();
        assert_eq!(
            fish_usermod,
            vec![
                "usermod -s /usr/bin/fish root || { echo \"hegn: failed to set login shell\" >&2; exit 1; }",
                "usermod -s /usr/bin/fish hegn || { echo \"hegn: failed to set login shell\" >&2; exit 1; }",
            ],
            "{fish}"
        );
        assert!(
            !fish.contains("usermod -s /usr/bin/fish root hegn"),
            "usermod accepts exactly one login per invocation: {fish}"
        );

        let zsh = shell_plan(
            Shell::Zsh,
            false,
            Some(hegn_config::vm::SshUser::Ubuntu),
            None,
        )
        .script();
        let zsh_usermod: Vec<_> = zsh
            .lines()
            .filter(|line| line.starts_with("usermod -s /usr/bin/zsh "))
            .collect();
        assert_eq!(
            zsh_usermod,
            vec![
                "usermod -s /usr/bin/zsh root || { echo \"hegn: failed to set login shell\" >&2; exit 1; }",
                "usermod -s /usr/bin/zsh ubuntu || { echo \"hegn: failed to set login shell\" >&2; exit 1; }",
            ],
            "{zsh}"
        );
        assert!(
            !zsh.contains("usermod -s /usr/bin/zsh root ubuntu"),
            "usermod accepts exactly one login per invocation: {zsh}"
        );

        // The login shell must be set after apt installed the shell package and
        // before the early exit for an already installed harness.
        let install = fish.find("apt_install ").expect("apt_install line");
        let usermod = fish.find("usermod -s /usr/bin/fish").expect("usermod line");
        let early_exit = fish
            .find("harness already installed; package list updated")
            .expect("early harness exit");
        assert!(install < usermod && usermod < early_exit, "{fish}");
    }

    #[test]
    fn legacy_marker_upgrade_only_runs_for_bash() {
        let bash_plan = shell_plan(Shell::Bash, false, None, None);
        let bash = bash_plan.script();
        assert!(
            bash.contains("if [ -e \"$MARKER\" ] && [ ! -f \"$PACKAGE_MARKER\" ]; then"),
            "{bash}"
        );
        assert!(
            bash.contains("hegn: recorded the existing package set"),
            "{bash}"
        );
        assert!(
            bash.contains("echo \"$PROVISION_ID\" > \"$MARKER\""),
            "{bash}"
        );
        // The shortcut only records the new fingerprints after checking that
        // the requested packages are really installed.
        for package in &bash_plan.packages {
            assert!(
                bash.contains(&format!(
                    "dpkg-query -W -f='${{Status}}' {package} 2>/dev/null | grep -q 'install ok installed' || plan_ok=0"
                )),
                "missing installed-state check for {package}: {bash}"
            );
        }
        assert!(bash.contains("if [ \"$plan_ok\" = 1 ]; then"), "{bash}");
        assert!(
            !bash.contains("command -v opencode"),
            "a plan without a harness must not check for a harness binary: {bash}"
        );
        let legacy = bash
            .find("hegn: recorded the existing package set")
            .expect("legacy shortcut");
        let seed_cleanup = bash
            .find("hegn: seed identity changed; re-running provisioning")
            .expect("seed identity cleanup");
        let unchanged = bash
            .find("hegn: preset already provisioned")
            .expect("early exit");
        assert!(
            legacy < seed_cleanup && legacy < unchanged,
            "the legacy shortcut must run before marker cleanup so upgrades cannot delete its marker: {bash}"
        );

        // A changed harness must fail the verification check instead of being
        // recorded as already installed.
        let with_harness = shell_plan(Shell::Bash, false, None, Some(Harness::Opencode)).script();
        assert!(
            with_harness.contains("command -v opencode >/dev/null 2>&1 || plan_ok=0"),
            "{with_harness}"
        );

        // Toolchain configs cannot be verified offline, so those plans always
        // take the full provisioning path.
        let toolchains = rust_plan().script();
        assert!(
            !toolchains.contains("hegn: recorded the existing package set"),
            "{toolchains}"
        );
        assert!(!toolchains.contains("plan_ok=1"), "{toolchains}");

        for (label, script) in [
            ("fish", shell_plan(Shell::Fish, true, None, None).script()),
            ("zsh", shell_plan(Shell::Zsh, false, None, None).script()),
        ] {
            assert!(
                !script.contains("[ ! -f \"$PACKAGE_MARKER\" ]"),
                "{label}: the legacy shortcut must not skip shell provisioning: {script}"
            );
            assert!(
                !script.contains("hegn: recorded the existing package set"),
                "{label}: the legacy shortcut must be omitted: {script}"
            );
            let install = script
                .find("apt_install ")
                .unwrap_or_else(|| panic!("{label}: missing apt_install"));
            let usermod = script
                .find("usermod -s ")
                .unwrap_or_else(|| panic!("{label}: missing usermod"));
            let early_exit = script
                .find("harness already installed; package list updated")
                .unwrap_or_else(|| panic!("{label}: missing harness early exit"));
            assert!(
                install < usermod && usermod < early_exit,
                "{label}: shell package and usermod must run before the harness early exit: {script}"
            );
        }
    }

    #[test]
    fn path_snippets_are_written_before_early_exits() {
        let script = ProvisionPlan::new(None, &[]).unwrap().script();
        assert!(
            script.contains(
                "cat >/etc/fish/conf.d/hegn-path.fish <<'HEGN_FISH_PATH'\nset -gx PATH /root/.local/bin /usr/local/bin $PATH\nHEGN_FISH_PATH"
            ),
            "{script}"
        );
        assert!(
            script.contains("install -d -m 0755 /etc/profile.d /etc/fish/conf.d /usr/local/bin"),
            "{script}"
        );
        let fish_path = script
            .find("chmod 0644 /etc/fish/conf.d/hegn-path.fish")
            .expect("fish path snippet");
        let unchanged = script
            .find("hegn: preset already provisioned")
            .expect("first early exit");
        let recorded = script
            .find("hegn: recorded the existing package set")
            .expect("upgrade early exit");
        assert!(
            fish_path < unchanged && fish_path < recorded,
            "existing VMs must receive the path snippets before any early exit: {script}"
        );
    }

    #[test]
    fn none_harness_script_has_no_harness_stage_or_verify() {
        let script = ProvisionPlan::new(None, &[]).unwrap().script();
        assert!(!script.contains("progress harness"), "{script}");
        assert!(!script.contains("is not on PATH"), "{script}");
        assert!(!script.contains("@opencode/cli"), "{script}");
    }

    #[test]
    fn the_package_install_line_never_spans_multiple_lines() {
        for harness in Harness::ALL {
            let script = ProvisionPlan::new(Some(harness), &["tmux".into()])
                .unwrap()
                .script();
            for line in script.lines().filter(|line| line.contains("apt_install ")) {
                assert!(
                    line.trim_start().starts_with("apt_install "),
                    "unexpected apt line: {line:?}"
                );
                assert!(
                    !line.trim_end().ends_with('\\'),
                    "the package list must not continue on another line: {line:?}"
                );
            }
        }
    }
}
