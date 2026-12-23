//! Turns technical results into sentences for the user.

use mixerlink_net::NetError;
use mixerlink_proto::control::{GoodbyeReason, RefuseReason};
use mixerlink_proto::daw::{MixerParam, ParamKey, ParamValue, TransportParam};
use std::io::ErrorKind;

pub(crate) const fn refused(reason: RefuseReason) -> &'static str {
    match reason {
        RefuseReason::Version => {
            "The host uses a different MixerLink version. Everybody needs the same one."
        }
        RefuseReason::Auth => {
            "The room code is wrong. Compare it with the host's code; every new room has a new one."
        }
        RefuseReason::LockedOut => {
            "The host's MixerLink is not letting this PC in for a while, because of too many wrong room codes or too many messages. Wait a few minutes, then try again."
        }
        RefuseReason::RoomFull => "The room is full.",
        RefuseReason::Banned => "The host has banned this PC from their rooms.",
        RefuseReason::DeniedByHost => {
            "The host did not let you in. If that was a mistake, talk to them and ask again in a few minutes."
        }
        RefuseReason::Timeout => "The host did not answer in time. Ask them, then try again.",
    }
}

pub(crate) fn join_error(error: &NetError) -> String {
    match error {
        NetError::Refused(reason) => refused(*reason).to_owned(),
        NetError::HostNotProven => {
            "Whoever answered at that address does not know this room code. Check the address and the code."
                .to_owned()
        }
        NetError::DifferentHost => {
            "A different PC answered in place of the host. It knows the room code, so it may be somebody who was in the room and now pretends to be the host. Ask the host for a new invite before you join again."
                .to_owned()
        }
        NetError::Unreachable | NetError::Timeout | NetError::Closed => {
            "Nobody answered. Check that the host's room is open, that both PCs are on the same network, and that the host's firewall lets MixerLink through."
                .to_owned()
        }
        NetError::NoAddress => "The invite contains no usable address.".to_owned(),
        NetError::Protocol(_) => {
            "The other side does not seem to be a compatible MixerLink.".to_owned()
        }
        other => format!("Joining failed: {other}."),
    }
}

pub(crate) fn host_error(error: &NetError, port: u16) -> String {
    match error {
        NetError::Bind(ErrorKind::AddrInUse) => format!(
            "Port {port} is already used by another program, perhaps a second MixerLink. Close it, or choose another port in the settings."
        ),
        NetError::Bind(ErrorKind::PermissionDenied) => {
            format!("Windows does not allow port {port}. Choose another port in the settings.")
        }
        NetError::Bind(ErrorKind::AddrNotAvailable) => {
            "This PC does not have the network address the room should use.".to_owned()
        }
        other => format!("The room could not be opened: {other}."),
    }
}

/// Why we are no longer in somebody else's room.
pub(crate) const fn ended(reason: Option<GoodbyeReason>) -> &'static str {
    match reason {
        Some(GoodbyeReason::RoomClosed) => "The host closed the room.",
        Some(GoodbyeReason::Kicked) => "The host removed you from the room.",
        Some(GoodbyeReason::Banned) => "The host banned this PC.",
        Some(GoodbyeReason::RateLimited) => {
            "The connection was too slow or too busy, so the host ended it. Join again."
        }
        Some(GoodbyeReason::ProtocolError) => {
            "The connection ended because of a message that made no sense. Check that everybody has the same MixerLink version."
        }
        Some(GoodbyeReason::Left) => {
            "You joined this room from another MixerLink on this PC, so this one left."
        }
        None => "The connection to the host was lost.",
    }
}

/// How a participant went away, for `Kit ...`.
pub(crate) const fn went_away(reason: Option<GoodbyeReason>) -> &'static str {
    match reason {
        Some(GoodbyeReason::Kicked) => "was removed from the room",
        Some(GoodbyeReason::Banned) => "was banned",
        Some(GoodbyeReason::RateLimited) => "was disconnected: too slow or too many messages",
        Some(GoodbyeReason::ProtocolError) => "was disconnected: a message made no sense",
        Some(GoodbyeReason::Left | GoodbyeReason::RoomClosed) => "left",
        None => "lost the connection",
    }
}

/// `80 %` instead of `0.800`.
pub(crate) fn value(key: &ParamKey, value: &ParamValue) -> String {
    let ParamValue::Float(v) = value else {
        return value.to_string();
    };
    match key {
        ParamKey::Transport(TransportParam::Tempo) => format!("{v:.1} BPM"),
        ParamKey::Mixer {
            param: MixerParam::Pan,
            ..
        }
        | ParamKey::Channel {
            param: mixerlink_proto::daw::ChannelParam::Pan,
            ..
        } => match v * 100.0 {
            p if p.abs() < 0.5 => "centre".to_owned(),
            p if p < 0.0 => format!("{:.0} % left", -p),
            p => format!("{p:.0} % right"),
        },
        _ => format!("{:.0} %", v * 100.0),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn values_read_naturally() {
        let mixer = |param| ParamKey::Mixer { track: 1, param };
        let show = |key: ParamKey, v| value(&key, &ParamValue::Float(v));
        assert_eq!(show(mixer(MixerParam::Volume), 0.8), "80 %");
        assert_eq!(show(mixer(MixerParam::Pan), -0.25), "25 % left");
        assert_eq!(show(mixer(MixerParam::Pan), 0.0), "centre");
        let tempo = ParamKey::Transport(TransportParam::Tempo);
        assert_eq!(show(tempo, 128.0), "128.0 BPM");
        assert_eq!(value(&tempo, &ParamValue::Bool(true)), "on");
    }
}
