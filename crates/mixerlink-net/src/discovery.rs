//! Finding rooms on the local network with mDNS (the technique printers use).
//!
//! Anybody on the network can announce anything, so a found room is only a hint about
//! where to connect. The room code decides whether it is the right one.

use crate::{NetError, local_addrs};
use mdns_sd::{ResolvedService, ScopedIp, ServiceDaemon, ServiceEvent, ServiceInfo};
use mixerlink_proto::RoomId;
use mixerlink_proto::control::RoomName;
use mixerlink_proto::limits::PROTOCOL_VERSION;
use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr, SocketAddrV6};
use std::time::Duration;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use tokio::time::sleep;

const SERVICE: &str = "_mixerlink._udp.local.";
const MAX_ROOMS: usize = 32;
const MAX_ADDRS: usize = 8;
const RETRY_PAUSE: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DiscoveryEvent {
    /// A room appeared, or something about it changed.
    Found {
        room: RoomId,
        name: RoomName,
        addrs: Vec<SocketAddr>,
        version: u16,
    },
    Lost {
        room: RoomId,
    },
}

/// Listens for rooms until dropped.
#[derive(Debug)]
pub struct Browser {
    daemon: Daemon,
    task: JoinHandle<()>,
}

impl Browser {
    /// Fails when multicast is not available. Rooms can then still be joined by address.
    pub fn start() -> Result<(Self, mpsc::Receiver<DiscoveryEvent>), NetError> {
        let daemon = Daemon::start()?;
        let (tx, rx) = mpsc::channel(64);
        let task = tokio::spawn(browse(daemon.0.clone(), tx));
        Ok((Self { daemon, task }, rx))
    }
}

impl Drop for Browser {
    fn drop(&mut self) {
        self.task.abort();
        let _ = self.daemon.0.stop_browse(SERVICE);
    }
}

/// Announces one room until dropped. The announcement never contains the room code.
#[derive(Debug)]
pub(crate) struct Advertiser {
    daemon: Daemon,
    fullname: String,
}

impl Advertiser {
    pub fn start(room: RoomId, name: &RoomName, bound: SocketAddr) -> Result<Self, NetError> {
        let addrs = if bound.ip().is_unspecified() {
            let same_family = |ip: &IpAddr| bound.is_ipv6() || ip.is_ipv4();
            local_addrs().into_iter().filter(same_family).collect()
        } else {
            vec![bound.ip()]
        };
        let info = service_info(room, name, &addrs, bound.port())?;
        let daemon = Daemon::start()?;
        let fullname = info.get_fullname().to_owned();
        daemon.0.register(info).map_err(|e| failed(&e))?;
        Ok(Self { daemon, fullname })
    }
}

impl Drop for Advertiser {
    fn drop(&mut self) {
        // Tells others at once instead of letting the entry run out.
        let _ = self.daemon.0.unregister(&self.fullname);
    }
}

/// Stops the mDNS thread when dropped.
struct Daemon(ServiceDaemon);

impl core::fmt::Debug for Daemon {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str("Daemon")
    }
}

impl Daemon {
    fn start() -> Result<Self, NetError> {
        ServiceDaemon::new().map(Self).map_err(|e| failed(&e))
    }
}

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.0.shutdown();
    }
}

fn failed(error: &mdns_sd::Error) -> NetError {
    NetError::Discovery(error.to_string())
}

fn service_info(
    room: RoomId,
    name: &RoomName,
    addrs: &[IpAddr],
    port: u16,
) -> Result<ServiceInfo, NetError> {
    let id = room.to_hex();
    // Not the computer's own name: that often contains the user's name.
    let host = format!("mixerlink-{}.local.", room.short());
    let version = PROTOCOL_VERSION.to_string();
    let txt = [
        ("v", version.as_str()),
        ("id", id.as_str()),
        ("name", name.as_str()),
    ];
    ServiceInfo::new(SERVICE, &id, &host, addrs, port, &txt[..]).map_err(|e| failed(&e))
}

async fn browse(daemon: ServiceDaemon, tx: mpsc::Sender<DiscoveryEvent>) {
    let mut rooms = Rooms::default();
    loop {
        // The subscription ends if we fall too far behind; then simply start again.
        if let Ok(events) = daemon.browse(SERVICE) {
            while let Ok(event) = events.recv_async().await {
                let news = match event {
                    ServiceEvent::ServiceResolved(service) => rooms.found(&service),
                    ServiceEvent::ServiceRemoved(_, fullname) => rooms.lost(&fullname),
                    _ => None,
                };
                if let Some(news) = news
                    && tx.send(news).await.is_err()
                {
                    return;
                }
            }
        }
        sleep(RETRY_PAUSE).await;
    }
}

/// Rooms we told the app about.
#[derive(Default)]
struct Rooms(HashMap<RoomId, DiscoveryEvent>);

impl Rooms {
    fn found(&mut self, service: &ResolvedService) -> Option<DiscoveryEvent> {
        let (room, event) = read_service(service)?;
        let known = self.0.get(&room);
        if known == Some(&event) || (known.is_none() && self.0.len() >= MAX_ROOMS) {
            return None;
        }
        self.0.insert(room, event.clone());
        Some(event)
    }

