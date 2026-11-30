//! The generated first-boot install script.
//!
//! The script is kept as plain shell so it can be inspected in the NoCloud seed
//! and re-run manually when debugging a guest. Only validated package names and
//! static command strings are interpolated.

use crate::shared::text::shell_quote;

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

# The cloud image starts with a static guest route. systemd-resolved can still
# be warming up when the provisioner starts, so wait for DNS and fall back to
# the guarded public resolvers instead of letting apt burn minutes on retries.
apt_network_ready() {{
  attempt=0
  while [ "$attempt" -lt 12 ]; do
    if getent ahostsv4 archive.ubuntu.com >/dev/null 2>&1; then
      return 0
    fi
    attempt=$((attempt + 1))
    sleep 2
  done
  if [ -L /etc/resolv.conf ] || ! grep -q '^nameserver 1.1.1.1' /etc/resolv.conf 2>/dev/null; then
    rm -f /etc/resolv.conf
    printf 'nameserver 1.1.1.1\nnameserver 9.9.9.9\n' > /etc/resolv.conf
  fi
  attempt=0
  while [ "$attempt" -lt 10 ]; do
    if getent ahostsv4 archive.ubuntu.com >/dev/null 2>&1; then
      return 0
    fi
    attempt=$((attempt + 1))
    sleep 2
  done
  return 1
}}

apt_update() {{
  attempt=0
  while [ "$attempt" -lt 5 ]; do
    if apt-get -o Acquire::Retries=5 -o DPkg::Lock::Timeout=300 update; then
      return 0
    fi
    attempt=$((attempt + 1))
    sleep 5
  done
  return 1
}}

apt_install() {{
  attempt=0
  while [ "$attempt" -lt 3 ]; do
    if apt-get -o Acquire::Retries=5 -o DPkg::Lock::Timeout=300 \
      install -y --no-install-recommends "$@"; then
      return 0
    fi
    dpkg --configure -a || true
    attempt=$((attempt + 1))
    sleep 5
  done
  return 1
}}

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
if [ -f "$MARKER" ] && [ "$(cat "$MARKER" 2>/dev/null || true)" != "$PROVISION_ID" ]; then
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
if [ -e "$MARKER" ] && [ ! -f "$PACKAGE_MARKER" ]; then
  # Upgrade from a hegn version without a package marker: keep the existing,
  # already provisioned harness instead of hitting the network again.
  echo "$PACKAGE_HASH" > "$PACKAGE_MARKER"
  echo "$PROFILE_HASH" > "$PROFILE_MARKER"
  echo "hegn: recorded the existing package set"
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
echo 'Acquire::ForceIPv4 "true";' >/etc/apt/apt.conf.d/99hegn-ipv4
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
        );
        if !self.packages.is_empty() {
            script.push_str("apt_install ");
            script.push_str(&self.packages.join(" "));
            script.push_str(" || { echo \"hegn: package installation failed\" >&2; exit 1; }\n");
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

        if !self.commands.is_empty() {
            script.push_str("progress harness\n");
            script.push_str("echo \"hegn: installing ");
            script.push_str(self.harness.label());
            script.push_str("\"\n");
            for command in &self.commands {
                script.push_str(command);
                script.push('\n');
            }
        }

        if self.harness.command() != "shell" {
            script.push_str(&format!(
                "if ! command -v {} >/dev/null 2>&1; then\n\
                   echo \"hegn: preset install finished but '{}' is not on PATH\" >&2\n\
                   exit 1\n\
                 fi\n",
                self.harness.command(),
                self.harness.command()
            ));
        }

        script.push_str(
            r#"install -d -m 0755 /usr/local/bin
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
printf '%s\n' "$PROVISION_ID" > "$MARKER"
progress ready
echo "hegn: preset ready"
"#,
        );
        script
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Harness;

    #[test]
    fn script_is_idempotent_and_writes_a_marker() {
        let script = ProvisionPlan::new(Harness::ClaudeCode, &[])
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
        let shell = ProvisionPlan::new(Harness::Shell, &[]).unwrap().script();
        assert!(!shell.contains("toolchain configs unchanged"), "{shell}");
    }

    /// A plan with real toolchain configs, resolved from a profile store.
    fn rust_plan() -> ProvisionPlan {
        let dir = tempfile::tempdir().unwrap();
        let config = crate::config::Config {
            profiles_dir: dir.path().join("profiles"),
            ..crate::config::Config::default()
        };
        std::fs::create_dir_all(&config.profiles_dir).unwrap();
        let vm = crate::vm::config::VmConfig {
            name: "demo".into(),
            profiles: vec!["rust".into()],
            ..crate::vm::config::VmConfig::default()
        };
        ProvisionPlan::for_vm(&config, &vm).unwrap()
    }

    #[test]
    fn provision_id_is_written_to_the_marker_and_forces_a_rerun() {
        let plan = ProvisionPlan::new(Harness::Opencode, &[]).unwrap();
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
                    ProvisionPlan::new(harness, &["jq".into()])
                        .unwrap()
                        .script(),
                )
            })
            .collect();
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
        use crate::config::safe_package_name;

        let plan = ProvisionPlan::new(Harness::Shell, &["tmux".into()]).unwrap();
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
        assert_eq!(
            script.matches("tmux").count(),
            1,
            "the user package must not be interpolated anywhere else"
        );
    }

    #[test]
    fn the_script_is_deterministic_for_identical_plans() {
        let plan = ProvisionPlan::new(Harness::Opencode, &["tmux".into()]).unwrap();
        let first = plan.script();
        assert_eq!(first, plan.script());
        assert_eq!(
            first,
            ProvisionPlan::new(Harness::Opencode, &["tmux".into()])
                .unwrap()
                .script()
        );
        assert!(first.contains(&plan.package_hash()));
        assert_eq!(first.matches(&plan.package_hash()).count(), 1);
    }

    #[test]
    fn the_package_install_line_never_spans_multiple_lines() {
        for harness in Harness::ALL {
            let script = ProvisionPlan::new(harness, &["tmux".into()])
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
