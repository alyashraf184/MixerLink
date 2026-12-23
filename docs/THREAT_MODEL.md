# Threat model

A threat model is a list of what could go wrong, what we do about it, and what risk is left.
This one describes the design of protocol version 1. **No outside expert has reviewed it yet.**

If you only read one thing: join only rooms of people you trust, accept only files you expect,
and keep MixerLink on your own local network.

## Words used here

| Word | Meaning |
|---|---|
| Host | The person whose MixerLink runs the room. Everybody connects to that computer. |
| Peer | Any computer in the room. |
| Room code | 12 random characters, such as `K7QF-9M2X-TR4B`. It is the secret that lets you in. |
| TLS 1.3 | The encryption that also protects websites. |
| Hash | A fingerprint of a file. Change one byte and the fingerprint changes. |
| Crate | A Rust code library. |
| Residual risk | What can still go wrong after our protection. |

## What we protect

1. Your open FL Studio project and your project files.
2. Your computer: a peer must never be able to run code or write files where they like.
3. Your privacy: user name, folder names, what is in your projects.
4. The room code and the device key (the file that lets a host recognise your computer).
5. A smooth session: nobody should be able to freeze FL Studio or MixerLink.

## Trust boundaries

A trust boundary is a place where data arrives from somebody we cannot vouch for.
Everything that crosses one is checked.

```mermaid
flowchart LR
  NET["Local network<br/>(anyone on the Wi-Fi)"] -- "1: encrypted, room code" --> HOST["Host's MixerLink"]
  PEER["Approved peer"] -- "2: role, limits" --> HOST
  HOST -- "3: checked again" --> ME["Your MixerLink"]
  ME -- "4: virtual MIDI ports" --> FL["FL Studio + our script"]
  FILE["Received files"] -- "5: sandbox, hash, your click" --> ME
  CRATES["Third-party crates"] -- "6: locked, scanned" --> ME
```

1. **Network to MixerLink.** Strangers can send anything.
2. **Approved peer to host.** Known, but may be buggy or hostile.
3. **Host to everybody else.** The host forwards everything, so a peer checks it again.
4. **MixerLink to FL Studio.** Any program on your PC can open the same MIDI ports.
5. **Files.** A project file made by somebody else is untrusted.
6. **Code we did not write.**

## Threats

STRIDE is a checklist with six kinds of trouble: **S**poofing (pretending to be somebody),
**T**ampering (changing data), **R**epudiation (denying what you did), **I**nformation disclosure
(leaks), **D**enial of service (making it unusable), **E**levation of privilege (getting more
rights than allowed).

