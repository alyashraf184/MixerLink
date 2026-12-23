use if_addrs::{Interface, get_if_addrs};
use std::net::IpAddr;

/// Addresses other computers on the local network can probably reach us at, best first.
/// Falls back to link-local and then loopback addresses only when there is nothing else.
#[must_use]
pub fn local_addrs() -> Vec<IpAddr> {
    let cards = get_if_addrs().unwrap_or_default();
    pick(cards.iter().map(|card| (card.name.as_str(), usable(card))))
}

fn usable(card: &Interface) -> Option<IpAddr> {
    // `is_oper_up` is unreliable for the loopback card, which is a last resort anyway.
    (card.is_oper_up() || card.is_loopback()).then(|| card.ip())
}

/// Network cards that only exist inside this computer.
fn is_virtual(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    ["vethernet", "virtualbox", "vmware", "wsl", "hyper-v"]
        .iter()
        .any(|part| name.contains(part))
}

fn pick<'a>(cards: impl Iterator<Item = (&'a str, Option<IpAddr>)>) -> Vec<IpAddr> {
    let mut lan = Vec::new();
    let mut link_local = Vec::new();
    let mut loopback = Vec::new();
    for (name, ip) in cards {
        let Some(ip) = ip.map(|ip| ip.to_canonical()) else {
            continue;
        };
        let (is_link_local, private) = match ip {
            IpAddr::V4(v4) => (v4.is_link_local(), v4.is_private()),
            IpAddr::V6(v6) => (v6.is_unicast_link_local(), v6.is_unique_local()),
        };
        if ip.is_loopback() {
            loopback.push(ip);
        } else if is_link_local {
            link_local.push(ip);
        } else if !ip.is_unspecified() && !ip.is_multicast() {
            // Sort key: real cards, private ranges and IPv4 come first.
            lan.push((is_virtual(name), !private, ip.is_ipv6(), ip));
        }
    }
    lan.sort_unstable();
    lan.dedup();
    if !lan.is_empty() {
        return lan.into_iter().map(|(.., ip)| ip).collect();
    }
    if !link_local.is_empty() {
        return link_local;
    }
    loopback
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pick_text(cards: &[(&'static str, &str)]) -> Vec<String> {
        pick(cards.iter().map(|(n, ip)| (*n, ip.parse().ok())))
            .iter()
            .map(ToString::to_string)
            .collect()
    }

    #[test]
    fn real_private_ipv4_comes_first() {
        let got = pick_text(&[
            ("Loopback", "127.0.0.1"),
            ("vEthernet (WSL)", "172.20.0.1"),
            ("Wi-Fi", "fe80::1"),
            ("Wi-Fi", "fd00::5"),
            ("Wi-Fi", "192.168.1.20"),
        ]);
        assert_eq!(got, ["192.168.1.20", "fd00::5", "172.20.0.1"]);
    }

    #[test]
    fn fallbacks() {
        assert_eq!(
            pick_text(&[("lo", "127.0.0.1"), ("Ethernet", "169.254.3.4")]),
            ["169.254.3.4"]
        );
        assert_eq!(pick_text(&[("lo", "127.0.0.1")]), ["127.0.0.1"]);
    }

    #[test]
    fn works_on_this_computer() {
        assert!(!local_addrs().is_empty());
    }
}
