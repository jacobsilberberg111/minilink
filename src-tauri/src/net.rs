use anyhow::{bail, Result};
use mdns_sd::{ServiceDaemon, ServiceEvent};
use serde::Serialize;
use std::collections::BTreeMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::time::{Duration, Instant};
use tokio::net::{lookup_host, TcpStream, UdpSocket};

/// Resolves the configured host, falling back to the last known IP if the
/// name (usually `something.local`) can't be looked up right now.
pub async fn resolve(host: &str, port: u16, fallback: Option<&str>) -> Option<SocketAddr> {
    let host = host.trim();
    if let Ok(ip) = host.parse::<IpAddr>() {
        return Some(SocketAddr::new(ip, port));
    }
    let lookup = tokio::time::timeout(Duration::from_secs(4), lookup_host((host, port))).await;
    if let Ok(Ok(addrs)) = lookup {
        let addrs: Vec<SocketAddr> = addrs.collect();
        if let Some(v4) = addrs.iter().find(|a| a.is_ipv4()) {
            return Some(*v4);
        }
        if let Some(any) = addrs.first() {
            return Some(*any);
        }
    }
    fallback.and_then(|ip| ip.parse::<IpAddr>().ok()).map(|ip| SocketAddr::new(ip, port))
}

pub async fn port_open(ip: IpAddr, port: u16) -> bool {
    matches!(
        tokio::time::timeout(Duration::from_millis(2500), TcpStream::connect((ip, port))).await,
        Ok(Ok(_))
    )
}

fn parse_mac(mac: &str) -> Option<[u8; 6]> {
    let parts: Vec<u8> = mac
        .split([':', '-'])
        .filter_map(|p| u8::from_str_radix(p, 16).ok())
        .collect();
    (parts.len() == 6).then(|| [parts[0], parts[1], parts[2], parts[3], parts[4], parts[5]])
}

/// Sends a Wake-on-LAN magic packet for each MAC address, to the global and
/// subnet broadcast addresses on the usual WoL ports.
pub async fn wake(macs: &[String], last_ip: Option<&str>) -> Result<usize> {
    let socket = UdpSocket::bind("0.0.0.0:0").await?;
    socket.set_broadcast(true)?;
    let mut targets: Vec<SocketAddr> = vec![
        (Ipv4Addr::BROADCAST, 9).into(),
        (Ipv4Addr::BROADCAST, 7).into(),
    ];
    if let Some(Ok(IpAddr::V4(ip))) = last_ip.map(|s| s.parse::<IpAddr>()) {
        let o = ip.octets();
        targets.push((Ipv4Addr::new(o[0], o[1], o[2], 255), 9).into());
        // Unicast too: works when the Mac is asleep but its ARP entry is still cached.
        targets.push((ip, 9).into());
    }
    let mut sent = 0;
    for mac in macs.iter().filter_map(|m| parse_mac(m)) {
        let mut packet = vec![0xFFu8; 6];
        for _ in 0..16 {
            packet.extend_from_slice(&mac);
        }
        for t in &targets {
            if socket.send_to(&packet, t).await.is_ok() {
                sent += 1;
            }
        }
    }
    if sent == 0 {
        bail!("No Wake-on-LAN address known yet. Connect once while the Mac is awake so MiniLink can learn it.");
    }
    Ok(sent)
}

#[derive(Debug, Clone, Serialize, Default)]
pub struct Device {
    pub name: String,
    pub host: String,
    pub ip: Option<String>,
    pub model: Option<String>,
    pub ssh: bool,
    pub screen_sharing: bool,
    pub is_mac: bool,
}

const SERVICES: &[&str] = &[
    "_ssh._tcp.local.",
    "_rfb._tcp.local.",
    "_device-info._tcp.local.",
    "_airplay._tcp.local.",
    "_companion-link._tcp.local.",
    "_smb._tcp.local.",
];

