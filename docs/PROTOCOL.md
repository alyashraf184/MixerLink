# MixerLink protocol, version 1

Two protocols: **network** (between computers) and **bridge** (between MixerLink and
the FL Studio script). Limits live in `crates/mixerlink-proto/src/limits.rs`.

## Network

### Transport

QUIC with TLS 1.3 only, ALPN `mixerlink/1`, no 0-RTT, no plaintext fallback. Both sides
present a fresh self-signed Ed25519 certificate. A certificate proves nothing by itself;
trust comes from the room code proof below, which is tied to the TLS session.

### Frames

`u32` little-endian length, then a postcard body. The length is checked before memory is
reserved; leftover bytes, unknown variants and out-of-range values end the connection.

| Kind | Limit |
|---|---|
| Handshake (before proof) | 4 KiB |
| Control, live sync | 64 KiB |
| Manifest | 4 MiB |
| Bulk | 1 MiB |

### Handshake

On the first two-way stream, opened by the joiner. Everything must finish in 10 s,
except waiting for the host's click (2 min).

| # | From | Message | Meaning |
|---|---|---|---|
| 1 | joiner | `Hello` | version, 32-byte nonce, SPAKE2 message A |
| 2 | host | `HelloReply` | version, room id, nonce, SPAKE2 message B |
| 3 | joiner | `Confirm` | HMAC: "I know the code" |
| 4 | host | `ConfirmReply` | HMAC: "so do I" (only if 3 was right) |
| 5 | joiner | `Identity` | device key, signature, display name |
| 6 | host | `Identity` | same |
| 7 | host | `Pending`, then `Approved` or `Refused` | the host's decision |

Cryptography, with `lp(x)` = 4-byte little-endian length + `x`:

```text
exporter   = TLS exporter, 32 bytes, label "EXPORTER-mixerlink-v1", empty context
K          = SPAKE2(Ed25519 group, password = 12 code characters,
                    idA = "mixerlink/1 joiner", idB = "mixerlink/1 host")
transcript = SHA-256( lp("mixerlink/1 handshake") lp(version LE) lp(exporter)
                      lp(SHA-256 joiner cert) lp(SHA-256 host cert) lp(room id)
                      lp(joiner nonce) lp(host nonce) lp(pake A) lp(pake B) )
prk        = HKDF-Extract(SHA-256, salt = transcript, ikm = K)
kJ, kH     = HKDF-Expand(prk, "mixerlink/1 confirm joiner" | "... host", 32)
Confirm    = HMAC-SHA-256(kJ, transcript)      ConfirmReply = HMAC-SHA-256(kH, transcript)
signature  = Ed25519(device key, "mixerlink/1 identity joiner" | "... host" || transcript)
```

Why this is safe on hostile Wi-Fi: somebody in the middle has two different TLS sessions,
so the two exporters differ and the HMACs do not match. The joiner proves itself first,
so a stranger learns nothing from a failed try and gets exactly one guess per connection.
MACs are compared in constant time.

Coming back: everybody who was in the room knows the code, so the code alone does not
prove who the host is. A returning joiner compares the room id (before message 3, so
before it says anything about itself) and the host's device key (message 6) with the ones
from last time, and leaves if one differs. An impostor who knows the room id therefore
still learns the joiner's device key and name, but gets nothing else.

### Limits at the door

"Address" means one IPv4 address or one IPv6 /64 network.

| What | Per address | All together |
|---|---|---|
| Connections without a proof | 3 | 32 |
| New connections | 3 /s, burst 10 | 20 /s, burst 40 |
| Requests waiting for the host's click | 2 | 8 |

* The first message must be complete after 4 s.
* 5 failures (wrong proof, or none in time) lock an address out for 30 s, doubling up to
  15 min. A successful proof clears the count.
* A denied device is refused (`DeniedByHost`) for 30 s without asking the host again,
  doubling up to 15 min with every further "no". Being let in clears it.
* When newcomers are turned away because of crowding, the host's app is told, at most
  once every 30 s.

### Streams after admission

| Stream | Opened by | Content |
|---|---|---|
| control | (continues the handshake stream) | `ControlMsg` both ways |
| sync | joiner, first frame `StreamOpen::Sync` | `SyncMsg` both ways |
| manifest | either, one-way, `StreamOpen::Manifest` | one `SetupManifest` |
| bulk | the side that wants a file, `StreamOpen::Bulk` | `BulkMsg` |