    fn lost(&mut self, fullname: &str) -> Option<DiscoveryEvent> {
        let room = room_of(fullname)?;
        self.0.remove(&room).map(|_| DiscoveryEvent::Lost { room })
    }
}

fn room_of(fullname: &str) -> Option<RoomId> {
    RoomId::from_hex(fullname.split('.').next()?)
}

/// Every value here was written by a stranger.
fn read_service(service: &ResolvedService) -> Option<(RoomId, DiscoveryEvent)> {
    let room = RoomId::from_hex(service.get_property_val_str("id")?)?;
    // One name per room: nobody can announce a second entry for somebody else's id.
    if room_of(service.get_fullname()) != Some(room) {
        return None;
    }
    let version = service.get_property_val_str("v")?.parse().ok()?;
    let mut name = RoomName::clean(service.get_property_val_str("name").unwrap_or_default());
    if name.is_empty() {
        name = RoomName::clean("Unnamed room");
    }
    let port = service.get_port();
    if port == 0 {
        return None;
    }
    let mut addrs: Vec<SocketAddr> = service
        .get_addresses()
        .iter()
        .filter_map(|ip| socket_addr(ip, port))
        .collect();
    addrs.sort_unstable();
    addrs.truncate(MAX_ADDRS);
    if addrs.is_empty() {
        return None;
    }
    let event = DiscoveryEvent::Found {
        room,
        name,
        addrs,
        version,
    };
    Some((room, event))
}

fn socket_addr(ip: &ScopedIp, port: u16) -> Option<SocketAddr> {
    let addr = ip.to_ip_addr();
    if addr.is_unspecified() || addr.is_loopback() || addr.is_multicast() {
        return None;
    }
    Some(match (addr, ip) {
        // A link-local IPv6 address only makes sense together with its network card.
        (IpAddr::V6(v6), ScopedIp::V6(scoped)) if v6.is_unicast_link_local() => {
            SocketAddrV6::new(v6, port, 0, scoped.scope_id().index).into()
        }
        _ => SocketAddr::new(addr, port),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const ROOM: RoomId = RoomId([0xab; 16]);

    fn announced(id: &str, instance: &str, txt: &[(&str, &str)], ip: &str) -> ResolvedService {
        let mut all = vec![("id", id)];
        all.extend_from_slice(txt);
        ServiceInfo::new(SERVICE, instance, "x.local.", ip, 4000, &all[..])
            .unwrap()
            .as_resolved_service()
    }

    #[test]
    fn our_own_announcement_can_be_read() {
        let name = RoomName::clean("Friday beats");
        let ip = ["192.168.1.7".parse().unwrap()];
        let info = service_info(ROOM, &name, &ip, 47820).unwrap();
        let (room, event) = read_service(&info.as_resolved_service()).unwrap();
        assert_eq!(room, ROOM);
        let DiscoveryEvent::Found {
            name: got,
            addrs,
            version,
            ..
        } = event
        else {
            panic!("not found");
        };
        assert_eq!(got, name);
        assert_eq!(addrs, ["192.168.1.7:47820".parse().unwrap()]);
        assert_eq!(version, PROTOCOL_VERSION);
    }

    #[test]
    fn hostile_announcements_are_cleaned_or_ignored() {
        let id = ROOM.to_hex();
        let good = [("v", "1"), ("name", "a\u{202E}b\n")];
        let read = |id: &str, instance: &str, txt: &[(&str, &str)], ip: &str| {
            read_service(&announced(id, instance, txt, ip)).map(|(_, event)| event)
        };
        let Some(DiscoveryEvent::Found { name, .. }) = read(&id, &id, &good, "10.0.0.1") else {
            panic!("not found");
        };
        assert_eq!(name.as_str(), "ab");
        assert!(read(&id, "somebody else", &good, "10.0.0.1").is_none());
        assert!(read("zz", "zz", &good, "10.0.0.1").is_none());
        assert!(read(&id, &id, &[("v", "x")], "10.0.0.1").is_none());
        assert!(read(&id, &id, &good, "127.0.0.1").is_none());
        assert!(read(&id, &id, &good, "224.0.0.1").is_none());
    }

    #[test]
    fn at_most_32_rooms() {
        let mut rooms = Rooms::default();
        let mut shown = 0;
        for i in 0..100u8 {
            let id = RoomId([i; 16]).to_hex();
            let service = announced(&id, &id, &[("v", "1")], "10.0.0.1");
            shown += usize::from(rooms.found(&service).is_some());
            // Hearing the same thing again is no news.
            assert!(rooms.found(&service).is_none());
        }
        assert_eq!(shown, MAX_ROOMS);
        let first = format!("{}.{SERVICE}", RoomId([0; 16]).to_hex());
        assert_eq!(
            rooms.lost(&first),
            Some(DiscoveryEvent::Lost {
                room: RoomId([0; 16])
            })
        );
        assert_eq!(rooms.lost(&first), None);
    }
}
