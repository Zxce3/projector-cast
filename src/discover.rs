//! Find AirPlay receivers on the local network with mDNS.

use anyhow::Result;
use mdns_sd::{ServiceDaemon, ServiceEvent};
use serde::Serialize;
use std::collections::BTreeMap;
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Serialize)]
pub struct Device {
    pub name: String,
    pub host: String,
    pub model: String,
}

pub async fn discover(wait: Duration) -> Result<Vec<Device>> {
    tokio::task::spawn_blocking(move || discover_blocking(wait)).await?
}

fn discover_blocking(wait: Duration) -> Result<Vec<Device>> {
    let daemon = ServiceDaemon::new()?;
    let rx = daemon.browse("_airplay._tcp.local.")?;
    let deadline = Instant::now() + wait;
    let mut found: BTreeMap<String, Device> = BTreeMap::new();
    while let Some(left) = deadline.checked_duration_since(Instant::now()) {
        match rx.recv_timeout(left.min(Duration::from_millis(500))) {
            Ok(ServiceEvent::ServiceResolved(info)) => {
                let ip = info.get_addresses_v4().into_iter().next().map(|a| a.to_string());
                if let Some(host) = ip {
                    let fullname = info.get_fullname().to_string();
                    let name = fullname.split("._airplay").next().unwrap_or(&fullname).to_string();
                    let model = info.get_property_val_str("model").unwrap_or("").to_string();
                    found.insert(host.clone(), Device { name, host, model });
                }
            }
            Ok(_) => {}
            Err(_) => {}
        }
    }
    let _ = daemon.shutdown();
    Ok(found.into_values().collect())
}

/// Resolve a user-supplied device spec (IP address or part of a name).
pub async fn resolve(spec: Option<&str>) -> Result<Device> {
    if let Some(s) = spec
        && s.parse::<std::net::Ipv4Addr>().is_ok()
    {
        return Ok(Device {
            name: s.to_string(),
            host: s.to_string(),
            model: String::new(),
        });
    }
    let devs = discover(Duration::from_secs(4)).await?;
    match spec {
        Some(s) => {
            let s = s.to_lowercase();
            devs.into_iter()
                .find(|d| d.name.to_lowercase().contains(&s))
                .ok_or_else(|| anyhow::anyhow!("no receiver matching '{s}' found on the network"))
        }
        None => match devs.len() {
            0 => anyhow::bail!("no AirPlay receiver found; use --device <ip>"),
            1 => Ok(devs.into_iter().next().unwrap()),
            _ => anyhow::bail!(
                "several receivers found, pick one with --device: {}",
                devs.iter()
                    .map(|d| format!("{} ({})", d.name, d.host))
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        },
    }
}
