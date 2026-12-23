# Input validation

"Input" is everything MixerLink did not create itself: network messages, MIDI messages, files,
settings, and text you type. All of it is checked before use. This page lists every place where
input comes in, the exact limits, and what happens when input breaks a rule.

The network and MIDI limits are copied from `crates/mixerlink-proto/src/limits.rs`, the settings
limits from `crates/mixerlink-store/src/config.rs`. If this page and the code disagree, the code is right.

## Three rules

1. **Check the size first.** The length of a message is checked before memory is reserved for it.
2. **From others: refuse. From you: clean.** Bad data from a peer is refused, never repaired. Text you
   type is tidied up (for example, cut to the allowed length).
3. **Every list and queue has a maximum.** Nothing can grow without end.

1 KiB is 1 024 bytes, 1 MiB is 1 024 KiB, 1 GiB is 1 024 MiB.

## 1. Network messages

Enforced in `mixerlink-proto::codec` (size and content) and `mixerlink-net` (who may send what, how often).

| Message kind | Largest size |
|---|---|
| Handshake, before the room code is proven | 4 KiB |
| Control | 64 KiB |
| Live sync | 64 KiB |
| Setup manifest (your list of plugins) | 4 MiB |
| File data ("bulk") | 1 MiB |

An empty, too long, cut-off or unreadable message, left-over bytes or an unknown message type
**ends the connection**.

| Content | Limit |
|---|---|
| Protocol version | must be 1, otherwise joining is refused |
| People in a room | 8, host included |
| Edits in one message | 256 |
| Plugins in a manifest | 5 000 |
| FL Studio versions in a manifest | 16 |
| Sample rate in a manifest | 8 000 to 384 000 Hz, or not given |
| Buffer size in a manifest | 1 to 65 536, or not given |
| Edit number | 1 or higher, and must grow; repeats are ignored |
| Clock ahead of ours | at most 60 s, then it is pulled back |

### How often (per peer, checked by the host)

| What | Per second | Short burst |
|---|---|---|
| Edits | 1 500 | 4 000 |
| Control messages | 20 | 60 |
| Manifests | 6 per minute | 6 |
| Jam notes | 500 | 1 000 |
| File transfers | 4 open at once | – |

Over the limit: the message is dropped and counted. After 10 s of non-stop abuse the peer is disconnected.

### Before somebody is let in

| What | Limit | Then |
|---|---|---|
| Time for the handshake | 10 s | disconnected |
| Waiting for the host's click | 2 min | refused |
| Unproven connections at once | 10 | further ones are refused |
| New tries, everybody together | 5 per second | further ones are refused |
| Wrong room codes from one address | 5 | locked out for 30 s, doubling up to 15 min |

## 2. Text

Enforced in `mixerlink-proto::text`. Lengths are counted in characters.

| Text | Longest |
|---|---|
| Display name | 32 (and not empty) |
| Room name | 48 |
| Note | 280 |
| Track, channel and pattern names | 64 |
| Plugin or vendor name | 96 |
| Version text | 32 |
| Plugin location (already shortened for privacy) | 260 |
| Log or hint text from the FL Studio script | 200 |

Not allowed anywhere: control characters, invisible characters, and characters that reverse the reading
direction (they can make `exe.flp` look like something else). Text must be in the standard Unicode form
"NFC", without spaces at the start or end.

From a peer: the message is refused and the connection ends. From you or from FL Studio: the text is cleaned.

## 3. Controls and values

Enforced in `mixerlink-proto::daw`, and once more by the FL Studio script.

| Position | Allowed |
|---|---|
| Mixer track | 0 (master) to 126 |
| Mixer effect slot | 0 to 9 |
| EQ band | 0 to 2 |
| Channel | 0 to 999 |
| Pattern | 1 to 999 |
| Step | 0 to 511 |
| Playlist track | 1 to 500 |
| Plugin knob | 0 to 4 239 |

| Value | Allowed |
|---|---|
| Tempo | 10 to 522 BPM |
| Volume, EQ, plugin knobs | 0.0 to 1.0 |
| Pan, pitch, stereo separation | -1.0 to 1.0 |
| Song position | 0 or higher |
| Colour | 24 bits (red, green, blue) |
| Jam note, velocity, controller value | 0 to 127 |
| Jam controller number | 0 to 119 |
| Jam pitch bend | 0 to 16 383 |

From a peer: a wrong position, a wrong type, "not a number", infinity or a value outside its range ends the
connection. From your own FL Studio: numbers slightly outside are moved to the nearest allowed value.
An edit for a different plugin than expected is rejected by the script and shown as rejected.

