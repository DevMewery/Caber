use std::net::{IpAddr, Ipv4Addr, SocketAddr, ToSocketAddrs, UdpSocket};
use std::time::Duration;

use anyhow::{Context, Result, bail, ensure};
use igd_next::{
    Gateway, GetGenericPortMappingEntryError, PortMappingEntry, PortMappingProtocol::UDP,
    SearchOptions, search_gateway,
};

const DESCRIPTION: &str = "SorceryVoice";
const COOKIE: u32 = 0x2112_a442;
const TIMEOUT: Duration = Duration::from_secs(2);

#[derive(Clone, Default)]
pub struct Network {
    pub lan: Option<Ipv4Addr>,
    pub wan: Option<Ipv4Addr>,
    pub mapped: bool,
    pub notes: Vec<String>,
}

impl Network {
    pub fn address(&self, port: u16) -> Option<String> {
        self.wan
            .filter(public)
            .or(self.lan)
            .map(|ip| format!("{ip}:{port}"))
    }
}

fn public(ip: &Ipv4Addr) -> bool {
    !ip.is_private()
        && !ip.is_loopback()
        && !ip.is_link_local()
        && !ip.is_documentation()
        && !matches!(
            ip.octets(),
            [0 | 224..=255, ..]
                | [100, 64..=127, ..]
                | [192, 0, 0, 0..=8 | 11..=255]
                | [192, 88, 99, _]
                | [198, 18..=19, ..]
        )
}

// UDP connect selects the outgoing interface without sending a datagram.
fn route_to(peer: SocketAddr) -> Result<Ipv4Addr> {
    let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0))?;
    socket.connect(peer)?;
    match socket.local_addr()?.ip() {
        IpAddr::V4(ip) if !ip.is_unspecified() && !ip.is_loopback() => Ok(ip),
        _ => bail!("No usable IPv4 route to {peer}"),
    }
}

fn gateway() -> Result<Gateway> {
    Ok(search_gateway(SearchOptions {
        timeout: Some(TIMEOUT),
        single_search_timeout: Some(Duration::from_millis(750)),
        ..Default::default()
    })?)
}

pub fn discover(port: u16, map: bool) -> Network {
    let mut net = Network::default();
    match route_to(([1, 1, 1, 1], 53).into()) {
        Ok(ip) => net.lan = Some(ip),
        Err(e) => net.notes.push(format!("LAN: {e}")),
    }
    match gateway() {
        Ok(gw) => {
            match gw.get_external_ip() {
                Ok(IpAddr::V4(ip)) if public(&ip) => net.wan = Some(ip),
                Ok(ip) => net.notes.push(format!(
                    "IGD: {ip} is not a public IPv4 address; port forwarding may be insufficient"
                )),
                Err(e) => net.notes.push(format!("IGD WAN: {e}")),
            }
            // A VPN may own the default route but not the route to the router.
            match route_to(gw.addr) {
                Ok(lan) => {
                    net.lan = Some(lan);
                    if map {
                        match map_port(&gw, lan, port) {
                            Ok(()) => net.mapped = true,
                            Err(e) => net.notes.push(format!("UPnP UDP {port}: {e:#}")),
                        }
                    }
                }
                Err(e) => net.notes.push(format!("IGD LAN: {e}")),
            }
        }
        Err(e) => net.notes.push(format!("IGD: {e}")),
    }
    if net.wan.is_none() {
        match stun() {
            Ok(ip) => net.wan = Some(ip),
            Err(e) => net.notes.push(format!("STUN: {e:#}")),
        }
    }
    net
}

fn owned(entry: &PortMappingEntry, lan: Ipv4Addr, port: u16) -> bool {
    entry.protocol == UDP
        && entry.external_port == port
        && entry.remote_host.is_empty()
        && entry.internal_port == port
        && entry.internal_client.parse::<Ipv4Addr>() == Ok(lan)
        && entry.port_mapping_description == DESCRIPTION
}

// Only IGD error 713 confirms the end of the table. Never treat a failed
// lookup or an endlessly repeating router response as a free port.
fn mapping(gw: &Gateway, lan: Ipv4Addr, port: u16) -> Result<Option<PortMappingEntry>> {
    ensure!(port != 0, "Invalid UDP port");
    for index in 0..1024 {
        match gw.get_generic_port_mapping_entry(index) {
            Ok(entry) if entry.protocol == UDP && entry.external_port == port => {
                ensure!(
                    owned(&entry, lan, port),
                    "UDP {port} belongs to another mapping"
                );
                return Ok(Some(entry));
            }
            Ok(_) => continue,
            Err(GetGenericPortMappingEntryError::SpecifiedArrayIndexInvalid) => return Ok(None),
            Err(e) => return Err(e).context("Cannot verify UPnP mappings"),
        }
    }
    bail!("UPnP mapping table exceeds scan limit")
}

fn map_port(gw: &Gateway, lan: Ipv4Addr, port: u16) -> Result<()> {
    if let Some(entry) = mapping(gw, lan, port)? {
        ensure!(entry.enabled, "Existing mapping is disabled");
    } else {
        gw.add_port(UDP, port, (lan, port).into(), 0, DESCRIPTION)?;
    }
    Ok(())
}

pub fn unmap(port: u16) -> Result<()> {
    let gw = gateway()?;
    if mapping(&gw, route_to(gw.addr)?, port)?.is_some() {
        gw.remove_port(UDP, port)?;
    }
    Ok(())
}

