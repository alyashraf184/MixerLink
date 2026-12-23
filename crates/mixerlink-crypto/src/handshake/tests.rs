use super::*;
use mixerlink_proto::invite::RoomCode;

const ROOM: RoomId = RoomId([7; 16]);

fn code(text: &str) -> SecretCode {
    SecretCode::new(RoomCode::parse(text).unwrap())
}

fn good_code() -> SecretCode {
    code("K7QF-9M2X-TR4B")
}

fn binding() -> ChannelBinding {
    ChannelBinding {
        exporter: [1; 32],
        joiner_cert: [2; 32],
        host_cert: [3; 32],
    }
}

fn local(name: &str) -> LocalIdentity {
    LocalIdentity {
        identity: Arc::new(DeviceIdentity::generate().unwrap().0),
        name: DisplayName::clean(name),
    }
}

fn pair() -> (Joiner, HandshakeMsg, Host) {
    pair_with(binding(), binding(), &good_code())
}

fn pair_with(
    joiner: ChannelBinding,
    host: ChannelBinding,
    joiner_code: &SecretCode,
) -> (Joiner, HandshakeMsg, Host) {
    let (j, hello) = Joiner::start(joiner_code, joiner, local("Joiner")).unwrap();
    (j, hello, Host::new(&good_code(), host, local("Host"), ROOM))
}

fn reply(step: Result<Step, CryptoError>) -> HandshakeMsg {
    match step.unwrap() {
        Step::Reply(msg) => msg,
        Step::Done { .. } => panic!("finished too early"),
    }
}

/// Result of the host checking the joiner's proof.
fn proof_result(mut j: Joiner, hello: HandshakeMsg, mut h: Host) -> Result<Step, CryptoError> {
    let hello_reply = reply(h.on_message(hello));
    h.on_message(reply(j.on_message(hello_reply)))
}

#[test]
fn happy_path() {
    let (mut j, hello, mut h) = pair();
    let hello_reply = reply(h.on_message(hello));
    let confirm = reply(j.on_message(hello_reply));
    let confirm_reply = reply(h.on_message(confirm));
    let identity = reply(j.on_message(confirm_reply));
    let Step::Done {
        reply: Some(host_identity),
        peer,
        room,
    } = h.on_message(identity).unwrap()
    else {
        panic!("host is not done");
    };
    assert_eq!((peer.device, room), (j.local.identity.device_id(), ROOM));
    assert_eq!(peer.name.as_str(), "Joiner");
    let Step::Done {
        reply: None,
        peer,
        room,
    } = j.on_message(host_identity).unwrap()
    else {
        panic!("joiner is not done");
    };
    assert_eq!((peer.device, room), (h.local.identity.device_id(), ROOM));
    assert_eq!(peer.name.as_str(), "Host");
}

#[test]
fn wrong_code() {
    let (j, hello, h) = pair_with(binding(), binding(), &code("K7QF-9M2X-TR4C"));
    assert_eq!(
        proof_result(j, hello, h).unwrap_err(),
        CryptoError::WrongCode
    );
}

#[test]
fn man_in_the_middle_has_another_exporter() {
    let mut other = binding();
    other.exporter = [9; 32];
    let (j, hello, h) = pair_with(other, binding(), &good_code());
    assert_eq!(
        proof_result(j, hello, h).unwrap_err(),
        CryptoError::WrongCode
    );
}

#[test]
fn swapped_or_replaced_certificates() {
    let swapped = ChannelBinding {
        exporter: [1; 32],
        joiner_cert: [3; 32],
        host_cert: [2; 32],
    };
    let mut replaced = binding();
    replaced.host_cert = [4; 32];
    for other in [swapped, replaced] {
        let (j, hello, h) = pair_with(other, binding(), &good_code());
        assert_eq!(
            proof_result(j, hello, h).unwrap_err(),
            CryptoError::WrongCode
        );
    }
}

