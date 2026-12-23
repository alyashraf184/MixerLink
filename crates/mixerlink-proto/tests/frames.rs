#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use mixerlink_proto::bulk::*;
use mixerlink_proto::codec::*;
use mixerlink_proto::control::*;
use mixerlink_proto::daw::*;
use mixerlink_proto::hlc::Hlc;
use mixerlink_proto::manifest::SetupManifest;
use mixerlink_proto::path_rules::SafeRelPath;
use mixerlink_proto::sync_msg::*;
use mixerlink_proto::*;
use proptest::prelude::*;

fn op(value: ParamValue) -> SyncOp {
    SyncOp {
        id: OpId {
            origin: PeerId([1; 16]),
            seq: 1,
        },
        hlc: Hlc {
            wall_ms: 5,
            counter: 0,
        },
        key: ParamKey::Mixer {
            track: 1,
            param: MixerParam::Volume,
        },
        value,
        guard: 0,
    }
}

fn body(frame: &[u8]) -> &[u8] {
    &frame[4..]
}

#[test]
fn header_is_checked_before_reading_the_body() {
    assert!(check_header(FrameKind::Control, u32::MAX.to_le_bytes()).is_err());
    assert!(check_header(FrameKind::Handshake, 4097u32.to_le_bytes()).is_err());
    assert!(check_header(FrameKind::Handshake, 0u32.to_le_bytes()).is_err());
    assert_eq!(
        check_header(FrameKind::Handshake, 4096u32.to_le_bytes()),
        Ok(4096)
    );
}

#[test]
fn sync_op_round_trip_and_bad_values() {
    let good = SyncMsg::Ops(List::new(vec![op(ParamValue::Float(0.5))]).unwrap());
    let frame = encode_frame(FrameKind::Sync, &good).unwrap();
    assert_eq!(
        decode_body::<SyncMsg>(FrameKind::Sync, body(&frame)).unwrap(),
        good
    );
    for bad in [
        ParamValue::Float(f32::NAN),
        ParamValue::Float(2.0),
        ParamValue::Bool(true),
    ] {
        let msg = SyncMsg::Ops(List::new(vec![op(bad)]).unwrap());
        let frame = encode_frame(FrameKind::Sync, &msg).unwrap();
        assert!(decode_body::<SyncMsg>(FrameKind::Sync, body(&frame)).is_err());
    }
}

#[test]
fn trailing_bytes_are_refused() {
    let mut frame = encode_frame(FrameKind::Sync, &SyncMsg::SnapshotEnd).unwrap();
    frame.push(0);
    assert_eq!(
        decode_body::<SyncMsg>(FrameKind::Sync, body(&frame)),
        Err(ProtoError::TrailingBytes)
    );
}

#[test]
fn offers_must_match_their_kind() {
    let offer = |kind, path: &str, size| {
        ControlMsg::Offer(FileOffer {
            id: OfferId([1; 16]),
            owner: PeerId([1; 16]),
            kind,
            path: SafeRelPath::parse(path).unwrap(),
            size,
            hash: ContentHash([0; 32]),
            note: Text::default(),
            fl_version: None,
            created_unix_ms: 0,
        })
    };
    assert!(offer(OfferKind::Checkpoint, "a.flp", 1).validate().is_ok());
    assert!(offer(OfferKind::Checkpoint, "a.wav", 1).validate().is_err());
    assert!(offer(OfferKind::Sample, "a.flp", 1).validate().is_err());
    assert!(offer(OfferKind::Sample, "a.wav", 0).validate().is_err());
    assert!(
        offer(OfferKind::Sample, "a.wav", u64::MAX)
            .validate()
            .is_err()
    );
}

#[test]
fn largest_bulk_messages_fit_their_frame() {
    let chunk = BulkMsg::Chunk {
        index: u32::MAX,
        data: ChunkData(vec![0xFF; limits::CHUNK_SIZE]),
    };
    let frame = encode_frame(FrameKind::Bulk, &chunk).unwrap();
    assert_eq!(
        decode_body::<BulkMsg>(FrameKind::Bulk, body(&frame)).unwrap(),
        chunk
    );
    let hashes = List::new(vec![ContentHash([255; 32]); limits::MAX_CHUNKS]).unwrap();
    let header = BulkMsg::Header {
        size: limits::MAX_FILE_BYTES,
        hash: ContentHash([1; 32]),
        chunk_hashes: hashes,
    };
    let frame = encode_frame(FrameKind::Bulk, &header).unwrap();
    assert!(decode_body::<BulkMsg>(FrameKind::Bulk, body(&frame)).is_ok());
}

#[test]
fn chunk_maths() {
    let c = limits::CHUNK_SIZE as u64;
    assert_eq!(
        (chunk_count(1), chunk_count(c), chunk_count(c + 1)),
        (1, 1, 2)
    );
    assert_eq!(chunk_len(c + 1, 1), Some(1));
    assert_eq!(chunk_len(c, 1), None);
    assert!(
        BulkMsg::Want(List::new(vec![(0, 2), (1, 1)]).unwrap())
            .validate()
            .is_err()
    );
    assert!(
        BulkMsg::Want(List::new(vec![(u32::MAX, 2)]).unwrap())
            .validate()
            .is_err()
    );
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(2000))]
    #[test]
    fn random_bytes_never_panic(data in proptest::collection::vec(any::<u8>(), 0..512)) {
        let _ = decode_body::<HandshakeMsg>(FrameKind::Handshake, &data);
        let _ = decode_body::<ControlMsg>(FrameKind::Control, &data);
        let _ = decode_body::<SyncMsg>(FrameKind::Sync, &data);
        let _ = decode_body::<SetupManifest>(FrameKind::Manifest, &data);
        let _ = decode_body::<BulkMsg>(FrameKind::Bulk, &data);
        let _ = decode_body::<StreamOpen>(FrameKind::Control, &data);
    }
}
