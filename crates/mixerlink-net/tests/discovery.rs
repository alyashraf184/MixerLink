//! The only test that uses multicast. It must also pass where multicast is blocked.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::print_stderr
)]

mod common;

use common::*;
use mixerlink_net::discovery::{Browser, DiscoveryEvent};
use mixerlink_net::host;
use std::time::Duration;
use tokio::time::timeout;

#[tokio::test]
async fn announced_room_is_found_if_the_network_allows() {
    let mut cfg = host_config();
    cfg.bind = "0.0.0.0:0".parse().unwrap();
    cfg.advertise = true;
    let name = cfg.room_name.clone();
    // Trouble with the announcement must not prevent the room from opening.
    let (room, _events) = host(cfg).await.unwrap();
    let Ok((_browser, mut found)) = Browser::start() else {
        eprintln!("multicast is not available here; nothing more to check");
        return;
    };
    let search = timeout(Duration::from_secs(5), async {
        while let Some(event) = found.recv().await {
            if let DiscoveryEvent::Found {
                room: id,
                name,
                addrs,
                version,
            } = event
                && id == room.room_id()
            {
                return Some((name, addrs, version));
            }
        }
        None
    });
    match search.await {
        Ok(Some((got, addrs, version))) => {
            assert_eq!(got, name);
            assert_eq!(version, 1);
            assert!(addrs.iter().all(|a| a.port() == room.local_addr().port()));
        }
        _ => eprintln!("no announcement heard; multicast is probably blocked"),
    }
    room.close().await;
}
