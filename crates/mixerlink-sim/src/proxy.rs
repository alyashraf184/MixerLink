//! A bad network in a box: a UDP relay between one joiner and the host that delays, reorders,
//! repeats, loses and damages packets, and can cut the line.
//!
//! ```text
//! joiner  <->  front socket  <->  flow (one per joiner port)  <->  host
//! ```
//!
//! Every buffer has a fixed size. What does not fit is lost, as in a real router.

use crate::lock;
use crate::rng::Rng;
use std::cmp::Reverse;
use std::collections::BinaryHeap;
use std::io;
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::net::UdpSocket;
use tokio::sync::mpsc;
use tokio::task::{JoinHandle, JoinSet};
use tokio::time::{Instant, sleep, sleep_until};

/// Packets on their way in one direction of one flow.
const MAX_WAITING: usize = 1_024;
const MAX_FLOWS: usize = 8;
const MAX_PACKET: usize = 65_535;
/// Windows reports "nobody listens there" as an error of the next read. Harmless, but if
/// reading only ever fails, give up.
const MAX_READ_ERRORS: u32 = 10_000;

/// How bad the network is. Chances are per thousand packets.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Weather {
    pub lose: u64,
    pub repeat: u64,
    pub damage: u64,
    /// Packets that are held back long enough for later ones to overtake them.
    pub overtake: u64,
    pub delay_ms: (u64, u64),
    pub overtake_ms: (u64, u64),
}

impl Weather {
    pub const BAD: Self = Self {
        lose: 20,
        repeat: 20,
        damage: 10,
        overtake: 50,
        delay_ms: (1, 8),
        overtake_ms: (10, 40),
    };
}

#[derive(Debug, Default)]
pub(crate) struct Counts {
    pub passed: AtomicU64,
    pub lost: AtomicU64,
    pub repeated: AtomicU64,
    pub damaged: AtomicU64,
    pub overtaken: AtomicU64,
    pub overflow: AtomicU64,
}

fn count(cell: &AtomicU64) {
    cell.fetch_add(1, Ordering::Relaxed);
}

struct Shared {
    host: SocketAddr,
    /// Where the host sees the joiner. Every person needs an own address, as in a real
    /// network, because the host limits newcomers per address.
    seen_as: Ipv4Addr,
    weather: Weather,
    seed: u64,
    dark_until: Mutex<Option<Instant>>,
    /// The flows of the joiner's connections, newest last.
    flows: Mutex<Vec<Flow>>,
    counts: Arc<Counts>,
}

struct Flow {
    joiner: SocketAddr,
    to_host: mpsc::Sender<Vec<u8>>,
    dead: Arc<AtomicBool>,
}

impl Shared {
    fn is_dark(&self) -> bool {
        lock(&self.dark_until).is_some_and(|until| Instant::now() < until)
    }
}

/// Stops when dropped.
pub(crate) struct Proxy {
    addr: SocketAddr,
    shared: Arc<Shared>,
    task: JoinHandle<()>,
}

impl Drop for Proxy {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl Proxy {
    pub async fn start(
        host: SocketAddr,
        seen_as: Ipv4Addr,
        weather: Weather,
        seed: u64,
        counts: Arc<Counts>,
    ) -> io::Result<Self> {
        let front = Arc::new(UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).await?);
        let addr = front.local_addr()?;
        let shared = Arc::new(Shared {
            host,
            seen_as,
            weather,
            seed,
            dark_until: Mutex::new(None),
            flows: Mutex::new(Vec::new()),
            counts,
        });
        let task = tokio::spawn(from_joiner(front, Arc::clone(&shared)));
        Ok(Self { addr, shared, task })
    }

    /// Where the joiner should connect to.
    pub fn addr(&self) -> SocketAddr {
        self.addr
    }

    /// Nothing passes for a while; then the same connection may go on.
    pub fn interrupt(&self, time: Duration) {
        *lock(&self.shared.dark_until) = Some(Instant::now() + time);
    }

    /// The present connection is dead for good. A new one gets through.
    pub fn cut(&self) {
        for flow in lock(&self.shared.flows).iter() {
            flow.dead.store(true, Ordering::Relaxed);
        }
    }
}

