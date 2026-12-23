//! QUIC settings, and the numbers we close connections with.

use crate::NetError;
use crate::config::NetLimits;
use mixerlink_crypto::handshake::{ChannelBinding, EXPORTER_LABEL};
use mixerlink_crypto::tls;
use mixerlink_proto::control::{GoodbyeReason, RefuseReason};
use quinn::crypto::rustls::{QuicClientConfig, QuicServerConfig};
use quinn::{
    ClientConfig, Connection, ConnectionError, IdleTimeout, ServerConfig, TransportConfig,
    TransportErrorCode, VarInt,
};
use rustls::pki_types::CertificateDer;
use std::sync::Arc;
use std::time::Duration;

const IDLE_TIMEOUT_MS: u32 = 10_000;
const KEEP_ALIVE: Duration = Duration::from_secs(2);
/// Four file chunks may be on their way per stream.
const STREAM_WINDOW: u32 = 1024 * 1024;
/// Enough for the small handshake frames of somebody we do not trust yet.
const HANDSHAKE_WINDOW: u32 = 64 * 1024;
/// Manifests arriving at the same time.
const UNI_STREAMS: u32 = 4;

/// Higher goes first. Live edits must never wait behind a file.
pub(crate) const PRIORITY_LIVE: i32 = 10;
pub(crate) const PRIORITY_MANIFEST: i32 = 5;
pub(crate) const PRIORITY_BULK: i32 = 0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Side {
    Host,
    Joiner,
}

impl Side {
    /// Two-way streams the other side may have open after admission.
    fn incoming_bidi(self, limits: &NetLimits) -> u32 {
        let live = match self {
            Self::Host => 2, // control and sync
            Self::Joiner => 0,
        };
        u32::from(limits.bulk_streams).saturating_add(live)
    }
}

fn transport(side: Side, limits: &NetLimits) -> Arc<TransportConfig> {
    let mut t = TransportConfig::default();
    // Before admission: only the joiner's single handshake stream and a small window.
    let bidi = match side {
        Side::Host => 1u32,
        Side::Joiner => 0,
    };
    t.max_concurrent_bidi_streams(bidi.into())
        .max_concurrent_uni_streams(0u32.into())
        .stream_receive_window(STREAM_WINDOW.into())
        .receive_window(HANDSHAKE_WINDOW.into())
        // All streams together fit, so a full file stream cannot block a fader move.
        .send_window(u64::from(full_window(side, limits)).saturating_mul(2))
        .max_idle_timeout(Some(IdleTimeout::from(VarInt::from_u32(IDLE_TIMEOUT_MS))))
        .keep_alive_interval(Some(KEEP_ALIVE))
        .datagram_receive_buffer_size(None);
    Arc::new(t)
}

/// Room for every allowed stream to be full at the same time.
fn full_window(side: Side, limits: &NetLimits) -> u32 {
    side.incoming_bidi(limits)
        .saturating_add(UNI_STREAMS)
        .saturating_mul(STREAM_WINDOW)
}

/// Raises the limits once the other side has been admitted.
pub(crate) fn open_up(conn: &Connection, side: Side, limits: &NetLimits) {
    conn.set_receive_window(full_window(side, limits).into());
    conn.set_max_concurrent_bi_streams(side.incoming_bidi(limits).into());
    conn.set_max_concurrent_uni_streams(UNI_STREAMS.into());
}

pub(crate) fn server_config(
    tls: rustls::ServerConfig,
    limits: &NetLimits,
) -> Result<ServerConfig, NetError> {
    let crypto = QuicServerConfig::try_from(tls).map_err(|_| NetError::Setup)?;
    let mut config = ServerConfig::with_crypto(Arc::new(crypto));
    config
        .transport_config(transport(Side::Host, limits))
        // An address change is handled by joining again.
        .migration(false)
        .max_incoming(64)
        .incoming_buffer_size(16 * 1024)
        .incoming_buffer_size_total(1024 * 1024);
    Ok(config)
}

