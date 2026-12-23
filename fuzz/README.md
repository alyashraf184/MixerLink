# Coverage-guided fuzzing (optional)

Fuzzing means: feed a program millions of damaged inputs and see whether it ever crashes.

MixerLink has two fuzzers. **The first one is enough for daily work:**

```
cargo run --release -p mixerlink-sim -- fuzz --seconds 60
```

It needs nothing but the normal Rust compiler. The project in *this* folder uses
[cargo-fuzz](https://rust-fuzz.github.io/book/cargo-fuzz.html) instead. That tool watches which
lines of code an input reaches and keeps the inputs that reach new ones, so it finds deeper
problems when it may run for hours.

## Status: not compiled yet

**The programs in this folder have never been compiled or run.** They need the nightly Rust
compiler and the package `libfuzzer-sys`. Neither is installed on the development PC, and nothing
was downloaded for this. Expect that small fixes may be needed the first time.

What *is* compiled and tested is the part that matters: all rules are in
`crates/mixerlink-sim/src/fuzz/targets.rs`, and both fuzzers use that same file.

## How to use it

```
rustup toolchain install nightly
cargo install cargo-fuzz
cargo +nightly fuzz list
cargo +nightly fuzz run control -- -max_total_time=600
```

Run these commands in the main folder of the repository. cargo-fuzz works best on Linux (WSL is
fine); on Windows it also needs the "C++ AddressSanitizer" part of Visual Studio.

`-max_total_time` is in seconds. If an input breaks a rule, cargo-fuzz stops and saves it in
`fuzz/artifacts/<target>/`. Such a file can be repeated with the normal fuzzer too. Only the name is
written with `-` instead of `_`:

```
cargo run --release -p mixerlink-sim -- fuzz --replay fuzz/artifacts/sysex_frame/crash-... --target sysex-frame
```

`fuzz/corpus/` and `fuzz/artifacts/` are ignored by git.

## What is covered

| Program | What it feeds |
| --- | --- |
| `handshake`, `control`, `sync`, `manifest`, `bulk` | messages from other computers |
| `sysex_frame`, `sysex_stream`, `bridge_body` | messages on the MIDI link to FL Studio |
| `invite`, `invite_body` | invite text that somebody pastes |
| `path` | file names suggested by other people |
| `flp`, `nfo`, `moduleinfo`, `pe` | project and plugin files on this PC |
| `manifest_json` | a setup list saved as JSON |

The normal fuzzer has a few more targets. One of them, `sandbox`, writes real files on Windows and
therefore is not part of this folder.

Not covered by either fuzzer, because the functions are private to their crates: the text that the
network search (mDNS) receives, and the settings file.