Separate streams mean a large project file never delays a fader move.

### Live sync

* `SyncOp` = id (origin, sequence number), hybrid clock, key, value, guard.
* **Order:** the higher `(hlc, origin)` wins for each key. Everyone applies the same rule,
  so everyone ends with the same value.
* **Wrong PC clocks:** original stamps are always compared as sent, so everyone agrees on the
  winner. Our own clock follows a fast peer by at most 60 s, and a local edit is always
  stamped later than the value it replaces, so a wrong clock cannot win forever. The host
  refuses stamps more than ten years ahead.
* Sequence numbers per origin must grow. Repeats are ignored.
* **Guard:** CRC-32 of the channel type and plugin at that position. The receiving script
  refuses an edit whose guard differs, so a knob move cannot land on another plugin.
* **Late join:** `SnapshotRequest` → `SnapshotBegin`, `SnapshotChunk`..., `SnapshotEnd`.
  The stream is ordered, so edits after `SnapshotEnd` are newer.
* The baseline a computer reads from FL Studio has clock `(1, n)` on the host (`n` grows with
  every project load) and `(0, 0)` elsewhere, so any real edit beats it and the host's
  project is the reference.
* The host forwards exactly the ops its own engine accepted, never the raw input.

### Rate limits per peer (host side)

| What | Sustained | Burst |
|---|---|---|
| Sync ops | 1 500 /s | 4 000 |
| Control messages | 20 /s | 60 |
| Manifests | 6 /min | 6 |
| Jam events | 500 /s | 1 000 |
| Snapshot requests | 30 /min | 10 |
| Opening bulk streams | 5 /s | 200 |
| Bulk streams | 4 open | – |

Going over: messages are dropped and counted; 10 s of continuous abuse disconnects.
The limits belong to the device for as long as the room is open, so leaving and coming
back does not refill them. After being disconnected for flooding, a device is refused
(`LockedOut`) for 10 s, doubling up to 15 min.

### Files

Requester: `StreamOpen::Bulk`. Owner: `Header` (size, whole-file BLAKE3, one BLAKE3 per
256 KiB chunk) or `Refused`. Requester: `Want` (missing ranges; this is how a broken
transfer resumes). Owner: the `Chunk`s, then `Done`. Size and hash must equal what the
user agreed to in the offer.

### Discovery

mDNS service `_mixerlink._udp.local.` with TXT `v` (protocol version), `id` (room id hex)
and `name` (room name). The room code is never advertised. Discovery can be switched off;
typing `address:port` always works.

## Bridge (MixerLink ↔ FL Studio)

Two one-way virtual MIDI ports: `MixerLink-ToFL` and `MixerLink-FromFL`. One frame:

```text
F0 7D 4D 4C 4B | ver type | msg_id index total len (each 2×7 bit, low first) | packed | crc 5×7 bit | F7
```

* At most 256 bytes per frame, 168 raw bytes per frame, 16 KiB per message.
* CRC-32 (IEEE) over `ver` … `packed`. Bad frames are counted and ignored.
* Body layout and message list: `crates/mixerlink-proto/src/bridge.rs`.
* Rust and Python are tested against the same `tests/golden_vectors/sysex.json`.

### Link states

```mermaid
stateDiagram-v2
  [*] --> PortsMissing
  PortsMissing --> WaitingForScript: both ports opened
  PortsMissing --> PortsBusy: another program holds them
  PortsBusy --> WaitingForScript
  WaitingForScript --> Connected: Capabilities with our session number
  Connected --> WaitingForScript: no Pong for 5 s
  WaitingForScript --> PortsMissing: port vanished
```

MixerLink sends `Hello` once a second until `Capabilities` arrives, then `Configure` and
`RequestState`. The script answers `StateBegin`, `Changed`..., `StateEnd` (the baseline).
Values the script sees for the first time later (a pattern opened for the first time, a new
channel) come in the same kind of section, marked by an empty `Changed` right after
`StateBegin`. They are state, not edits, and are never sent to other people.
`Ping` every second keeps the link alive. The script itself opens nothing: no sockets, no
threads, no files.
