//! Shell scripts that apply and remove the guarded-network configuration.

use std::ffi::{OsStr, OsString};
use std::process::{Command, Stdio};

use anyhow::{Context, Result, bail};

use super::addressing::{control_host_ip, control_mac, control_tap_name, host_ip, mac, tap_name};
use super::firewall::{host_firewall_cleanup, host_firewall_coexistence, nft_rules};
use super::privilege::safe_user;
use super::{CONTROL_TAP_POOL, TAP_POOL};
use crate::shared::text::shell_quote_os;

/// Shell script that creates the TAP pool and installs the nftables table.
/// `user` must pass [`safe_user`]; it is embedded in the script deliberately.
/// `endpoints` are the TCP ports exposed from the host loopback; ports below
/// 1024 are rejected by [`crate::config::validate_local_endpoints`] before this
/// function is reached. The script also exempts the TAP pool from the host
/// firewall's routed policy; see [`host_firewall_coexistence`].
pub fn setup_script(user: &str, endpoints: &[u16]) -> Result<String> {
    if !safe_user(user) {
        bail!("invalid user name for TAP ownership: {user:?}");
    }
    for port in endpoints {
        if *port < 1024 {
            bail!("endpoint port {port} is privileged and cannot be exposed");
        }
    }
    let mut script = String::from(
        "set -eu\n\
         PATH=/usr/sbin:/usr/bin:/sbin:/bin\n\
         export PATH\n",
    );
    script.push_str(&format!("uid=$(id -u {user})\n"));
    // A TAP's owner can attach to it and inject traffic without
    // CAP_NET_ADMIN, so ownership must be reconciled on every setup run. Check
    // sysfs per-interface (`tun_flags` proves it is a tun/tap device and
    // `owner` holds the numeric owner UID) rather than `ip tuntap show`, which
    // ignores `dev <name>` and dumps every TAP on the host.
    script.push_str(
        "sysctl -q -w net.ipv4.ip_forward=1\n\
         install -d -m 0755 /run/hegn\n",
    );
    let route_localnet = if endpoints.is_empty() { 0 } else { 1 };
    for index in 0..TAP_POOL {
        let tap = tap_name(index);
        let addr = host_ip(index);
        let tap_mac = mac(index);
        script.push_str(&format!(
            "if [ -e \"/sys/class/net/{tap}\" ]; then\n\
             \x20 if [ ! -e \"/sys/class/net/{tap}/tun_flags\" ] || \\\n\
             \x20    [ \"$(cat \"/sys/class/net/{tap}/owner\" 2>/dev/null || true)\" != \"$uid\" ]; then\n\
             \x20   ip link del dev {tap}\n\
             \x20 fi\n\
             fi\n\
             if [ ! -e \"/sys/class/net/{tap}\" ]; then\n\
             \x20 ip tuntap add dev {tap} mode tap user {user}\n\
             fi\n\
             ip link set dev {tap} address {tap_mac}\n\
             ip addr replace {addr}/30 dev {tap}\n\
             ip link set {tap} up\n"
        ));
    }
    // DNAT to 127.0.0.1 needs route_localnet on each data TAP; reset it to 0
    // when endpoints are absent so removing the last endpoint closes the hole.
    script.push_str("sysctl -q -w");
    for index in 0..TAP_POOL {
        script.push_str(&format!(
            " net.ipv4.conf.{}.route_localnet={route_localnet}",
            tap_name(index)
        ));
    }
    script.push('\n');
    // The control pool is always present: SSH attach needs it even for
    // `network = "off"`. It is a host-only `/30` link, so it deliberately does
    // not get `route_localnet` (there is no DNAT on this family). Ownership is
    // reconciled exactly like the data pool, because the TAP owner can inject
    // traffic without CAP_NET_ADMIN.
    for index in 0..CONTROL_TAP_POOL {
        let tap = control_tap_name(index);
        let addr = control_host_ip(index);
        let tap_mac = control_mac(index);
        script.push_str(&format!(
            "if [ -e \"/sys/class/net/{tap}\" ]; then\n\
             \x20 if [ ! -e \"/sys/class/net/{tap}/tun_flags\" ] || \\\n\
             \x20    [ \"$(cat \"/sys/class/net/{tap}/owner\" 2>/dev/null || true)\" != \"$uid\" ]; then\n\
             \x20   ip link del dev {tap}\n\
             \x20 fi\n\
             fi\n\
             if [ ! -e \"/sys/class/net/{tap}\" ]; then\n\
             \x20 ip tuntap add dev {tap} mode tap user {user}\n\
             fi\n\
             ip link set dev {tap} address {tap_mac}\n\
             ip addr replace {addr}/30 dev {tap}\n\
             ip link set {tap} up\n"
        ));
    }
    // One nft file is one transaction. `add` makes the delete idempotent and
    // `table` recreates the guard in the same batch, so a failed apply leaves
    // the previous table installed. Clearing it in a separate call would open
    // a window where guests run without the guard while the host-firewall
    // carve-outs below still accept their traffic.
    script.push_str(
        "# Replace the guard atomically: add+delete+recreate in one nft batch.\n\
         nft -f - <<'HEGN_NFT'\n\
         add table inet hegn\n\
         delete table inet hegn\n",
    );
    script.push_str(&nft_rules(endpoints));
    script.push_str("HEGN_NFT\n");
    script.push_str(&host_firewall_coexistence());
    Ok(script)
}

