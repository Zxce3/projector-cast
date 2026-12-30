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

/// Find the receiver called `name` when it no longer answers at `old_host`. The name must match
/// exactly and be unique, so playback never jumps to somebody else's receiver.
pub fn moved(devs: Vec<Device>, name: &str, old_host: &str) -> Option<Device> {
    let mut same = devs.into_iter().filter(|d| d.name == name);
    let d = same.next()?;
    (same.next().is_none() && d.host != old_host).then_some(d)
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

#[cfg(test)]
mod tests {
    use super::*;

    fn dev(name: &str, host: &str) -> Device {
        Device {
            name: name.into(),
            host: host.into(),
            model: String::new(),
        }
    }

    #[test]
    fn finds_a_receiver_that_changed_address() {
        let devs = vec![dev("TV", "192.168.0.7"), dev("Gimbal 5-3432", "192.168.0.104")];
        let d = moved(devs, "Gimbal 5-3432", "192.168.0.102").unwrap();
        assert_eq!(d.host, "192.168.0.104");
    }

    #[test]
    fn never_switches_to_a_different_receiver() {
        let devs = vec![dev("Gimbal 5-34321", "192.168.0.7"), dev("TV", "192.168.0.8")];
        assert!(moved(devs, "Gimbal 5-3432", "192.168.0.102").is_none());
    }

    #[test]
    fn unchanged_or_ambiguous_receivers_have_not_moved() {
        let same = vec![dev("TV", "192.168.0.7")];
        assert!(moved(same, "TV", "192.168.0.7").is_none());
        let two = vec![dev("TV", "192.168.0.8"), dev("TV", "192.168.0.9")];
        assert!(moved(two, "TV", "192.168.0.7").is_none());
        let old_still_there = vec![dev("TV", "192.168.0.7"), dev("TV", "192.168.0.9")];
        assert!(moved(old_still_there, "TV", "192.168.0.7").is_none());
    }
}