/// Looks for Macs on the local network over Bonjour for a few seconds.
pub fn discover(duration: Duration) -> Result<Vec<Device>> {
    let daemon = ServiceDaemon::new()?;
    let receivers: Vec<_> = SERVICES.iter().filter_map(|s| daemon.browse(s).ok().map(|r| (*s, r))).collect();
    let mut found: BTreeMap<String, Device> = BTreeMap::new();
    let deadline = Instant::now() + duration;

    while Instant::now() < deadline {
        let mut idle = true;
        for (service, rx) in &receivers {
            while let Ok(event) = rx.try_recv() {
                idle = false;
                let ServiceEvent::ServiceResolved(info) = event else { continue };
                let host = info.get_hostname().trim_end_matches('.').to_string();
                if host.is_empty() {
                    continue;
                }
                let entry = found.entry(host.to_lowercase()).or_insert_with(|| Device {
                    host: host.clone(),
                    ..Default::default()
                });
                let instance = info
                    .get_fullname()
                    .strip_suffix(&format!(".{service}"))
                    .unwrap_or(info.get_fullname())
                    .to_string();
                // AirPlay instance names are often "AA:BB:..@Name"; keep the friendly part.
                let instance = instance.rsplit('@').next().unwrap_or(&instance).replace("\\032", " ");
                if entry.name.is_empty() || *service == "_device-info._tcp.local." || *service == "_ssh._tcp.local." {
                    entry.name = instance;
                }
                if entry.ip.is_none() {
                    entry.ip = info.get_addresses_v4().iter().next().map(|ip| ip.to_string());
                }
                if let Some(model) = info.get_property_val_str("model") {
                    entry.model = Some(model.to_string());
                    if model.starts_with("Mac") || model.starts_with("iMac") {
                        entry.is_mac = true;
                    }
                }
                match *service {
                    "_ssh._tcp.local." => entry.ssh = true,
                    "_rfb._tcp.local." => {
                        entry.screen_sharing = true;
                        entry.is_mac = true;
                    }
                    _ => {}
                }
            }
        }
        if idle {
            std::thread::sleep(Duration::from_millis(100));
        }
    }
    let _ = daemon.shutdown();

    // Show Macs only; fall back to other SSH hosts when no Mac answered (e.g. a hackintosh or VM).
    let (macs, others): (Vec<Device>, Vec<Device>) = found.into_values().partition(|d| d.is_mac);
    let mut list = if macs.is_empty() {
        others.into_iter().filter(|d| d.ssh && !d.host.contains(':')).take(4).collect()
    } else {
        macs
    };
    for d in &mut list {
        if d.name.is_empty() {
            d.name = d.host.trim_end_matches(".local").to_string();
        }
    }
    list.sort_by_key(|d| (!d.model.as_deref().unwrap_or("").starts_with("Macmini"), !d.is_mac, d.name.clone()));
    Ok(list)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mac_parsing() {
        assert_eq!(parse_mac("aa:bb:cc:dd:ee:ff"), Some([0xaa, 0xbb, 0xcc, 0xdd, 0xee, 0xff]));
        assert_eq!(parse_mac("AA-BB-CC-DD-EE-01"), Some([0xaa, 0xbb, 0xcc, 0xdd, 0xee, 0x01]));
        assert_eq!(parse_mac("nope"), None);
    }
}

#[cfg(test)]
mod live {
    use mdns_sd::{ServiceDaemon, ServiceEvent};
    use std::time::{Duration, Instant};

    /// `cargo test --lib live -- --ignored --nocapture` dumps every Bonjour service seen.
    #[test]
    #[ignore]
    fn dump_bonjour() {
        let d = ServiceDaemon::new().unwrap();
        let rxs: Vec<_> = super::SERVICES.iter().map(|s| (*s, d.browse(s).unwrap())).collect();
        let end = Instant::now() + Duration::from_secs(5);
        while Instant::now() < end {
            for (s, rx) in &rxs {
                while let Ok(ServiceEvent::ServiceResolved(i)) = rx.try_recv() {
                    let props: Vec<String> = i.get_properties().iter().map(|p| format!("{}={}", p.key(), p.val_str())).collect();
                    println!("{s} | {} | {} | {:?} | {}", i.get_fullname(), i.get_hostname(), i.get_addresses_v4(), props.join(" "));
                }
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }
}
