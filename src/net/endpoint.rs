//! Peer endpoint parsing and validation.
//!
//! A peer is either an Arti v3 onion service or a clearnet TCP host. Onion
//! endpoints keep their strict 56-character base32 validation; clearnet
//! endpoints accept IPv4, bracketed IPv6 and ordinary DNS names without doing
//! any DNS lookup during parsing.

use std::net::{IpAddr, Ipv6Addr};

use anyhow::{Result, bail};

/// Network endpoint advertised in a signed peer record.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PeerEndpoint {
    Onion { onion: String, port: u16 },
    Clearnet { host: String, port: u16 },
}

impl PeerEndpoint {
    pub fn onion(onion: impl Into<String>, port: u16) -> Result<Self> {
        let onion = onion.into().trim().to_ascii_lowercase();
        if !is_valid_onion(&onion) {
            bail!("not a valid v3 .onion address");
        }
        if port == 0 {
            bail!("invalid port");
        }
        Ok(Self::Onion { onion, port })
    }

    pub fn clearnet(host: impl Into<String>, port: u16) -> Result<Self> {
        let host = host.into().trim().to_ascii_lowercase();
        if !is_valid_clearnet_host(&host) {
            bail!("invalid clearnet host");
        }
        if port == 0 {
            bail!("invalid port");
        }
        Ok(Self::Clearnet { host, port })
    }

    /// Parse a canonical endpoint string. IPv6 clearnet hosts must be bracketed,
    /// e.g. `[::1]:9401`.
    pub fn parse(endpoint: &str) -> Result<Self> {
        let endpoint = endpoint.trim();
        if let Some(rest) = endpoint.strip_prefix('[') {
            let (host, port) = rest
                .rsplit_once("]:")
                .ok_or_else(|| anyhow::anyhow!("IPv6 endpoint must be [host]:port"))?;
            let port = parse_port(port)?;
            if host.parse::<Ipv6Addr>().is_err() {
                bail!("invalid IPv6 address");
            }
            return Ok(Self::Clearnet {
                host: host.to_ascii_lowercase(),
                port,
            });
        }
        let (host, port) = endpoint
            .rsplit_once(':')
            .ok_or_else(|| anyhow::anyhow!("endpoint must be host:port"))?;
        let host = host.trim().to_ascii_lowercase();
        let port = parse_port(port)?;
        if host.contains(':') {
            bail!("IPv6 endpoint must be [host]:port");
        }
        if host.ends_with(".onion") {
            Self::onion(host, port)
        } else {
            Self::clearnet(host, port)
        }
    }

    pub fn host(&self) -> &str {
        match self {
            Self::Onion { onion, .. } => onion,
            Self::Clearnet { host, .. } => host,
        }
    }

    pub fn port(&self) -> u16 {
        match self {
            Self::Onion { port, .. } | Self::Clearnet { port, .. } => *port,
        }
    }

    pub fn endpoint(&self) -> String {
        format_endpoint(self.host(), self.port())
    }

    pub fn transport(&self) -> &'static str {
        match self {
            Self::Onion { .. } => "onion",
            Self::Clearnet { .. } => "clearnet",
        }
    }

    pub fn is_onion(&self) -> bool {
        matches!(self, Self::Onion { .. })
    }

    pub fn is_clearnet(&self) -> bool {
        matches!(self, Self::Clearnet { .. })
    }
}

pub fn format_endpoint(host: &str, port: u16) -> String {
    if host.contains(':') && !host.starts_with('[') {
        format!("[{host}]:{port}")
    } else {
        format!("{host}:{port}")
    }
}

fn parse_port(value: &str) -> Result<u16> {
    let port: u16 = value.trim().parse()?;
    if port == 0 {
        bail!("invalid port");
    }
    Ok(port)
}

fn is_valid_clearnet_host(host: &str) -> bool {
    if host.is_empty() || host.len() > 253 {
        return false;
    }
    // `.invalid` is reserved by RFC 2606 and is used by this node's
    // no-transport placeholder (`offline.invalid:1`). Such a record must never
    // be accepted into the public peer directory via a signed Version/Addr.
    if host == "invalid" || host.ends_with(".invalid") {
        return false;
    }
    if host.parse::<IpAddr>().is_ok() {
        return true;
    }
    if host.starts_with('.') || host.ends_with('.') || host.contains("..") {
        return false;
    }
    host.bytes().all(|byte| {
        byte.is_ascii_lowercase()
            || byte.is_ascii_digit()
            || byte == b'.'
            || byte == b'-'
            || byte == b'_'
    })
}

/// Accept v3 onion addresses only (56 base32 characters + `.onion`).
pub fn is_valid_onion(address: &str) -> bool {
    let Some(name) = address.strip_suffix(".onion") else {
        return false;
    };
    name.len() == 56
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || (b'2'..=b'7').contains(&b))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_onion_and_clearnet_endpoints() {
        let onion = PeerEndpoint::parse(&format!("{}.onion:80", "a".repeat(56))).unwrap();
        assert!(onion.is_onion());
        assert_eq!(onion.port(), 80);

        let ipv4 = PeerEndpoint::parse("127.0.0.1:9401").unwrap();
        assert!(ipv4.is_clearnet());
        assert_eq!(ipv4.endpoint(), "127.0.0.1:9401");

        let ipv6 = PeerEndpoint::parse("[::1]:9402").unwrap();
        assert_eq!(ipv6.endpoint(), "[::1]:9402");

        let dns = PeerEndpoint::parse("Node.Example.COM:9403").unwrap();
        assert_eq!(dns.endpoint(), "node.example.com:9403");
    }

    #[test]
    fn rejects_invalid_endpoints() {
        assert!(PeerEndpoint::parse(&format!("{}.onion:80", "a".repeat(55))).is_err());
        assert!(PeerEndpoint::parse(&format!("{}.onion:0", "a".repeat(56))).is_err());
        assert!(PeerEndpoint::parse("bad host:80").is_err());
        assert!(PeerEndpoint::parse("::1:9401").is_err());
        // Reserved placeholder TLD used by the offline fallback record.
        assert!(PeerEndpoint::parse("offline.invalid:1").is_err());
        assert!(PeerEndpoint::parse("node.invalid:9411").is_err());
    }
}