fn stun() -> Result<Ipv4Addr> {
    // The system resolver has no portable per-call timeout.
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::Builder::new().spawn(move || {
        let result = ("stun.cloudflare.com", 3478)
            .to_socket_addrs()
            .map(|mut addresses| addresses.find(SocketAddr::is_ipv4));
        let _ = tx.send(result);
    })?;
    let peer = rx.recv_timeout(TIMEOUT)??.context("No IPv4 STUN server")?;
    let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0))?;
    socket.connect(peer)?;
    socket.set_read_timeout(Some(TIMEOUT))?;
    socket.set_write_timeout(Some(TIMEOUT))?;
    let mut request = [0u8; 20];
    request[1] = 1; // Binding Request, no attributes
    request[4..8].copy_from_slice(&COOKIE.to_be_bytes());
    rand_core::RngCore::try_fill_bytes(&mut rand_core::OsRng, &mut request[8..])
        .map_err(|_| anyhow::anyhow!("Cannot generate STUN transaction ID"))?;
    socket.send(&request)?;
    let mut response = [0u8; 2048];
    let size = socket.recv(&mut response)?;
    binding_address(&response[..size], &request)
        .filter(public)
        .context("No public IPv4 address in STUN response")
}

fn binding_address(packet: &[u8], request: &[u8; 20]) -> Option<Ipv4Addr> {
    let header = packet.get(..20)?;
    let mut attrs = &packet[20..];
    if header[..2] != [1, 1]
        || header[4..] != request[4..]
        || usize::from(u16::from_be_bytes([header[2], header[3]])) != attrs.len()
    {
        return None;
    }
    let mut mapped = None;
    let mut xor_mapped = None;
    while !attrs.is_empty() {
        let h = attrs.get(..4)?;
        let kind = u16::from_be_bytes([h[0], h[1]]);
        let len = usize::from(u16::from_be_bytes([h[2], h[3]]));
        let value = attrs.get(4..4 + len)?;
        attrs = attrs.get(4 + len.next_multiple_of(4)..)?;
        if matches!(kind, 0x0001 | 0x0020) && len == 8 && value[1] == 1 {
            let raw = u32::from_be_bytes(value[4..].try_into().ok()?);
            if kind == 0x0020 {
                xor_mapped = Some(Ipv4Addr::from(raw ^ COOKIE));
            } else {
                mapped = Some(Ipv4Addr::from(raw));
            }
        }
    }
    xor_mapped.or(mapped)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prefers_public_wan_but_rejects_special_ranges() {
        let mut net = Network::default();
        assert_eq!(net.address(42), None);
        net.lan = Some(Ipv4Addr::new(192, 168, 1, 2));
        for ip in [
            "100.64.0.1",
            "10.1.2.3",
            "203.0.113.1",
            "224.1.1.1",
            "198.19.0.1",
        ] {
            net.wan = Some(ip.parse().unwrap());
            assert_eq!(net.address(42).as_deref(), Some("192.168.1.2:42"));
        }
        net.wan = Some(Ipv4Addr::new(8, 8, 8, 8));
        assert_eq!(net.address(42).as_deref(), Some("8.8.8.8:42"));
    }

    #[test]
    fn ownership_requires_matching_endpoint_and_description() {
        let lan = Ipv4Addr::new(192, 168, 1, 2);
        let mut entry = PortMappingEntry {
            remote_host: String::new(),
            external_port: 42,
            protocol: UDP,
            internal_port: 42,
            internal_client: lan.to_string(),
            enabled: true,
            port_mapping_description: DESCRIPTION.into(),
            lease_duration: 0,
        };
        assert!(owned(&entry, lan, 42));
        assert!(!owned(&entry, Ipv4Addr::new(192, 168, 1, 3), 42));
        entry.internal_port = 43;
        assert!(!owned(&entry, lan, 42));
        entry.internal_port = 42;
        entry.port_mapping_description = "Other".into();
        assert!(!owned(&entry, lan, 42));
    }

    #[test]
    fn stun_checks_transaction_padding_lengths_and_xor_precedence() {
        let mut request = [0u8; 20];
        request[1] = 1;
        request[4..8].copy_from_slice(&COOKIE.to_be_bytes());
        let mut packet = request.to_vec();
        packet[0] = 1;
        packet[3] = 12;
        packet.extend([0, 1, 0, 8, 0, 1, 0, 42, 1, 2, 3, 4]);
        assert_eq!(
            binding_address(&packet, &request),
            Some(Ipv4Addr::new(1, 2, 3, 4))
        );
        packet[3] = 32;
        packet.extend([0x80, 0x22, 0, 1, b'x', 0, 0, 0]);
        packet.extend([0, 32, 0, 8, 0, 1, 0, 42, 0x29, 0x1a, 0xac, 0x4a]);
        assert_eq!(
            binding_address(&packet, &request),
            Some(Ipv4Addr::new(8, 8, 8, 8))
        );
        for end in 0..packet.len() {
            assert_eq!(binding_address(&packet[..end], &request), None);
        }
        packet[19] ^= 1;
        assert_eq!(binding_address(&packet, &request), None);
        packet[19] ^= 1;
        packet[43] = 255;
        assert_eq!(binding_address(&packet, &request), None);
    }
}