async fn from_joiner(front: Arc<UdpSocket>, shared: Arc<Shared>) {
    // Ends all flows together with this task.
    let mut tasks = JoinSet::new();
    let mut buffer = vec![0u8; MAX_PACKET];
    let mut errors = 0u32;
    let mut opened = 0u64;
    while errors < MAX_READ_ERRORS {
        let Ok((len, joiner)) = front.recv_from(&mut buffer).await else {
            errors += 1;
            sleep(Duration::from_millis(1)).await;
            continue;
        };
        let Some(packet) = buffer.get(..len) else {
            continue;
        };
        let known = lock(&shared.flows)
            .iter()
            .find(|f| f.joiner == joiner)
            .map(|f| f.to_host.clone());
        let to_host = match known {
            Some(to_host) => to_host,
            None => {
                opened += 1;
                match open_flow(&front, joiner, &shared, opened, &mut tasks).await {
                    Ok(to_host) => to_host,
                    Err(_) => continue,
                }
            }
        };
        if to_host.try_send(packet.to_vec()).is_err() {
            count(&shared.counts.overflow);
        }
    }
}

async fn open_flow(
    front: &Arc<UdpSocket>,
    joiner: SocketAddr,
    shared: &Arc<Shared>,
    number: u64,
    tasks: &mut JoinSet<()>,
) -> io::Result<mpsc::Sender<Vec<u8>>> {
    let back = Arc::new(UdpSocket::bind((shared.seen_as, 0)).await?);
    back.connect(shared.host).await?;
    let dead = Arc::new(AtomicBool::new(false));
    let (to_host, up) = mpsc::channel(MAX_WAITING);
    let (to_joiner, down) = mpsc::channel(MAX_WAITING);
    let line = |stream: u64| Line {
        shared: Arc::clone(shared),
        dead: Arc::clone(&dead),
        rng: Rng::fork(shared.seed, number.wrapping_mul(2).wrapping_add(stream)),
    };
    let to_host_end = Exit::Host(Arc::clone(&back));
    tasks.spawn(line(0).run(up, to_host_end));
    tasks.spawn(line(1).run(down, Exit::Joiner(Arc::clone(front), joiner)));
    tasks.spawn(from_host(back, to_joiner, Arc::clone(shared)));
    let mut flows = lock(&shared.flows);
    if flows.len() >= MAX_FLOWS {
        flows.remove(0);
    }
    flows.push(Flow {
        joiner,
        to_host: to_host.clone(),
        dead,
    });
    Ok(to_host)
}

async fn from_host(back: Arc<UdpSocket>, to_joiner: mpsc::Sender<Vec<u8>>, shared: Arc<Shared>) {
    let mut buffer = vec![0u8; MAX_PACKET];
    let mut errors = 0u32;
    while errors < MAX_READ_ERRORS {
        match back.recv(&mut buffer).await {
            Ok(len) => {
                let packet = buffer.get(..len).unwrap_or_default().to_vec();
                if to_joiner.try_send(packet).is_err() {
                    count(&shared.counts.overflow);
                }
            }
            Err(_) => {
                errors += 1;
                sleep(Duration::from_millis(1)).await;
            }
        }
    }
}

enum Exit {
    Host(Arc<UdpSocket>),
    Joiner(Arc<UdpSocket>, SocketAddr),
}

impl Exit {
    async fn send(&self, packet: &[u8]) {
        // A packet that cannot be sent is simply lost.
        let _ = match self {
            Self::Host(socket) => socket.send(packet).await,
            Self::Joiner(socket, to) => socket.send_to(packet, *to).await,
        };
    }
}

/// One direction of one flow.
struct Line {
    shared: Arc<Shared>,
    dead: Arc<AtomicBool>,
    rng: Rng,
}

type Waiting = BinaryHeap<Reverse<(Instant, u64, Vec<u8>)>>;

