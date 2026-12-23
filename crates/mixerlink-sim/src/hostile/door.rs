//! Attacks by strangers who are not in the room.

use super::wire::{Answer, Wire, write};
use super::{Arena, HANDSHAKE_TIME, LOCKOUT};
use crate::join_all;
use crate::rng::Rng;
use anyhow::{Context, Result, bail, ensure};
use mixerlink_crypto::{DeviceIdentity, random};
use mixerlink_proto::codec::FrameKind;
use mixerlink_proto::control::{ControlMsg, HandshakeMsg, RefuseReason, Role, StreamOpen};
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::net::UdpSocket;
use tokio::time::{sleep, timeout};

const ALLOWED_WRONG_CODES: usize = 5;
const LIMIT: Duration = Duration::from_secs(20);
/// For timers and a busy PC, on top of what the host promises.
const MARGIN: Duration = Duration::from_secs(4);

#[derive(Debug, Clone, Copy)]
pub(super) enum DoorAttack {
    WrongCodes,
    Garbage,
    HalfOpen,
    BadHandshakes,
    NotInvited,
}

pub(super) const ALL: [DoorAttack; 5] = [
    DoorAttack::WrongCodes,
    DoorAttack::Garbage,
    DoorAttack::HalfOpen,
    DoorAttack::BadHandshakes,
    DoorAttack::NotInvited,
];

impl DoorAttack {
    pub fn name(self) -> &'static str {
        match self {
            Self::WrongCodes => {
                "guessing the code: locked out after 5 tries, others and later tries are not"
            }
            Self::Garbage => "garbage packets are ignored",
            Self::HalfOpen => "connections that say nothing are closed and block nobody for long",
            Self::BadHandshakes => "broken, oversized and unexpected first messages get nobody in",
            Self::NotInvited => "the right code alone is not enough, the host decides",
        }
    }
}

impl Arena {
    pub(super) async fn attack_door(&self, attack: DoorAttack, rng: &mut Rng) -> Result<()> {
        match attack {
            DoorAttack::WrongCodes => self.guess_codes().await,
            DoorAttack::Garbage => self.throw_garbage(rng).await,
            DoorAttack::HalfOpen => self.say_nothing().await,
            DoorAttack::BadHandshakes => self.bad_handshakes(rng).await,
            DoorAttack::NotInvited => self.come_uninvited().await,
        }
    }

    async fn guess_codes(&self) -> Result<()> {
        let attacker = self.address();
        let identity = Arc::new(DeviceIdentity::generate()?.0);
        crate::lock(&self.door).insert(identity.device_id(), Role::CoOp);
        let give_up = Instant::now() + LIMIT;
        let mut refused = 0;
        while refused < ALLOWED_WRONG_CODES {
            ensure!(
                Instant::now() < give_up,
                "only {refused} guesses were answered"
            );
            let guess = random::room_code()?;
            let answer = match Wire::connect(attacker, self.port).await {
                Ok(wire) => wire.enter(&guess, &identity).await,
                Err(_) => {
                    // Too many newcomers in this second.
                    sleep(Duration::from_millis(100)).await;
                    continue;
                }
            };
            match answer {
                Ok(Answer::Refused(RefuseReason::Auth)) => refused += 1,
                Ok(Answer::Refused(other)) => bail!("a wrong code was refused as {other:?}"),
                Ok(Answer::In(..)) => bail!("a wrong code opened the door"),
                Err(_) => sleep(Duration::from_millis(100)).await,
            }
        }
        let locked = Instant::now();

        // Now even the right code does not help from there, but it does from elsewhere.
        let other = async {
            let identity = Arc::new(DeviceIdentity::generate()?.0);
            crate::lock(&self.door).insert(identity.device_id(), Role::Inspector);
            while locked.elapsed() < LIMIT {
                if let Ok(Answer::In(..)) = self.try_to_enter(self.address(), &identity).await {
                    return Ok(());
                }
                sleep(Duration::from_millis(100)).await;
            }
            bail!("somebody at another address could not get in")
        };
        let same = async {
            while locked.elapsed() < LIMIT {
                if let Ok(Answer::In(..)) = self.try_to_enter(attacker, &identity).await {
                    return Ok(locked.elapsed());
                }
                sleep(Duration::from_millis(150)).await;
            }
            bail!("the lockout never ended")
        };
        let (other, same) = tokio::join!(other, same);
        other?;
        // The last refusal reached us a little after the lockout began.
        let kept_out = same? + Duration::from_millis(300);
        ensure!(
            kept_out >= LOCKOUT,
            "the lockout ended after {} ms",
            kept_out.as_millis()
        );
        Ok(())
    }

