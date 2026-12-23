#![no_main]

mod common;

libfuzzer_sys::fuzz_target!(|data: &[u8]| common::check("sysex-stream", data));
