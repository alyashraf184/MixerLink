# Benchmarks

A benchmark is a repeated speed measurement. Every number on this page was measured on one PC on 2026-12-23. Nothing is
estimated.

**Read this first.** All parts ran on the *same* computer, over an address that never leaves it (`127.0.0.1`), and FL
Studio was simulated. So the numbers show how fast MixerLink itself is. Real Wi-Fi and the real FL Studio add their own
delay, and that has **not** been measured.

| The PC | |
|---|---|
| Processor | AMD Ryzen 7 8700F, 8 cores (16 threads) |
| Memory | 16 GB |
| System | Windows 11 Pro, build 26300 |
| Compiler | Rust 1.100.1, release build |

## How long does an edit take?

This is the most important question: somebody moves a fader, and when does it move for the others? The room simulator
(`mixerlink-sim lan`) runs the real network and sync code with several simulated FL Studios for 20 seconds.

*p50* means that half of the edits were at least this fast. *p95* is the same for 95 of 100 edits. The *slowest* one is the worst case seen.

| Room | p50 | p95 | p99 | Slowest | Edits measured |
|---|---|---|---|---|---|
| 2 people | 0.2 ms | 16.0 ms | 31.7 ms | 31.7 ms | 82 |
| 4 people | 15.2 ms | 16.1 ms | 16.2 ms | 16.2 ms | 377 |
| 8 people | 15.5 ms | 16.1 ms | 16.2 ms | 16.3 ms | 576 |
| 4 people, bad network | 32.1 ms | 78.4 ms | 109.8 ms | 642.5 ms | 310 |
| 8 people, bad network | 47.2 ms | 93.3 ms | 654.8 ms | 654.8 ms | 82 |

* Many values sit near 16 ms. That is probably the step of the normal Windows timer (about 15.6 ms), not hard work.
* "Bad network" (`--chaos`) adds delays, lost packets and broken connections on purpose. An edit that is made during
  a broken connection arrives after the reconnect. That explains the slowest ones.
* With 82 measurements, p99 is the same as the slowest one. Treat it as a rough value.

## Under attack

`mixerlink-sim hostile` attacks a room for 20 seconds while honest people keep editing.

| Honest edits | p50 | p95 | p99 | Slowest | Edits measured |
|---|---|---|---|---|---|
| Before the attacks | 0.2 ms | 0.5 ms | 15.3 ms | 15.3 ms | 60 |
| During the attacks | 0.2 ms | 15.7 ms | 46.6 ms | 61.4 ms | 1,100 |

Memory rose from 11 MiB to at most 50 MiB. That is one number for the host, the guests and the attackers together.

## Single parts

Measured with [Criterion](https://docs.rs/criterion), a tool that repeats a small task many times. The middle column is its best estimate, and the last one is the range in which
the true value lies with 95 % confidence.

| Task | Time | Range |
|---|---|---|
| Pack one fader move for the MIDI cable | 215 ns | 214 to 215 ns |
| Unpack and check it again | 99 ns | 98 to 101 ns |
| Thin out 10,000 quick moves of 100 faders | 1.83 ms | 1.83 to 1.83 ms |
| Check and take over 10,000 edits from others | 7.60 ms | 7.56 to 7.64 ms |
| Compare 1,000 plugins of 4 people | 5.71 ms | 5.57 to 5.85 ms |
| One edit to the host and one back, encrypted | 101 µs | 97 to 104 µs |
| Send 16 MiB of file data, encrypted | 59.7 ms (268 MiB/s) | 58.9 to 60.4 ms |

1 ms is a thousandth of a second, 1 µs a thousandth of that, and 1 ns a thousandth of that again.

The network allows one person 1,500 edits per second. The engine needs about 0.76 µs per edit, so that uses roughly
0.1 % of one processor core.

**A mistake we found.** "Take over 10,000 edits" first showed 0.14 ms, which was too good to be true. A security fix had
made the engine refuse the test's edits, so the benchmark timed the refusals. Now it stops if an edit is refused.

## Release build size

| File | Size |
|---|---:|
| `mixerlink-ui.exe` | 20.3 MB |
| `mixerlink-cli.exe` | 12.2 MB |
| `MixerLink-0.1.0-windows-x64.zip`, everything together | 13.5 MB |

1 MB is 1,000,000 bytes here. Built with `scripts\build_release.ps1` on 24 December 2026.

## Measure it yourself

Close other programs first, and run one line after the other, because parallel runs disturb each other.

```powershell
cargo bench -p mixerlink-proto --bench codec
cargo bench -p mixerlink-scanner --bench compare
cargo bench -p mixerlink-sync --bench engine
cargo bench -p mixerlink-net --bench loopback
cargo run --release -p mixerlink-sim -- lan --peers 4 --seed 7 --seconds 20
cargo run --release -p mixerlink-sim -- hostile --seconds 20
```