#[test]
fn echoing_our_own_pake_message_fails() {
    // Attacker plays host and mirrors what the joiner sent.
    let (mut j, hello, _) = pair();
    let HandshakeMsg::Hello { nonce, pake, .. } = hello else {
        panic!("not a hello");
    };
    let mirrored = HandshakeMsg::HelloReply {
        version: PROTOCOL_VERSION,
        room: ROOM,
        nonce,
        pake: pake.clone(),
    };
    assert_eq!(j.on_message(mirrored).unwrap_err(), CryptoError::WrongCode);

    // Same trick, but with the side marker corrected to look like a host's message.
    let (mut j, hello, _) = pair();
    let HandshakeMsg::Hello { nonce, pake, .. } = hello else {
        panic!("not a hello");
    };
    let mut bytes = pake.into_vec();
    bytes[0] = b'B';
    let mirrored = HandshakeMsg::HelloReply {
        version: PROTOCOL_VERSION,
        room: ROOM,
        nonce,
        pake: List::new(bytes).unwrap(),
    };
    let HandshakeMsg::Confirm { mac } = reply(j.on_message(mirrored)) else {
        panic!("not a confirm");
    };
    assert_eq!(
        j.on_message(HandshakeMsg::ConfirmReply { mac })
            .unwrap_err(),
        CryptoError::WrongCode
    );
}

#[test]
fn echoing_our_own_proof_fails() {
    let (mut j, hello, mut h) = pair();
    let hello_reply = reply(h.on_message(hello));
    let HandshakeMsg::Confirm { mac } = reply(j.on_message(hello_reply)) else {
        panic!("not a confirm");
    };
    assert_eq!(
        j.on_message(HandshakeMsg::ConfirmReply { mac })
            .unwrap_err(),
        CryptoError::WrongCode
    );
}

#[test]
fn echoing_our_own_identity_fails() {
    let (mut j, hello, mut h) = pair();
    let hello_reply = reply(h.on_message(hello));
    let confirm = reply(j.on_message(hello_reply));
    let confirm_reply = reply(h.on_message(confirm));
    let identity = reply(j.on_message(confirm_reply));
    assert_eq!(
        j.on_message(identity).unwrap_err(),
        CryptoError::BadIdentity
    );
}

#[test]
fn tampered_hello_fields() {
    let tamper: [fn(&mut HandshakeMsg); 3] = [
        |m| {
            if let HandshakeMsg::HelloReply { nonce, .. } = m {
                nonce[0] ^= 1;
            }
        },
        |m| {
            if let HandshakeMsg::HelloReply { room, .. } = m {
                room.0[0] ^= 1;
            }
        },
        |m| {
            if let HandshakeMsg::Hello { nonce, .. } = m {
                nonce[31] ^= 1;
            }
        },
    ];
    for change in tamper {
        let (mut j, mut hello, mut h) = pair();
        change(&mut hello);
        let mut hello_reply = reply(h.on_message(hello));
        change(&mut hello_reply);
        let confirm = reply(j.on_message(hello_reply));
        assert_eq!(h.on_message(confirm).unwrap_err(), CryptoError::WrongCode);
    }
}

#[test]
fn tampered_identity() {
    let tamper: [fn(&mut HandshakeMsg); 2] = [
        |m| {
            if let HandshakeMsg::Identity { signature, .. } = m {
                let mut bytes = signature.to_vec();
                bytes[5] ^= 1;
                *signature = List::new(bytes).unwrap();
            }
        },
        // Claiming somebody else's device key.
        |m| {
            if let HandshakeMsg::Identity { public_key, .. } = m {
                *public_key = DeviceIdentity::generate().unwrap().0.public_key();
            }
        },
    ];
    for change in tamper {
        let (mut j, hello, mut h) = pair();
        let hello_reply = reply(h.on_message(hello));
        let confirm = reply(j.on_message(hello_reply));
        let confirm_reply = reply(h.on_message(confirm));
        let mut identity = reply(j.on_message(confirm_reply));
        change(&mut identity);
        assert_eq!(
            h.on_message(identity).unwrap_err(),
            CryptoError::BadIdentity
        );
    }
}

#[test]
fn replayed_confirm() {
    // Recorded from one session, replayed in another: fresh nonces make it useless.
    let (mut j, hello, mut h) = pair();
    let hello_reply = reply(h.on_message(hello.clone()));
    let recorded = reply(j.on_message(hello_reply));
    let mut second = Host::new(&good_code(), binding(), local("Host"), ROOM);
    second.on_message(hello).unwrap();
    assert_eq!(
        second.on_message(recorded.clone()).unwrap_err(),
        CryptoError::WrongCode
    );

    // Sent twice in the same session.
    h.on_message(recorded.clone()).unwrap();
    assert_eq!(h.on_message(recorded).unwrap_err(), CryptoError::OutOfOrder);
}

