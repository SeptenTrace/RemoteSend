//! Only report the path Iroh selected for application data. A candidate IP
//! address in a ticket or an open standby path is not evidence of a direct link.
use iroh::{EndpointAddr, TransportAddr, endpoint::Connection};
use serde::Serialize;
use std::net::{SocketAddr, SocketAddrV6};
use std::time::Duration;
use tokio::time::timeout;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Path {
    Ipv6,
    Ipv4,
    Relay,
    #[default]
    Unknown,
}

impl Path {
    fn classify(addr: &TransportAddr) -> Self {
        match addr {
            TransportAddr::Ip(sa) if sa.ip().to_canonical().is_ipv6() => Self::Ipv6,
            TransportAddr::Ip(_) => Self::Ipv4,
            TransportAddr::Relay(_) => Self::Relay,
            _ => Self::Unknown,
        }
    }

    pub fn selected(conn: &Connection) -> Self {
        conn.paths()
            .iter()
            .find(|p| p.is_selected())
            .map(|p| Self::classify(p.remote_addr()))
            .unwrap_or_default()
    }

    pub fn route(self) -> &'static str {
        match self {
            Self::Ipv4 | Self::Ipv6 => "direct",
            Self::Relay => "relay",
            Self::Unknown => "unknown",
        }
    }

    pub fn fields(self, row: &mut serde_json::Value) {
        row["route"] = self.route().into();
        row["path"] = serde_json::json!(self);
    }
}

/// Keep one authenticated connection alive while Iroh probes UDP in parallel.
/// A selected direct route is usable immediately. Never block a working LAN
/// connection on the other address family.
pub(crate) async fn wait_direct(conn: &Connection, budget: Duration) {
    if !budget.is_zero() {
        let _ = timeout(
            budget,
            conn.paths_stream()
                .wait_any(|p| p.is_selected() && p.is_ip()),
        )
        .await;
    }
}

// Refresh only global unicast address hints on a private, authenticated ping.
// Never accept v4-mapped, loopback, link-local, multicast or scoped sockets.
// These are connection candidates, never a replacement for the endpoint key.
const MAX_V6: usize = 4;
fn usable_v6(a: &SocketAddrV6) -> bool {
    a.port() != 0
        && a.scope_id() == 0
        && a.flowinfo() == 0
        && a.ip().segments()[0] & 0xe000 == 0x2000
}

pub(crate) fn ipv6_hints(addr: &EndpointAddr) -> Vec<SocketAddrV6> {
    addr.ip_addrs()
        .filter_map(|addr| match addr {
            SocketAddr::V6(sa) if usable_v6(sa) => Some(*sa),
            _ => None,
        })
        .take(MAX_V6)
        .collect()
}

pub(crate) fn refreshed_addr(
    addr: &EndpointAddr,
    conn_v6: Option<SocketAddrV6>,
    advertised: &[SocketAddrV6],
) -> Option<EndpointAddr> {
    let selected = conn_v6.filter(usable_v6);
    let advertised = if advertised.len() <= MAX_V6 && advertised.iter().all(usable_v6) {
        advertised
    } else {
        &[]
    };
    if advertised.is_empty()
        && selected.is_none_or(|a| addr.addrs.contains(&TransportAddr::Ip(a.into())))
    {
        return None;
    }
    let mut next = addr.clone();
    next.addrs
        .retain(|a| !matches!(a, TransportAddr::Ip(SocketAddr::V6(sa)) if usable_v6(sa)));
    let room = MAX_V6.min(32usize.saturating_sub(next.addrs.len()));
    let fallback = if advertised.is_empty() {
        ipv6_hints(addr)
    } else {
        Vec::new()
    };
    for sa in selected
        .into_iter()
        .chain(
            advertised
                .iter()
                .copied()
                .filter(|ip| Some(*ip) != selected),
        )
        .chain(fallback)
        .take(room)
    {
        next = next.with_ip_addr(sa.into());
    }
    (next != *addr).then_some(next)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refreshing_ipv6_preserves_identity_and_other_transports() {
        let addr = EndpointAddr::new(iroh::SecretKey::generate().public())
            .with_ip_addr("192.0.2.2:123".parse().unwrap())
            .with_ip_addr("[2001:db8::1]:111".parse().unwrap())
            .with_relay_url("https://example.org".parse().unwrap());
        let selected = "[2001:db8::2]:222".parse().unwrap();
        let next = refreshed_addr(&addr, Some(selected), &[]).unwrap();
        assert_eq!(next.id, addr.id);
        assert_eq!(next.ip_addrs().count(), 3);
        assert!(refreshed_addr(&next, Some(selected), &[]).is_none());
        let fresh = "[2001:db8::3]:333".parse().unwrap();
        let new = refreshed_addr(&next, None, &[fresh]).unwrap();
        assert_eq!(new.id, addr.id);
        assert_eq!(new.relay_urls().count(), 1);
        assert_eq!(new.ip_addrs().count(), 2);
        assert_eq!(ipv6_hints(&new), [fresh]);
        assert!(refreshed_addr(&new, None, &[fresh]).is_none());
        for sa in [
            "[::1]:1",
            "[::]:1",
            "[::ffff:127.0.0.1]:1",
            "[ff02::1]:1",
            "[fe80::1]:1",
            "[2001:db8::3]:0",
        ] {
            assert!(refreshed_addr(&addr, None, &[fresh, sa.parse().unwrap()]).is_none());
        }
        assert!(refreshed_addr(&addr, None, &[fresh; MAX_V6 + 1]).is_none());
    }

    #[test]
    fn labels_hide_addresses_and_keep_the_route_contract() {
        for (socket, path, label) in [
            ("[2001:db8::2]:123", Path::Ipv6, "ipv6"),
            ("192.0.2.2:456", Path::Ipv4, "ipv4"),
            ("[::ffff:192.0.2.1]:456", Path::Ipv4, "ipv4"),
        ] {
            assert_eq!(
                Path::classify(&TransportAddr::Ip(socket.parse().unwrap())),
                path
            );
            assert_eq!(path.route(), "direct");
            assert_eq!(serde_json::json!(path), label);
        }
        let relay = Path::classify(&TransportAddr::Relay(
            "https://example.org".parse().unwrap(),
        ));
        assert_eq!(relay.route(), "relay");
        assert_eq!(Path::Unknown.route(), "unknown");
    }
}