## 4. Room codes and invites

Enforced in `mixerlink-proto::invite`.

| Input | Rule |
|---|---|
| Room code | exactly 12 characters from `0123456789ABCDEFGHJKMNPQRSTVWXYZ`. Small letters, spaces and dashes are fine. `O` is read as `0`, `I` and `L` as `1`. At most 64 characters typed. |
| Invite | starts with `MXLK1-`, at most 400 characters, at most 4 addresses, checksum must fit |

Anything else gives a "not a valid code" message. Nothing is sent to the network.

## 5. Files from others

Names are checked in `mixerlink-proto::path_rules`, everything else in `mixerlink-assets`.

| What | Limit |
|---|---|
| File types | `.flp`, `.wav`, `.flac`, `.ogg`, `.mp3`, `.aif`, `.aiff` |
| One file or folder name | 120 characters |
| Whole relative path | 200 characters, 8 levels |
| File size | 1 byte to 4 GiB; your own setting is lower (500 MiB unless you change it) |
| Piece size | 256 KiB, at most 16 384 pieces |
| Space for all received files | your setting (10 240 MiB unless you change it) |

* **Refused names:** `..`, `.`, empty names, `< > : " / \ | ? *`, a space at the start, a dot or space at the
  end, and Windows device names such as `CON`, `NUL`, `COM1`.
* **Type and offer must match:** a project offer must be an `.flp`, a sample offer must be audio. The first bytes
  of the file must fit its type too. This stops a renamed program. It does not prove a file is harmless.
* **Hashes:** every piece and then the whole file must match the BLAKE3 hash in the offer you accepted.
* **Saving:** the file gets its real name only after all checks. A taken name becomes `name (2)`. Nothing is
  overwritten. Links that lead out of the folder are refused.

If a check fails, the transfer stops and shows as failed. No file with the real name appears.

## 6. MIDI messages from FL Studio

Enforced in `mixerlink-proto::sysex` and `bridge`, and in `fl_bridge/MixerLink/ml_codec.py` on the other side.

| What | Limit |
|---|---|
| One frame | 256 bytes, carrying up to 168 bytes of data |
| One whole message | 16 KiB |
| Changes in one message | 128 |
| Unfinished message | dropped after 2 s |

A frame with a wrong start, checksum or length is counted and ignored. The link stays up, because other
devices may use the same port.

## 7. Settings file

`%LOCALAPPDATA%\MixerLink\config.toml`, enforced in `mixerlink-store::config`.

| Setting | Allowed | Standard |
|---|---|---|
| `version` | 1 | 1 |
| `display_name` | 1 to 32 characters | `Producer` |
| `port` | 1024 to 65535 | 47820 |
| `default_role` | CoOp, Follow, Inspector (not Host) | CoOp |
| `scan_dirs` | at most 32 folders | none |
| `sync_rate_hz` | 5 to 60 | 30 |
| `max_file_mib` | 1 to 4096 | 500 |
| `asset_quota_mib` | 1 to 4194304 | 10240 |
| `sample_rate` | 8000 to 384000, or not given | not given |
| `buffer_size` | 1 to 65536, or not given | not given |
| `ui_scale_percent` | 75 to 200 | 100 |
| Folders (`scan_dirs`, `fl_user_data_dir`, `asset_dir`) | full path on this PC, at most 1 024 characters, no network shares | detected |
| Whole file | 256 KiB | – |

Unknown setting names are an error, so typing mistakes are noticed. A broken file is renamed and kept, the
standard settings are used, and the app tells you.

## 8. Your plugins and projects

Enforced in `mixerlink-scanner`. These files are only read, never started. Every read has a size limit, and so
does the number of files and folders. A file that breaks a rule gets "version unknown" or a warning, and the scan goes on.

## 9. PowerShell scripts

Enforced in `scripts/`.

| Input | Rule |
|---|---|
| `-UserDataDir` | must exist, contain `Settings\Hardware`, and not be a link |
| `-ExePath` | an existing `.exe` on this PC, not a link, not a network share |
| `-Port` | 1024 to 65535 |
| List of installed files | only our four file names are read from it, only valid hashes, at most 64 KiB |
| `uninstall_all.ps1 -DataDir` | must be named `MixerLink` and hold only MixerLink's own items |

If a rule is broken, the script stops before changing anything and returns exit code 2 (3 if a file is missing).
Input is never run as a command.
