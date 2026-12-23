//! A hand-made client that can send what the real program never would.
//!
//! It only ever connects to `127.0.0.1`. The attackers *come from* other loopback addresses
//! (`127.x.y.z`), because the host locks out addresses after wrong codes.

use anyhow::{Context, Result, anyhow, bail};
use mixerlink_crypto::handshake::{ChannelBinding, EXPORTER_LABEL, Joiner, LocalIdentity, Step};
use mixerlink_crypto::{DeviceIdentity, SecretCode, tls};
use mixerlink_proto::PeerId;
use mixerlink_proto::codec::{FrameKind, Validate, check_header, decode_body, encode_frame};
use mixerlink_proto::control::{DisplayName, HandshakeMsg, RefuseReason, StreamOpen};
use mixerlink_proto::invite::RoomCode;
use mixerlink_proto::sync_msg::SyncMsg;
use quinn::crypto::rustls::QuicClientConfig;
use quinn::{Connection, ConnectionError, Endpoint, RecvStream, SendStream};
use rustls::pki_types::CertificateDer;
use serde::Serialize;
use serde::de::DeserializeOwned;
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;
use tokio::time::timeout;

/// Longer than anything the host may take. Reached only when something is broken.
const PATIENCE: Duration = Duration::from_secs(15);

pub(super) const RATE_LIMITED: u64 = 0x14;
pub(super) const PROTOCOL_ERROR: u64 = 0x15;

pub(super) struct Wire {
    pub conn: Connection,
    pub send: SendStream,
    pub recv: RecvStream,
    own_cert: [u8; 32],
    _endpoint: Endpoint,
}

pub(super) enum Answer {
    In(Box<Wire>, PeerId),
    Refused(RefuseReason),
}

pub(super) async fn write<T: Serialize>(
    send: &mut SendStream,
    kind: FrameKind,
    msg: &T,
) -> Result<()> {
    send.write_all(&encode_frame(kind, msg)?).await?;
    Ok(())
}

pub(super) async fn read<T: DeserializeOwned + Validate>(
    recv: &mut RecvStream,
    kind: FrameKind,
) -> Result<T> {
    let reading = async {
        let mut header = [0u8; 4];
        recv.read_exact(&mut header).await?;
        let mut body = vec![0u8; check_header(kind, header)?];
        recv.read_exact(&mut body).await?;
        Ok(decode_body(kind, &body)?)
    };
    timeout(PATIENCE, reading)
        .await
        .context("the host did not answer")?
}

impl Wire {
    /// Encrypted connection without any proof. Fails when the door is closed for `from`.
    pub async fn connect(from: Ipv4Addr, port: u16) -> Result<Self> {
        let client = tls::client_config()?;
        let mut endpoint = Endpoint::client(SocketAddr::from((from, 0)))?;
        let crypto = QuicClientConfig::try_from(client.config)?;
        endpoint.set_default_client_config(quinn::ClientConfig::new(Arc::new(crypto)));
        let host = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
        let connecting = endpoint.connect(host, tls::SERVER_NAME)?;
        let conn = timeout(PATIENCE, connecting)
            .await
            .context("the host did not answer")??;
        let (send, recv) = conn.open_bi().await?;
        Ok(Self {
            conn,
            send,
            recv,
            own_cert: client.fingerprint,
            _endpoint: endpoint,
        })
    }

    /// The real handshake, up to the host's decision.
    pub async fn enter(
        mut self,
        code: &RoomCode,
        identity: &Arc<DeviceIdentity>,
    ) -> Result<Answer> {
        let mut exporter = [0u8; 32];
        let exported = self
            .conn
            .export_keying_material(&mut exporter, EXPORTER_LABEL, b"");
        exported.map_err(|_| anyhow!("no key material"))?;
        let certs = self.conn.peer_identity().context("no certificate")?;
        let certs = certs
            .downcast::<Vec<CertificateDer<'static>>>()
            .map_err(|_| anyhow!("unknown certificate type"))?;
        let binding = ChannelBinding {
            exporter,
            joiner_cert: self.own_cert,
            host_cert: tls::fingerprint(certs.first().context("no certificate")?),
        };
        let local = LocalIdentity {
            identity: Arc::clone(identity),
            name: DisplayName::clean("Mallory"),
        };
        let (mut machine, hello) = Joiner::start(&SecretCode::new(code.clone()), binding, local)?;
        write(&mut self.send, FrameKind::Handshake, &hello).await?;
        loop {
            match read(&mut self.recv, FrameKind::Handshake).await? {
                HandshakeMsg::Refused(reason) => return Ok(Answer::Refused(reason)),
                HandshakeMsg::Pending => {}
                HandshakeMsg::Approved { your_id, .. } => {
                    return Ok(Answer::In(Box::new(self), your_id));
                }
                msg => {
                    if let Step::Reply(reply) = machine.on_message(msg)? {
                        write(&mut self.send, FrameKind::Handshake, &reply).await?;
                    }
                }
            }
        }
    }

    pub async fn open(&self, purpose: StreamOpen) -> Result<(SendStream, RecvStream)> {
        let (mut send, recv) = self.conn.open_bi().await?;
        write(&mut send, FrameKind::Handshake, &purpose).await?;
        Ok((send, recv))
    }

    /// Waits until the connection ends and returns why.
    pub async fn ended(&self) -> Result<ConnectionError> {
        let ended = timeout(PATIENCE, self.conn.closed()).await;
        ended.context("the host kept the connection open")
    }

    pub async fn must_end_with(&self, code: u64) -> Result<()> {
        match self.ended().await? {
            ConnectionError::ApplicationClosed(close) if close.error_code.into_inner() == code => {
                Ok(())
            }
            // QUIC sends its closing packet once, and a flood by another attacker can swallow
            // it. A reset says that the host no longer knows this connection. Silence says
            // the same, because the host sends a sign of life to everybody it still serves.
            ConnectionError::Reset | ConnectionError::TimedOut => Ok(()),
            other => bail!("the connection ended with \"{other:?}\" instead of code {code}"),
        }
    }
}

/// Asks for the room's state. When the answer is complete, everything that was sent on this
/// stream before has been dealt with.
pub(super) async fn wait_until_heard(send: &mut SendStream, recv: &mut RecvStream) -> Result<()> {
    write(send, FrameKind::Sync, &SyncMsg::SnapshotRequest).await?;
    while read::<SyncMsg>(recv, FrameKind::Sync).await? != SyncMsg::SnapshotEnd {}
    Ok(())
}
