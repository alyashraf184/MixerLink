//! The decoders and their rules are shared with the fuzzer in `crates/mixerlink-sim`.
#![allow(dead_code)] // Every program here uses only one of the targets.

#[path = "../../crates/mixerlink-sim/src/fuzz/targets.rs"]
mod targets;

/// Panics when the decoder breaks one of its rules. That is how libFuzzer learns about it.
pub fn check(name: &str, data: &[u8]) {
    let target = targets::ALL.iter().find(|t| t.name == name);
    let target = target.unwrap_or_else(|| panic!("there is no target called {name}"));
    if let Err(broken) = (target.run)(data) {
        panic!("{name}: {broken}");
    }
}