/// Reinstall only the nftables guard and endpoint DNAT rules. The TAP pool and
/// the host-firewall exemptions stay untouched, so changing an endpoint port
/// does not interrupt running guests.
pub fn reload_script(endpoints: &[u16]) -> Result<String> {
    for port in endpoints {
        if *port < 1024 {
            bail!("endpoint port {port} is privileged and cannot be exposed");
        }
    }
    let mut endpoints = endpoints.to_vec();
    endpoints.sort_unstable();
    endpoints.dedup();
    let mut script = String::from(
        "set -eu\n\
         PATH=/usr/sbin:/usr/bin:/sbin:/bin\n\
         export PATH\n",
    );
    // DNAT to 127.0.0.1 needs route_localnet; turn it off again when the last
    // endpoint is removed.
    let route_localnet = if endpoints.is_empty() { 0 } else { 1 };
    for index in 0..TAP_POOL {
        script.push_str(&format!(
            "sysctl -q -w net.ipv4.conf.{}.route_localnet={route_localnet}\n",
            tap_name(index)
        ));
    }
    // Same single-transaction replacement as setup: a broken reload must leave
    // the running guard in place rather than removing it and failing to re-add.
    script.push_str(
        "# Replace the guard atomically: add+delete+recreate in one nft batch.\n\
         nft -f - <<'HEGN_NFT'\n\
         add table inet hegn\n\
         delete table inet hegn\n",
    );
    script.push_str(&nft_rules(&endpoints));
    script.push_str("HEGN_NFT\n");
    Ok(script)
}

pub fn teardown_script() -> String {
    let mut script = String::from(
        "set -eu\n\
         PATH=/usr/sbin:/usr/bin:/sbin:/bin\n\
         export PATH\n\
         nft delete table inet hegn 2>/dev/null || true\n",
    );
    for index in 0..TAP_POOL {
        script.push_str(&format!(
            "ip link del dev {} 2>/dev/null || true\n",
            tap_name(index)
        ));
    }
    for index in 0..CONTROL_TAP_POOL {
        script.push_str(&format!(
            "ip link del dev {} 2>/dev/null || true\n",
            control_tap_name(index)
        ));
    }
    script.push_str(&host_firewall_cleanup());
    script.push_str("rm -f /run/hegn/network.json\n");
    script
}

pub(super) fn run_script(script: &str) -> Result<()> {
    // Absolute shell: the privileged caller's PATH must not choose the
    // interpreter that parses the root script.
    let output = Command::new("/bin/sh")
        .arg("-c")
        .arg(script)
        .stdin(Stdio::null())
        .output()
        .context("failed to run the network setup script")?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        bail!("network script failed: {}", stderr.trim());
    }
    Ok(())
}

