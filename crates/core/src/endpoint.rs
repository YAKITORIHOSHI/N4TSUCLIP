use std::{
    fmt,
    net::{IpAddr, SocketAddr},
};

use anyhow::{Context, Result, ensure};
use tokio::net::lookup_host;

use crate::DEFAULT_PORT;

pub(crate) const MAX_ADDRESSES: usize = 8;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Endpoint {
    Address(SocketAddr),
    Host { name: String, port: u16 },
}

impl Endpoint {
    pub fn port(&self) -> u16 {
        match self {
            Self::Address(address) => address.port(),
            Self::Host { port, .. } => *port,
        }
    }

    pub(crate) async fn resolve(
        &self,
        allowed: impl Fn(IpAddr) -> bool,
    ) -> Result<Vec<SocketAddr>> {
        let mut usable = Vec::new();
        match self {
            Self::Address(address) => {
                let address = canonical_address(*address);
                if allowed(address.ip()) {
                    usable.push(address);
                }
            }
            Self::Host { name, port } => {
                let addresses = lookup_host((name.as_str(), *port))
                    .await
                    .with_context(|| format!("Could not resolve {name}"))?;
                for address in addresses
                    .map(canonical_address)
                    .filter(|addr| allowed(addr.ip()))
                {
                    if !usable.contains(&address) {
                        usable.push(address);
                    }
                    if usable.len() == MAX_ADDRESSES {
                        break;
                    }
                }
            }
        }
        ensure!(
            !usable.is_empty(),
            "{self} has no usable local or VPN address"
        );
        Ok(usable)
    }
}

impl fmt::Display for Endpoint {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Address(address) => address.fmt(formatter),
            Self::Host { name, port } => write!(formatter, "{name}:{port}"),
        }
    }
}

pub fn parse_endpoint(value: &str) -> Result<Endpoint> {
    let value = value.trim();
    let address = value.parse::<SocketAddr>().ok().or_else(|| {
        value
            .parse::<IpAddr>()
            .ok()
            .map(|ip| SocketAddr::new(ip, DEFAULT_PORT))
    });
    if let Some(address) = address {
        let address = canonical_address(address);
        ensure!(
            address.port() != 0 && usable_ip(address.ip()),
            "Enter a usable device address"
        );
        return Ok(Endpoint::Address(address));
    }

    let (name, port) = match value.rsplit_once(':') {
        Some((name, port)) => (
            name,
            port.parse::<u16>()
                .context("Enter a port between 1 and 65535")?,
        ),
        None => (value, DEFAULT_PORT),
    };
    let hostname = name.strip_suffix('.').unwrap_or(name);
    ensure!(
        hostname.len() <= 253
            && port != 0
            && hostname.split('.').all(|label| {
                !label.is_empty()
                    && label.len() <= 63
                    && !label.starts_with('-')
                    && !label.ends_with('-')
                    && label
                        .bytes()
                        .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
            })
            && hostname.bytes().any(|byte| byte.is_ascii_alphabetic()),
        "Enter an IPv4 or IPv6 address or a device hostname"
    );
    Ok(Endpoint::Host {
        name: name.to_ascii_lowercase(),
        port,
    })
}

pub(crate) fn canonical_address(address: SocketAddr) -> SocketAddr {
    match address {
        SocketAddr::V6(value) => value
            .ip()
            .to_ipv4_mapped()
            .map_or(address, |ip| SocketAddr::new(IpAddr::V4(ip), value.port())),
        address => address,
    }
}

pub(crate) fn usable_ip(address: IpAddr) -> bool {
    !address.is_unspecified()
        && !address.is_multicast()
        && !matches!(address, IpAddr::V4(ip) if ip.is_broadcast())
}