| # | Threat | Kind | What we do | Where in the code | Residual risk |
|---|---|---|---|---|---|
| 1 | Somebody on the same Wi-Fi listens in | I | TLS 1.3 only. There is no unencrypted mode and no switch to turn encryption off. | `mixerlink-crypto::tls`, `mixerlink-net::transport` | They can see that two computers talk, how much and when. If discovery is on, they also see the room name. |
| 2 | Somebody sits in the middle and pretends to be the host ("man in the middle") | S, T, I | The proof of the room code is tied to the TLS session. In the middle there are two sessions, so the proofs do not match and the join fails. | `mixerlink-crypto::handshake` | Anyone who *has* the room code can pretend to be the host towards a new guest. After the first join, a guest accepts only the same host device when it reconnects. Send the code over a channel you trust. The `spake2` crate is not audited (see below). |
| 3 | Somebody guesses the room code | S, E | 60 random bits. One guess per connection. After 5 wrong tries an address is locked out for 30 s, doubling up to 15 min. All strangers together get 5 tries per second. A failed try reveals nothing. The host must still click Approve. | `mixerlink-crypto::random`, `mixerlink-net::rate` | A leaked code or invite lets a stranger ask to join. Read the name and device before you approve. A remembered device is let in with the code alone, without a question. |
| 4 | Somebody floods the host with connections | D | At most 3 unproven connections per address and 32 in total, 4 s for the first message, 10 s to finish, and small 4 KiB messages before proof. Connections that time out count as failed tries, and the host is told. | `mixerlink-net::config`, `mixerlink-net::rate` | A flood can keep new guests out and can fill the Wi-Fi itself. Typing in a wrong code on purpose can lock out others behind the same address. |
| 5 | A peer sends broken or oversized messages | T, D | The length is checked before memory is reserved. Unknown, left-over or out-of-range data ends the connection. `unsafe` code is forbidden in our crates. | `mixerlink-proto::codec`, `limits`, `text`, `daw` | An unknown bug in our code or in a crate. Fuzzing lowers this risk but cannot remove it. |
| 6 | A peer sends a file name such as `..\..\Startup\bad.exe` ("Zip Slip") | T, E | Only relative names, no `..`, no drive letters, no Windows device names, only project and audio file types. The final folder is checked on disk, links are refused, and nothing is overwritten. | `mixerlink-proto::path_rules`, `mixerlink-assets::sandbox`, `download` | Another program on your PC that swaps folders at the same moment. Such a program could write the files itself. |
| 7 | A peer sends a storm of fader moves | D | Limits per peer (1 500 edits per second, bursts of 4 000). Extra messages are dropped; 10 s of it disconnects. Moves are thinned out before they reach FL Studio. | `mixerlink-net::rate`, `mixerlink-sync` | A Co-op peer can still move your controls quickly within the limits. Use Pause, then Undo, then Kick. |
| 8 | A peer pretends to be another peer, or does more than their role allows | S, R, E | The host checks that the sender named in a message is the real sender, and checks roles. Activity is shown and logged on your PC. | `mixerlink-net`, `mixerlink-app` | The log is a note for you, not legal proof. Its owner can change it. |
| 9 | A knob move lands on a different plugin | T | Each plugin edit carries a fingerprint of the channel and plugin. Our script refuses the edit when it differs. | `mixerlink-proto::sync_msg`, `fl_bridge/MixerLink` | If two different projects have the same plugin in the same place, the edit is applied. |
| 10 | **A dishonest host** quietly changes, invents or drops what it forwards | T, S, R, D | You can protect yourself: locks, Pause, dry run and Undo work on your own PC. The question before taking over the room's values only helps against mistakes: a dishonest host can send the same values as normal edits. MixerLink never overwrites a file and never opens one by itself. | `mixerlink-sync`, `mixerlink-assets`, `mixerlink-app` | **Not solved.** Edits, offers and file hashes pass through the host, and version 1 does not sign them from sender to receiver. A dishonest host can change both a file and its hash. Join only hosts you trust. |
| 11 | Another program on your PC talks to the MIDI ports | S, T, D | Messages have a format check, a checksum and size limits. The script opens no network connection, thread or file. It can only do what it was written for: move controls. | `mixerlink-proto::sysex`, `bridge`, `fl_bridge/MixerLink` | The checksum finds damage, not forgery. A program running as you can move your controls or block the ports. It could do far worse without MixerLink. |
| 12 | Malware on your PC steals the device key | S, I | The key is in your own `%LOCALAPPDATA%`, which other normal users cannot read. It never encrypts traffic, so old sessions stay private. | `mixerlink-store::identity` | The file is not encrypted. A program running as you can copy it and look like your PC. It still needs a room code. A host can remove you with "Forget device" or Ban. |
| 13 | A crate we use is hijacked or has a hole | T, E | Exact versions with checksums in `Cargo.lock`, only crates.io, `cargo deny` and `cargo audit` in every check, updates wait 7 days, an SBOM (ingredients list) for each release. | `deny.toml`, `.github/`, `scripts/generate_sbom.ps1` | Nobody has read all the code of all crates. A new attack is found only after somebody reports it. |
| 14 | **Privacy:** a project file gives away your Windows user name | I | MixerLink warns before you offer a file. It does **not** change `.flp` files. | `mixerlink-ui` (warning) | An `.flp` stores full sample paths such as `C:\Users\YourName\Music\kick.wav`. Everyone who gets the file can read them. The same goes for project notes and plugin data. |
| 15 | Privacy: the list of your plugins and your PC details | I | User name, computer name and personal folders are removed before anything is shared. The app shows exactly what is sent. | `mixerlink-scanner::redact`, `mixerlink-proto::manifest` | Peers see which plugins and versions you have. Unusual folder or plugin names can still say something about you. |
| 16 | **A received `.flp` attacks FL Studio or a plugin** | E, D | Files are offered, never pushed. Each needs your click. Hash, size and file type are checked. MixerLink never opens a project by itself. | `mixerlink-assets::download`, `content`, `mixerlink-app` | A hash proves the file arrived unchanged, not that it is harmless. FL Studio and every plugin in the project read data made by somebody else, and a bug there could run code. The same is true for audio files. Open projects only from people you trust. |
| 17 | Somebody gives you a fake MixerLink | S, T | Releases come with SHA-256 checksums and a GitHub attestation (a signed statement about where the file was built). | `.github/workflows/release.yml` | **The programs are not signed** with a publisher certificate. Windows shows a warning, and you cannot tell from it whether the file is real. Download only from the project's GitHub page. |
| 18 | The firewall rule lets in more than needed | E | One rule: only our exe, one UDP port, Private networks, local network only. | `scripts/setup_firewall.ps1` | A portable copy sits in a folder you can write to. A program running as you could replace the exe and use the rule. |
| 19 | A plugin file on your PC is malicious, and the scan sets it off | E | The scanner reads version details as plain data. It never loads or starts a plugin. | `mixerlink-scanner::pe` | A bug in our file reader. Reads are limited in number and size. |
| 20 | Privacy: somebody hears what you play | I | MixerLink opens no MIDI keyboard until you choose one in the settings. Notes leave your PC only while you are in a room, not paused, and Co-op or Host. | `mixerlink-fl-bridge::keyboard`, `mixerlink-app` | The choice is remembered, so the next room hears you too. Choose "Do not send notes" to stop. |

