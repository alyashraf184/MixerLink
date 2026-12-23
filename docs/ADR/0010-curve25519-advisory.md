# 10. Accepting advisory RUSTSEC-2026-0620

**The report.** `curve25519-dalek` can compute wrong results in its AVX-512 code. The fix is in
5.1.0, but `spake2` 0.4 (our room-code handshake) only works with version 4.
**Why we are not affected.** In 4.1.3 that code is compiled only by *nightly* Rust: `build.rs` sets
the `nightly` flag and every AVX-512 path in `src/backend/mod.rs` requires it. This project
is pinned to stable Rust in `rust-toolchain.toml`. As a second lock, `.cargo/config.toml`
selects the plain `serial` backend, and a test in `mixerlink-crypto` fails if that setting is lost.
**Decision.** Ignore this one advisory, by id, in `deny.toml` and `.cargo/audit.toml`.
**Revisit** as soon as a stable `spake2` with `curve25519-dalek` 5 exists, and never build
MixerLink with nightly Rust.