/// Render a command line with POSIX shell quoting for the pre-sudo echo.
pub(super) fn render_command(program: &str, args: &[OsString]) -> String {
    std::iter::once(OsStr::new(program))
        .chain(args.iter().map(OsString::as_os_str))
        .map(shell_quote_os)
        .collect::<Vec<_>>()
        .join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn route_localnet_is_only_enabled_with_endpoints() {
        let plain = setup_script("alice", &[]).unwrap();
        assert!(!plain.contains("route_localnet=1"), "{plain}");
        assert!(
            plain.contains("net.ipv4.conf.hegn0.route_localnet=0"),
            "{plain}"
        );

        let exposed = setup_script("alice", &[11434]).unwrap();
        assert!(
            exposed.contains("net.ipv4.conf.hegn0.route_localnet=1"),
            "{exposed}"
        );
        assert!(exposed.contains("tcp dport @endpoint_ports"), "{exposed}");
    }

    #[test]
    fn privileged_endpoint_ports_are_rejected() {
        assert!(setup_script("alice", &[22]).is_err());
        assert!(setup_script("alice", &[0]).is_err());
    }

    #[test]
    fn setup_script_creates_every_pool_tap() {
        let script = setup_script("alice", &[]).unwrap();
        for index in 0..TAP_POOL {
            assert!(script.contains(&format!(
                "ip tuntap add dev {} mode tap user alice",
                tap_name(index)
            )));
        }
        for index in 0..CONTROL_TAP_POOL {
            assert!(script.contains(&format!(
                "ip tuntap add dev {} mode tap user alice",
                control_tap_name(index)
            )));
        }
        assert!(script.contains("nft -f -"));
    }

    #[test]
    fn setup_script_creates_control_taps_with_their_own_slice_and_mac() {
        let script = setup_script("alice", &[]).unwrap();
        for index in 0..CONTROL_TAP_POOL {
            let tap = control_tap_name(index);
            assert!(
                script.contains(&format!("ip tuntap add dev {tap} mode tap user alice")),
                "missing control TAP {tap}:\n{script}"
            );
            assert!(
                script.contains(&format!(
                    "ip link set dev {tap} address {}",
                    control_mac(index)
                )),
                "missing control MAC for {tap}:\n{script}"
            );
            assert!(
                script.contains(&format!(
                    "ip addr replace {}/30 dev {tap}",
                    control_host_ip(index)
                )),
                "missing control address for {tap}:\n{script}"
            );
            assert!(
                script.contains(&format!("ip link set {tap} up\n")),
                "control TAP {tap} must be brought up:\n{script}"
            );
        }
    }

    #[test]
    fn control_taps_never_enable_route_localnet() {
        let script = setup_script("alice", &[11434]).unwrap();
        for index in 0..CONTROL_TAP_POOL {
            assert!(
                !script.contains(&format!(
                    "net.ipv4.conf.{}.route_localnet",
                    control_tap_name(index)
                )),
                "control TAP {} must not get route_localnet:\n{script}",
                control_tap_name(index)
            );
        }
        assert_eq!(
            script.matches("route_localnet=1").count(),
            TAP_POOL as usize,
            "route_localnet is a data-TAP-only setting:\n{script}"
        );
    }

    #[test]
    fn teardown_script_deletes_both_tap_families() {
        let script = teardown_script();
        for index in 0..CONTROL_TAP_POOL {
            assert!(
                script.contains(&format!(
                    "ip link del dev {} 2>/dev/null || true",
                    control_tap_name(index)
                )),
                "missing control TAP deletion for {}:\n{script}",
                control_tap_name(index)
            );
        }
    }

    #[test]
    fn reload_script_loads_control_rules_without_touching_taps() {
        let script = reload_script(&[]).unwrap();
        assert!(script.contains("set hegn_control_ifaces"), "{script}");
        assert!(script.contains("set hegn_control_hosts"), "{script}");
        assert!(
            script.contains("iifname \"hegnc0\" ip saddr != 10.214.0.2/32 counter drop"),
            "{script}"
        );
        assert!(
            script.contains("iifname @hegn_control_ifaces counter drop"),
            "{script}"
        );
        for forbidden in ["ip tuntap", "ip link", "ip addr"] {
            assert!(
                !script.contains(forbidden),
                "reload must not touch TAPs ({forbidden}):\n{script}"
            );
        }
    }

    #[test]
    fn setup_and_reload_scripts_are_deterministic() {
        assert_eq!(
            setup_script("alice", &[11434]).unwrap(),
            setup_script("alice", &[11434]).unwrap()
        );
        assert_eq!(
            reload_script(&[11434]).unwrap(),
            reload_script(&[11434]).unwrap()
        );
    }

    #[test]
    fn host_firewall_carve_out_stays_data_only() {
        let script = setup_script("alice", &[]).unwrap();
        for marker in [
            "ufw route allow in on hegnc",
            "filter FORWARD 0 -i hegnc",
            "iptables -w -I FORWARD 1 -i hegnc",
        ] {
            assert!(
                !script.contains(marker),
                "control TAPs must not be exempted from the host forward policy: {marker}"
            );
        }
    }

    #[test]
    fn setup_script_exempts_the_tap_pool_from_the_host_firewall() {
        let script = setup_script("alice", &[]).unwrap();
        // The carve-out only ever runs when the host firewall is active, so a
        // plain host without one is left untouched.
        assert!(script.contains("ufw status 2>/dev/null | grep -qx 'Status: active'"));
        assert!(script.contains("firewall-cmd --state >/dev/null 2>&1"));
        assert!(script.contains("grep -qx -- '-P FORWARD DROP'"));
        for index in 0..TAP_POOL {
            let tap = tap_name(index);
            assert!(
                script.contains(&format!("ufw route allow in on {tap} >/dev/null")),
                "missing ufw exemption for {tap}"
            );
            assert!(
                script.contains(&format!(
                    "firewall-cmd --quiet --direct --add-rule ipv4 filter FORWARD 0 -i {tap} \
                     -j ACCEPT"
                )),
                "missing firewalld exemption for {tap}"
            );
            assert!(
                script.contains(&format!("iptables -w -I FORWARD 1 -i {tap} -j ACCEPT")),
                "missing iptables exemption for {tap}"
            );
        }
        // The guard itself must stay the only allow-list.
        assert!(script.contains("tcp dport { 80, 443 } accept"), "{script}");
    }

    #[test]
    fn teardown_script_removes_the_host_firewall_exemptions() {
        let script = teardown_script();
        for index in 0..TAP_POOL {
            let tap = tap_name(index);
            assert!(script.contains(&format!("ufw route delete allow in on {tap}")));
            assert!(script.contains(&format!(
                "firewall-cmd --quiet --direct --remove-rule ipv4 filter FORWARD 0 -i {tap} \
                 -j ACCEPT"
            )));
            assert!(script.contains(&format!("iptables -w -D FORWARD -i {tap} -j ACCEPT")));
            assert!(script.contains(&format!("ip link del dev {tap}")));
        }
        assert!(script.ends_with("rm -f /run/hegn/network.json\n"));
    }

    #[test]
    fn reload_script_replaces_only_the_rules() {
        let script = reload_script(&[11434]).unwrap();
        assert!(script.contains("delete table inet hegn"), "{script}");
        assert!(script.contains("elements = { 11434 }"), "{script}");
        assert!(script.contains("route_localnet=1"), "{script}");
        assert!(script.contains("tcp dport { 80, 443 } accept"), "{script}");
        // The TAPs and the host-firewall exemptions must survive a reload.
        for untouched in [
            "ip tuntap",
            "ip link del",
            "ufw",
            "firewall-cmd",
            "iptables",
            "network.json",
        ] {
            assert!(!script.contains(untouched), "{untouched} in:\n{script}");
        }

        let plain = reload_script(&[]).unwrap();
        assert!(plain.contains("route_localnet=0"), "{plain}");
        assert!(!plain.contains("dnat"), "{plain}");
    }

    #[test]
    fn reload_script_rejects_privileged_ports() {
        assert!(reload_script(&[22]).is_err());
        assert!(reload_script(&[0]).is_err());
    }

    #[test]
    fn setup_and_teardown_scripts_are_valid_shell() {
        for script in [
            setup_script("alice", &[]).unwrap(),
            setup_script("alice", &[11434]).unwrap(),
            reload_script(&[]).unwrap(),
            reload_script(&[11434]).unwrap(),
            teardown_script(),
        ] {
            let parsed = Command::new("sh")
                .args(["-n", "-c", &script])
                .status()
                .expect("sh must be available");
            assert!(parsed.success(), "shell syntax error:\n{script}");
        }
    }

    #[test]
    fn rejects_unsafe_tap_owners() {
        for bad in ["root; reboot", "$(id)", "-rf", "a/b", ""] {
            assert!(setup_script(bad, &[]).is_err(), "{bad:?} must be rejected");
        }
        assert!(safe_user("_alice-1"));
    }

    #[test]
    fn privileged_setup_echo_is_shell_quoted() {
        let args = vec![
            OsString::from("--"),
            OsString::from("/opt/hegn tools/hegn"),
            OsString::from("network"),
            OsString::from("setup"),
            OsString::from("--user"),
            OsString::from("demo user"),
        ];
        assert_eq!(
            render_command("sudo", &args),
            "sudo -- '/opt/hegn tools/hegn' network setup --user 'demo user'"
        );
        assert_eq!(
            render_command("pkexec", &args[1..]),
            "pkexec '/opt/hegn tools/hegn' network setup --user 'demo user'"
        );
    }

    #[test]
    fn shell_quoting_neutralizes_injection_metacharacters() {
        for (raw, quoted) in [
            ("a b", "'a b'"),
            ("it's", r"'it'\''s'"),
            ("$(id)", "'$(id)'"),
            ("`id`", "'`id`'"),
            ("a;b", "'a;b'"),
            ("a&&b", "'a&&b'"),
            ("a||b", "'a||b'"),
            ("a|b", "'a|b'"),
            ("a>b", "'a>b'"),
            ("a<b", "'a<b'"),
            ("a*b", "'a*b'"),
            ("a\nb", "'a\nb'"),
            ("$HOME", "'$HOME'"),
            ("~root", "'~root'"),
            ("a\\b", "'a\\b'"),
            // A leading dash is not a shell metacharacter; quoting is not
            // required for it to stay a single literal argument.
            ("--force", "--force"),
            ("", "''"),
            ("safe-._@%+=:,/", "safe-._@%+=:,/"),
        ] {
            assert_eq!(
                shell_quote_os(OsStr::new(raw)),
                quoted,
                "unexpected quoting for {raw:?}"
            );
        }
    }

    #[test]
    fn quoted_values_survive_a_roundtrip_through_the_shell() {
        // Execute only `printf` in a throwaway shell; no host state is touched.
        for raw in [
            "a b", "it's", "$(id)", "`id`", "a;b", "a&&b", "a|b", "a>b", "a*b", "a\nb", "--force",
            "", "100%", "$HOME", "~root", "a\\b",
        ] {
            let script = format!("printf %s {}", shell_quote_os(OsStr::new(raw)));
            let output = Command::new("sh")
                .args(["-c", &script])
                .output()
                .expect("sh must be available");
            assert!(output.status.success(), "{raw:?} failed to parse: {script}");
            assert_eq!(
                String::from_utf8_lossy(&output.stdout),
                raw,
                "{raw:?} was not passed through as a single literal word"
            );
        }
    }

    #[test]
    fn render_command_quotes_only_what_needs_it() {
        assert_eq!(render_command("sudo", &[]), "sudo");
        assert_eq!(
            render_command("sudo", &[OsString::from("alice")]),
            "sudo alice"
        );
        assert_eq!(
            render_command("sudo", &[OsString::from("a b"), OsString::from("it's")]),
            r"sudo 'a b' 'it'\''s'"
        );
        assert_eq!(
            render_command("/opt/hegn tools/hegn", &[OsString::from("--user")]),
            "'/opt/hegn tools/hegn' --user"
        );
    }

    #[test]
    fn setup_script_embeds_only_the_validated_user_name() {
        let user = "_alice-1";
        let script = setup_script(user, &[]).unwrap();
        // One `id -u` lookup and the owner on every `ip tuntap add` line for
        // both TAP families (ownership checks compare numeric `$uid` in sysfs).
        assert_eq!(
            script.matches(user).count(),
            1 + (TAP_POOL + CONTROL_TAP_POOL) as usize,
            "the user name belongs only on the validated ownership lines"
        );
        for index in 0..TAP_POOL {
            assert!(script.contains(&format!(
                "ip tuntap add dev {} mode tap user {user}",
                tap_name(index)
            )));
            // Tap ownership must not be granted to root implicitly.
            assert!(!script.contains(&format!(
                "ip tuntap add dev {} mode tap user root",
                tap_name(index)
            )));
        }
        for index in 0..CONTROL_TAP_POOL {
            assert!(script.contains(&format!(
                "ip tuntap add dev {} mode tap user {user}",
                control_tap_name(index)
            )));
            assert!(!script.contains(&format!(
                "ip tuntap add dev {} mode tap user root",
                control_tap_name(index)
            )));
        }
    }

    #[test]
    fn endpoint_ports_are_sorted_deduplicated_and_only_safe_ports_are_accepted() {
        let script = setup_script("alice", &[11434, 1234, 11434]).unwrap();
        assert!(
            script.contains("elements = { 1234, 11434 }"),
            "endpoint ports must be sorted and deduplicated:\n{script}"
        );
        assert_eq!(
            script.matches("route_localnet=1").count(),
            TAP_POOL as usize,
            "route_localnet must be enabled for every TAP"
        );
        for index in 0..TAP_POOL {
            assert!(script.contains(&format!(
                "net.ipv4.conf.{}.route_localnet=1",
                tap_name(index)
            )));
        }
        assert!(
            !script.contains("net.ipv4.route_localnet"),
            "route_localnet must never be enabled globally"
        );

        for port in [0u16, 1, 22, 53, 443, 1023] {
            assert!(
                setup_script("alice", &[port]).is_err(),
                "privileged endpoint port {port} must be rejected"
            );
        }
        assert!(setup_script("alice", &[1024]).is_ok());
    }

    #[test]
    fn setup_script_replaces_the_guard_in_one_atomic_nft_transaction() {
        let script = setup_script("alice", &[]).unwrap();
        assert!(script.starts_with("set -eu\n"), "{script}");
        assert!(script.contains("sysctl -q -w net.ipv4.ip_forward=1"));
        let heredoc = script.find("nft -f - <<'HEGN_NFT'").unwrap();
        let body = &script[heredoc..];
        let add = body.find("add table inet hegn\n").unwrap();
        let delete = body.find("delete table inet hegn\n").unwrap();
        let table = body.find("table inet hegn {\n").unwrap();
        assert!(
            add < delete && delete < table,
            "add+delete+recreate must be one idempotent batch:\n{script}"
        );
        assert_eq!(script.matches("HEGN_NFT").count(), 2);
        assert_eq!(script.matches("nft -f -").count(), 1);
        // No separate transaction may clear the table first: that window is
        // the fail-open state this batch prevents.
        assert!(
            !script.contains("nft delete table inet hegn 2>/dev/null || true"),
            "{script}"
        );
    }

    #[test]
    fn reload_script_replaces_the_guard_in_one_atomic_nft_transaction() {
        let script = reload_script(&[]).unwrap();
        let heredoc = script.find("nft -f - <<'HEGN_NFT'").unwrap();
        let body = &script[heredoc..];
        let add = body.find("add table inet hegn\n").unwrap();
        let delete = body.find("delete table inet hegn\n").unwrap();
        let table = body.find("table inet hegn {\n").unwrap();
        assert!(add < delete && delete < table, "{script}");
        assert_eq!(script.matches("nft -f -").count(), 1);
        assert!(!script.contains("nft delete table inet hegn 2>/dev/null || true"));
    }

    #[test]
    fn every_privileged_script_pins_a_safe_path() {
        for script in [
            setup_script("alice", &[]).unwrap(),
            reload_script(&[]).unwrap(),
            teardown_script(),
        ] {
            assert!(
                script.contains("PATH=/usr/sbin:/usr/bin:/sbin:/bin\nexport PATH\n"),
                "missing fixed PATH:\n{script}"
            );
        }
    }

    #[test]
    fn setup_reconciles_tap_ownership_before_reusing_a_device() {
        let script = setup_script("alice", &[]).unwrap();
        assert!(script.contains("uid=$(id -u alice)\n"), "{script}");
        assert!(
            !script.contains("ip tuntap show"),
            "`ip tuntap show` ignores `dev <name>` and must not be used:\n{script}"
        );
        for index in 0..TAP_POOL {
            let tap = tap_name(index);
            assert!(
                script.contains(&format!("/sys/class/net/{tap}/tun_flags")),
                "missing tun_flags probe for {tap}:\n{script}"
            );
            assert!(
                script.contains(&format!("/sys/class/net/{tap}/owner")),
                "missing sysfs owner probe for {tap}:\n{script}"
            );
            assert!(
                script.contains(&format!("ip link del dev {tap}\n")),
                "a foreign owner must replace {tap}:\n{script}"
            );
        }
        for index in 0..CONTROL_TAP_POOL {
            let tap = control_tap_name(index);
            assert!(
                script.contains(&format!("/sys/class/net/{tap}/tun_flags")),
                "missing tun_flags probe for {tap}:\n{script}"
            );
            assert!(
                script.contains(&format!("/sys/class/net/{tap}/owner")),
                "missing sysfs owner probe for {tap}:\n{script}"
            );
            assert!(
                script.contains(&format!("ip link del dev {tap}\n")),
                "a foreign owner must replace {tap}:\n{script}"
            );
        }
    }

    #[test]
    fn teardown_script_only_deletes_known_paths_and_never_fails() {
        let script = teardown_script();
        assert_eq!(
            script.matches("rm -f /run/hegn/network.json").count(),
            1,
            "{script}"
        );
        assert!(
            script.ends_with("rm -f /run/hegn/network.json\n"),
            "{script}"
        );
        assert!(!script.contains("rm -r"), "{script}");
        assert!(!script.contains("rm -rf"), "{script}");
        assert!(!script.contains('*'), "no wildcards in teardown:\n{script}");
        assert_eq!(
            script.matches("network.json").count(),
            1,
            "the marker must be the only JSON path in teardown:\n{script}"
        );
        assert_eq!(
            script.matches("ip link del dev hegn").count(),
            (TAP_POOL + CONTROL_TAP_POOL) as usize
        );
        for line in script
            .lines()
            .filter(|line| line.starts_with("ip link del dev hegn"))
        {
            assert!(line.ends_with("2>/dev/null || true"), "{line}");
        }
        assert!(
            script.find("nft delete table inet hegn").unwrap()
                < script.find("ip link del dev hegn0").unwrap(),
            "remove the rules before the devices:\n{script}"
        );
    }

    #[test]
    fn scripts_with_unusual_but_valid_users_are_valid_shell() {
        for user in ["_alice-1.2", "A", "a_b-c.d"] {
            for script in [
                setup_script(user, &[]).unwrap(),
                setup_script(user, &[11434]).unwrap(),
                teardown_script(),
            ] {
                let parsed = Command::new("sh")
                    .args(["-n", "-c", &script])
                    .status()
                    .expect("sh must be available");
                assert!(parsed.success(), "shell syntax error for {user:?}");
            }
        }
    }

    #[test]
    fn run_script_surfaces_stderr_on_failure() {
        assert!(run_script("true").is_ok());
        let err = run_script("echo boom >&2; exit 7").unwrap_err();
        let message = format!("{err:#}");
        assert!(message.contains("network script failed"), "{message}");
        assert!(message.contains("boom"), "{message}");
    }
}