impl Line {
    async fn run(mut self, mut packets: mpsc::Receiver<Vec<u8>>, exit: Exit) {
        let mut waiting = Waiting::new();
        let mut number = 0u64;
        loop {
            let next = waiting.peek().map(|Reverse((due, ..))| *due);
            tokio::select! {
                packet = packets.recv(), if waiting.len() < MAX_WAITING => {
                    let Some(packet) = packet else { return };
                    self.accept(packet, &mut waiting, &mut number);
                }
                () = sleep_until(next.unwrap_or_else(Instant::now)), if next.is_some() => {
                    if let Some(Reverse((.., packet))) = waiting.pop() {
                        exit.send(&packet).await;
                    }
                }
            }
        }
    }

    fn accept(&mut self, mut packet: Vec<u8>, waiting: &mut Waiting, number: &mut u64) {
        let Weather {
            lose,
            repeat,
            damage,
            overtake,
            delay_ms,
            overtake_ms,
        } = self.shared.weather;
        let counts = Arc::clone(&self.shared.counts);
        let gone = self.dead.load(Ordering::Relaxed) || self.shared.is_dark();
        if gone || self.rng.chance(lose) {
            return count(&counts.lost);
        }
        if self.rng.chance(damage) {
            let at = self.rng.index(packet.len());
            if let Some(byte) = packet.get_mut(at) {
                *byte ^= 1 << self.rng.below(8);
                count(&counts.damaged);
            }
        }
        let copies = if self.rng.chance(repeat) {
            count(&counts.repeated);
            2
        } else {
            1
        };
        for _ in 0..copies {
            let mut wait = self.rng.between(delay_ms.0, delay_ms.1);
            if self.rng.chance(overtake) {
                wait += self.rng.between(overtake_ms.0, overtake_ms.1);
                count(&counts.overtaken);
            }
            *number += 1;
            let due = Instant::now() + Duration::from_millis(wait);
            waiting.push(Reverse((due, *number, packet.clone())));
        }
        count(&counts.passed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::time::timeout;

    const CLEAR: Weather = Weather {
        lose: 0,
        repeat: 0,
        damage: 0,
        overtake: 0,
        delay_ms: (0, 0),
        overtake_ms: (0, 0),
    };
    const LIMIT: Duration = Duration::from_secs(5);

    async fn socket() -> UdpSocket {
        UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap()
    }

    #[tokio::test]
    async fn passes_both_ways_and_a_cut_only_kills_the_old_connection() {
        let host = socket().await;
        let counts = Arc::new(Counts::default());
        let proxy = Proxy::start(
            host.local_addr().unwrap(),
            Ipv4Addr::LOCALHOST,
            CLEAR,
            1,
            counts.clone(),
        )
        .await
        .unwrap();
        let mut buffer = [0u8; 16];
        let old = socket().await;
        old.send_to(b"hello", proxy.addr()).await.unwrap();
        let (len, from) = timeout(LIMIT, host.recv_from(&mut buffer))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(&buffer[..len], b"hello");
        host.send_to(b"yes", from).await.unwrap();
        let (len, _) = timeout(LIMIT, old.recv_from(&mut buffer))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(&buffer[..len], b"yes");

        proxy.cut();
        old.send_to(b"old", proxy.addr()).await.unwrap();
        let new = socket().await;
        new.send_to(b"new", proxy.addr()).await.unwrap();
        let (len, _) = timeout(LIMIT, host.recv_from(&mut buffer))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(&buffer[..len], b"new");
    }

    #[tokio::test]
    async fn a_lossy_line_loses_everything_it_should() {
        let host = socket().await;
        let counts = Arc::new(Counts::default());
        let weather = Weather {
            lose: 1_000,
            ..CLEAR
        };
        let proxy = Proxy::start(
            host.local_addr().unwrap(),
            Ipv4Addr::LOCALHOST,
            weather,
            1,
            counts.clone(),
        )
        .await
        .unwrap();
        let joiner = socket().await;
        joiner.send_to(b"x", proxy.addr()).await.unwrap();
        timeout(LIMIT, async {
            while counts.lost.load(Ordering::Relaxed) == 0 {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        assert_eq!(counts.passed.load(Ordering::Relaxed), 0);
    }
}
