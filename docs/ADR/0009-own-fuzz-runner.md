# 9. Fuzzing without nightly Rust

**Decision.** `mixerlink-sim fuzz` mutates valid messages for a fixed time on normal Windows
Rust. The same entry points have `cargo-fuzz` targets in `fuzz/` for Linux.
**Why.** `cargo-fuzz` needs nightly Rust and does not run well on Windows. A check that nobody can
run locally does not get run.
**Cost.** Our runner has no coverage feedback, so it finds less than libFuzzer.