## Not covered

* Rooms over the internet. MixerLink is made for a local network. Do not forward its port on your router.
* A PC that already has malware on it. No program can protect itself there.
* Copyright: MixerLink does not know whether you may share a sample.

## What needs an outside expert before public release

* **The `spake2` crate.** Its authors say it has had no independent audit. Our joining step depends on it.
  It also needs an older library with a known problem (RUSTSEC-2026-0620). We accept it because it affects only builds with
  *nightly* (experimental) Rust, which we do not use. [ADR 0010](ADR/0010-curve25519-advisory.md) explains why; an expert should confirm it.
* **Review of the protocol** by a cryptography professional, above all the handshake in [PROTOCOL.md](PROTOCOL.md).
* **A penetration test** (hired testers try to break in) of a real room with hostile peers and a hostile host.
* **Code signing:** a certificate from a trusted company, and a safe place to keep its key.
* **Licences:** a check that all licence texts are included and that loopMIDI's terms fit how people will use MixerLink.

## Recorded today, decrypted later

TLS here uses X25519 keys, which a large quantum computer could break one day. Somebody who
records the network traffic now could then read it. We accept this for a live music session:
the alternative needs a second crypto library with a C and assembly toolchain. Room codes and
device keys are not reusable secrets, so nothing recorded lets anybody join a later room.

## Small gaps we know about

* **An impostor host with the room code.** If they also know the room's id, they can learn a returning guest's display
  name and device number before the guest notices and leaves. They get no edits and no files. Closing this gap needs
  a new version of the network protocol.
* **People behind one address** (for example two PCs behind the same router) share its limits and its lockout.
* **Somebody who has the code** can knock again with a new device key after a Deny. Open a new room to get a new code.
* **A removed person's controls** stay in the room's table, because deleting them only at the host would let the
  others drift apart. MixerLink warns the host when the table is nearly full; a new room clears it.