    /// Random bytes, some of which start like a real QUIC packet.
    async fn throw_garbage(&self, rng: &mut Rng) -> Result<()> {
        let socket = UdpSocket::bind((self.address(), 0)).await?;
        let host = SocketAddr::from((Ipv4Addr::LOCALHOST, self.port));
        for i in 0..3_000u32 {
            let len = usize::try_from(rng.between(1, 1_400)).unwrap_or(1);
            let mut packet: Vec<u8> = (0..len).map(|_| rng.byte()).collect();
            if rng.chance(500) {
                // Long header, version 1, 8-byte connection ids.
                let start = [0xc0 | (rng.byte() & 0x3f), 0, 0, 0, 1, 8];
                for (byte, new) in packet.iter_mut().zip(start) {
                    *byte = new;
                }
            }
            socket.send_to(&packet, host).await?;
            if i % 100 == 0 {
                tokio::task::yield_now().await;
            }
        }
        self.somebody_gets_in().await
    }

    /// The host has 32 places for newcomers, at most 3 for one address.
    async fn say_nothing(&self) -> Result<()> {
        let addresses: Vec<_> = (0..12).map(|_| self.address()).collect();
        let silent = addresses.iter().cycle().take(60).map(|from| async move {
            // Those without a place are turned away at once.
            let Ok(wire) = Wire::connect(*from, self.port).await else {
                return Ok(());
            };
            let limit = HANDSHAKE_TIME + MARGIN;
            let closed = timeout(limit, wire.conn.closed()).await;
            closed
                .context("a silent connection was kept open")
                .map(|_| ())
        });
        let results = std::sync::Mutex::new(Vec::new());
        join_all(silent.map(|one| async {
            let result = one.await;
            crate::lock(&results).push(result);
        }))
        .await;
        let results = std::mem::take(&mut *crate::lock(&results));
        results.into_iter().collect::<Result<()>>()?;
        self.somebody_gets_in().await
    }

    async fn bad_handshakes(&self, rng: &mut Rng) -> Result<()> {
        for which in 0..7 {
            let wire = self.reach_the_door().await?;
            let mut wire = wire;
            let send = &mut wire.send;
            // The host may close before everything is written; that is fine.
            let _ = match which {
                0 => {
                    let noise: Vec<u8> = (0..2_000).map(|_| rng.byte()).collect();
                    send.write_all(&noise).await.map_err(anyhow::Error::from)
                }
                // Claims 4 GiB.
                1 => send
                    .write_all(&[0xff; 64])
                    .await
                    .map_err(anyhow::Error::from),
                // Claims 100 bytes, sends 10 and ends.
                2 => {
                    let sent = send.write_all(&[100, 0, 0, 0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10]);
                    let sent = sent.await.map_err(anyhow::Error::from);
                    let _ = send.finish();
                    sent
                }
                3 => send.write_all(&[0; 4]).await.map_err(anyhow::Error::from),
                // Skips the proof.
                4 => {
                    write(
                        send,
                        FrameKind::Handshake,
                        &HandshakeMsg::Confirm { mac: [7; 32] },
                    )
                    .await
                }
                // Pretends to be the host's side.
                5 => {
                    let msg = HandshakeMsg::Refused(RefuseReason::RoomFull);
                    write(send, FrameKind::Handshake, &msg).await
                }
                // Already behaves like a member.
                _ => {
                    let _ = wire.open(StreamOpen::Sync).await;
                    let hello = ControlMsg::PeerStats(Default::default());
                    write(&mut wire.send, FrameKind::Control, &hello).await
                }
            };
            let closed = timeout(HANDSHAKE_TIME + MARGIN, wire.conn.closed()).await;
            closed.with_context(|| format!("bad first message {which} was tolerated"))?;
        }
        let members = self.host()?.room().context("no room")?.roster();
        ensure!(
            members.len() <= self.nodes.len() + 1,
            "a stranger is in the room"
        );
        Ok(())
    }

    async fn come_uninvited(&self) -> Result<()> {
        let identity = Arc::new(DeviceIdentity::generate()?.0);
        let give_up = Instant::now() + LIMIT;
        while Instant::now() < give_up {
            match self.try_to_enter(self.address(), &identity).await {
                Ok(Answer::Refused(RefuseReason::DeniedByHost)) => return Ok(()),
                Ok(Answer::Refused(other)) => bail!("refused as {other:?}"),
                Ok(Answer::In(..)) => bail!("the host was not asked"),
                Err(_) => sleep(Duration::from_millis(100)).await,
            }
        }
        bail!("the request was never answered")
    }

    async fn reach_the_door(&self) -> Result<Wire> {
        let give_up = Instant::now() + LIMIT;
        loop {
            match Wire::connect(self.address(), self.port).await {
                Ok(wire) => return Ok(wire),
                Err(error) if Instant::now() >= give_up => return Err(error),
                Err(_) => sleep(Duration::from_millis(100)).await,
            }
        }
    }

    async fn somebody_gets_in(&self) -> Result<()> {
        let entered = self.insider(Role::Inspector).await;
        entered
            .map(|_| ())
            .context("an honest newcomer was kept out")
    }
}
