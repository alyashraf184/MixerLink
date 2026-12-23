//! Scans this PC and prints a summary. Add `.flp` files as arguments to read them as well.
//!
//! `cargo run -p mixerlink-scanner --example scan --release`
#![allow(clippy::print_stdout)]

use mixerlink_proto::manifest::PluginFormat;
use mixerlink_scanner::{ScanOptions, flp, scan};
use std::path::Path;
use std::sync::atomic::AtomicBool;
use std::time::Instant;

fn main() {
    let start = Instant::now();
    let result = scan(&ScanOptions::default(), &AtomicBool::new(false));
    let time = start.elapsed();
    let m = &result.manifest;

    println!("{} ({}), scanned in {time:.1?}", m.os, m.arch);
    for install in m.fl_installs.iter() {
        println!("{} {}", install.product, install.version);
    }
    for format in [
        PluginFormat::Native,
        PluginFormat::Vst2,
        PluginFormat::Vst3,
        PluginFormat::Clap,
    ] {
        let count = m.plugins.iter().filter(|p| p.format == format).count();
        println!("{:>5} {}", count, format.label());
    }
    for p in m
        .plugins
        .iter()
        .filter(|p| p.format != PluginFormat::Native)
    {
        println!(
            "  {} | {} | {} | {} | {}",
            p.name,
            p.vendor.as_deref().unwrap_or("?"),
            p.version.as_deref().unwrap_or("?"),
            p.format.label(),
            p.location.as_deref().unwrap_or("?")
        );
    }
    for warning in &result.warnings {
        println!("Warning: {warning}");
    }
    for path in std::env::args().skip(1) {
        match flp::read_info(Path::new(&path)) {
            Ok(info) => println!(
                "project: FL {}, {} BPM, {} channels, {} PPQ",
                info.fl_version.as_deref().unwrap_or("?"),
                info.tempo_bpm()
                    .map_or_else(|| "?".to_owned(), |t| t.to_string()),
                info.channels,
                info.ppq
            ),
            Err(error) => println!("project: {error}"),
        }
    }
}