pub(crate) fn client_config(
    tls: rustls::ClientConfig,
    limits: &NetLimits,
) -> Result<ClientConfig, NetError> {
    let crypto = QuicClientConfig::try_from(tls).map_err(|_| NetError::Setup)?;
    let mut config = ClientConfig::new(Arc::new(crypto));
    config.transport_config(transport(Side::Joiner, limits));
    Ok(config)
}

/// The values that tie the room-code proof to this TLS session.
pub(crate) fn channel_binding(
    conn: &Connection,
    side: Side,
    own_cert: [u8; 32],
) -> Result<ChannelBinding, NetError> {
    let mut exporter = [0u8; 32];
    conn.export_keying_material(&mut exporter, EXPORTER_LABEL, b"")
        .map_err(|_| NetError::Setup)?;
    let certs = conn
        .peer_identity()
        .and_then(|any| any.downcast::<Vec<CertificateDer<'static>>>().ok())
        .ok_or(NetError::Setup)?;
    let [cert] = certs.as_slice() else {
        return Err(NetError::Setup);
    };
    let peer_cert = tls::fingerprint(cert);
    let (joiner_cert, host_cert) = match side {
        Side::Host => (peer_cert, own_cert),
        Side::Joiner => (own_cert, peer_cert),
    };
    Ok(ChannelBinding {
        exporter,
        joiner_cert,
        host_cert,
    })
}

// The reason also travels in the QUIC close frame, in case the last message is lost.

pub(crate) fn goodbye_code(reason: Option<GoodbyeReason>) -> VarInt {
    VarInt::from_u32(match reason {
        None => 0,
        Some(GoodbyeReason::Left) => 0x10,
        Some(GoodbyeReason::RoomClosed) => 0x11,
        Some(GoodbyeReason::Kicked) => 0x12,
        Some(GoodbyeReason::Banned) => 0x13,
        Some(GoodbyeReason::RateLimited) => 0x14,
        Some(GoodbyeReason::ProtocolError) => 0x15,
    })
}

pub(crate) fn refuse_code(reason: RefuseReason) -> VarInt {
    VarInt::from_u32(match reason {
        RefuseReason::Version => 0x20,
        RefuseReason::Auth => 0x21,
        RefuseReason::LockedOut => 0x22,
        RefuseReason::RoomFull => 0x23,
        RefuseReason::Banned => 0x24,
        RefuseReason::DeniedByHost => 0x25,
        RefuseReason::Timeout => 0x26,
    })
}

fn application_code(error: &ConnectionError) -> Option<u64> {
    match error {
        ConnectionError::ApplicationClosed(close) => Some(close.error_code.into_inner()),
        _ => None,
    }
}

pub(crate) fn goodbye_from(error: &ConnectionError) -> Option<GoodbyeReason> {
    Some(match application_code(error)? {
        0x10 => GoodbyeReason::Left,
        0x11 => GoodbyeReason::RoomClosed,
        0x12 => GoodbyeReason::Kicked,
        0x13 => GoodbyeReason::Banned,
        0x14 => GoodbyeReason::RateLimited,
        0x15 => GoodbyeReason::ProtocolError,
        _ => return None,
    })
}

pub(crate) fn refusal_from(error: &ConnectionError) -> Option<RefuseReason> {
    if let ConnectionError::ConnectionClosed(close) = error {
        // The host turned us away before looking at us: locked out or overloaded.
        return (close.error_code == TransportErrorCode::CONNECTION_REFUSED)
            .then_some(RefuseReason::LockedOut);
    }
    Some(match application_code(error)? {
        0x20 => RefuseReason::Version,
        0x21 => RefuseReason::Auth,
        0x22 => RefuseReason::LockedOut,
        0x23 => RefuseReason::RoomFull,
        0x24 => RefuseReason::Banned,
        0x25 => RefuseReason::DeniedByHost,
        0x26 => RefuseReason::Timeout,
        _ => return None,
    })
}
