//! Shared guest-side apt shell helpers.
//!
//! Both the first-boot provisioner and the update helper source these
//! functions so DNS readiness, IPv4-only apt configuration and retry/lock
//! behaviour stay identical.

/// Shell functions for DNS readiness, apt update and apt install.
pub(crate) fn package_helpers() -> &'static str {
    r#"# The cloud image starts with a static guest route. systemd-resolved can still
# be warming up when the provisioner starts, so wait for DNS and fall back to
# the guarded public resolvers instead of letting apt burn minutes on retries.
apt_network_ready() {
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
}

apt_update() {
  echo 'Acquire::ForceIPv4 "true";' >/etc/apt/apt.conf.d/99hegn-ipv4
  attempt=0
  while [ "$attempt" -lt 5 ]; do
    if apt-get -o Acquire::Retries=5 -o DPkg::Lock::Timeout=300 update; then
      return 0
    fi
    attempt=$((attempt + 1))
    sleep 5
  done
  return 1
}

apt_install() {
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
}
"#
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn package_helpers_define_apt_functions_and_ipv4_config() {
        let helpers = package_helpers();
        assert!(helpers.contains("apt_network_ready()"));
        assert!(helpers.contains("apt_update()"));
        assert!(helpers.contains("apt_install()"));
        assert!(helpers.contains("Acquire::ForceIPv4"));
        assert!(helpers.contains("DPkg::Lock::Timeout=300"));
        let output = std::process::Command::new("bash")
            .arg("-n")
            .arg("-c")
            .arg(helpers)
            .output()
            .expect("bash is required");
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
}
