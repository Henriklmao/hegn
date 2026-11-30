//! `hegn network` handlers for the host-enforced guest network guard.

use anyhow::{Context, Result};

use crate::config::Config;

use crate::cli::args::NetworkCommands;

fn boot_service_json(service: crate::network::BootService) -> serde_json::Value {
    serde_json::json!({
        "installed": service.installed,
        "enabled": service.enabled,
        "label": service.label(),
        "survives_reboot": service.survives_reboot(),
    })
}

pub(crate) fn network_command(command: NetworkCommands, config: Config, json: bool) -> Result<i32> {
    match command {
        NetworkCommands::Status => {
            let marker = crate::network::ready_marker();
            let taps = crate::network::status(&config);
            let boot_service = crate::network::boot_service();
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&serde_json::json!({
                        "ready": marker.is_some(),
                        "marker": marker,
                        "mode": config.network.label(),
                        "endpoints": config.endpoint_ports(),
                        "endpoints_applied": marker.as_ref().map(|marker| marker.endpoints.clone()),
                        "taps": taps,
                        "boot_service": boot_service_json(boot_service),
                    }))?
                );
            } else {
                match &marker {
                    Some(marker) => println!(
                        "guard: ready (subnet {}, {} TAPs, host firewall {}, applied {})",
                        marker.subnet,
                        marker.pool,
                        marker.host_firewall.label(),
                        marker.applied_at
                    ),
                    None => println!(
                        "guard: not configured; run `sudo hegn network setup --user $USER --persist`"
                    ),
                }
                println!("boot service: {}", boot_service.label());
                if marker.is_some() && !boot_service.survives_reboot() {
                    println!(
                        "note: the guard is not reapplied on boot; run `sudo hegn network setup \
                         --user $USER --persist`"
                    );
                }
                println!("mode: {}", config.network.label());
                let ports = config.endpoint_ports();
                if ports.is_empty() {
                    println!("endpoints: none");
                } else {
                    println!(
                        "endpoints: {}",
                        config
                            .local_endpoints
                            .iter()
                            .map(|endpoint| format!(
                                "{}=127.0.0.1:{}",
                                endpoint.name, endpoint.port
                            ))
                            .collect::<Vec<_>>()
                            .join(", ")
                    );
                }
                if marker
                    .as_ref()
                    .is_some_and(|marker| marker.endpoints != ports)
                {
                    println!("note: endpoints changed; re-run `sudo hegn network setup`");
                }
                for tap in taps {
                    let owner = tap.owner.as_deref().unwrap_or("-");
                    println!(
                        "  {:<8} {:<15} {} owner={owner}",
                        tap.tap,
                        tap.host_ip,
                        if tap.exists { "up" } else { "missing" }
                    );
                }
            }
            Ok(0)
        }
        NetworkCommands::Setup {
            user,
            dry_run,
            persist,
            explicit_endpoints,
            endpoints: cli_endpoints,
        } => {
            let user = user
                .or_else(|| std::env::var("SUDO_USER").ok())
                .or_else(|| std::env::var("USER").ok())
                .context("could not determine the TAP owner; pass --user NAME")?;
            let endpoints = if explicit_endpoints {
                cli_endpoints
            } else {
                config.endpoint_ports()
            };
            if dry_run {
                if persist {
                    println!("# then install and enable hegn-network.service");
                }
                println!("{}", crate::network::setup_script(&user, &endpoints)?);
                return Ok(0);
            }
            crate::network::setup(&user, &endpoints)?;
            if persist {
                crate::network::install_boot_service(&user, &endpoints).context(
                    "the network guard is active, but the boot service could not be installed",
                )?;
            }
            if json {
                println!(
                    "{}",
                    serde_json::json!({
                        "ready": true,
                        "user": user,
                        "persist": persist,
                        "boot_service": boot_service_json(crate::network::boot_service()),
                    })
                );
            } else {
                println!(
                    "guarded network is active; TAPs are owned by '{user}'. Start a VM with \
                     `hegn vm start <name>`."
                );
                if persist {
                    println!("boot service installed; the guard is reapplied on every boot.");
                }
            }
            Ok(0)
        }
        NetworkCommands::Reload { dry_run } => {
            let endpoints = config.endpoint_ports();
            if dry_run {
                println!("{}", crate::network::reload_script(&endpoints)?);
                return Ok(0);
            }
            crate::network::reload(&endpoints)?;
            if json {
                println!(
                    "{}",
                    serde_json::json!({"ready": true, "endpoints": endpoints})
                );
            } else {
                println!(
                    "network guard reloaded with {} endpoint(s); the TAP pool was left untouched.",
                    endpoints.len()
                );
            }
            Ok(0)
        }
        NetworkCommands::Teardown => {
            crate::network::teardown()?;
            if json {
                println!(
                    "{}",
                    serde_json::json!({
                        "ready": false,
                        "boot_service": boot_service_json(crate::network::boot_service()),
                    })
                );
            } else {
                println!("guarded network and boot service removed.");
            }
            Ok(0)
        }
    }
}