#[test]
fn skipping_the_proof() {
    let (mut j, hello, mut h) = pair();
    let hello_reply = reply(h.on_message(hello));
    j.on_message(hello_reply).unwrap();
    let identity = local("Mallory")
        .message(LABEL_IDENTITY_JOINER, &[0; 32])
        .unwrap();
    assert_eq!(
        h.on_message(identity.clone()).unwrap_err(),
        CryptoError::OutOfOrder
    );
    assert_eq!(j.on_message(identity).unwrap_err(), CryptoError::OutOfOrder);
}

#[test]
fn one_guess_only() {
    let (mut j, hello, mut h) = pair();
    let hello_reply = reply(h.on_message(hello));
    let right = reply(j.on_message(hello_reply));
    h.on_message(HandshakeMsg::Confirm { mac: [0; 32] })
        .unwrap_err();
    assert_eq!(h.on_message(right).unwrap_err(), CryptoError::OutOfOrder);
}

#[test]
fn other_version_is_named() {
    let (_, hello, mut h) = pair();
    let HandshakeMsg::Hello { nonce, pake, .. } = hello else {
        panic!("not a hello");
    };
    let newer = HandshakeMsg::Hello {
        version: 2,
        nonce,
        pake,
    };
    assert_eq!(h.on_message(newer).unwrap_err(), CryptoError::Version(2));
}

#[test]
fn garbage_pake_message() {
    for bytes in [vec![], vec![0x41; 5], vec![0x41; 64], vec![0xff; 33]] {
        let mut h = Host::new(&good_code(), binding(), local("Host"), ROOM);
        let hello = HandshakeMsg::Hello {
            version: PROTOCOL_VERSION,
            nonce: [0; 32],
            pake: List::new(bytes).unwrap(),
        };
        // Either refused at once, or the "shared" secret is useless.
        if h.on_message(hello).is_ok() {
            h.on_message(HandshakeMsg::Confirm { mac: [0; 32] })
                .unwrap_err();
        }
    }
}

/// Recomputes the key schedule the long way, straight from docs/PROTOCOL.md, so an
/// accidental change to labels or order is caught.
#[test]
fn key_schedule_matches_the_document() {
    let binding = binding();
    let transcript = Transcript {
        binding: &binding,
        room: ROOM,
        joiner_nonce: &[4; 32],
        host_nonce: &[5; 32],
        pake_joiner: &[6; 33],
        pake_host: &[8; 33],
    }
    .hash()
    .unwrap();
    let mut bytes = Vec::new();
    let mut lp = |x: &[u8]| {
        bytes.extend_from_slice(&(x.len() as u32).to_le_bytes());
        bytes.extend_from_slice(x);
    };
    lp(b"mixerlink/1 handshake");
    lp(&[1, 0]);
    lp(&[1; 32]);
    lp(&[2; 32]);
    lp(&[3; 32]);
    lp(&[7; 16]);
    lp(&[4; 32]);
    lp(&[5; 32]);
    lp(&[6; 33]);
    lp(&[8; 33]);
    assert_eq!(transcript, sha256(&bytes));

    let mac = |key: &[u8], data: &[u8]| {
        hmac::sign(&hmac::Key::new(hmac::HMAC_SHA256, key), data)
            .as_ref()
            .to_vec()
    };
    let shared = Zeroizing::new(vec![42u8; 32]);
    let keys = ConfirmKeys::derive(&shared, transcript).unwrap();
    // HKDF (RFC 5869) with one output block.
    let prk = mac(&transcript, &shared);
    let joiner = mac(&prk, b"mixerlink/1 confirm joiner\x01");
    let host = mac(&prk, b"mixerlink/1 confirm host\x01");
    assert_eq!(
        keys.mac(&keys.joiner).unwrap().to_vec(),
        mac(&joiner, &transcript)
    );
    assert_eq!(
        keys.mac(&keys.host).unwrap().to_vec(),
        mac(&host, &transcript)
    );
}

#[test]
fn nothing_secret_in_debug_output() {
    let (j, _, h) = pair();
    let text = format!("{j:?} {h:?} {:?} {:?}", good_code(), binding());
    assert!(!text.contains("K7QF") && !text.contains("1, 1"));
}
