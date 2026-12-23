//! How long the comparison of 1,000 plugins for each of 4 people takes.
#![allow(missing_docs, clippy::unwrap_used)]

use criterion::{Criterion, criterion_group, criterion_main};
use mixerlink_proto::manifest::{PluginEntry, PluginFormat, PluginKind, SetupManifest};
use mixerlink_proto::{List, PeerId, Text};
use mixerlink_scanner::compare;

fn setup(person: usize) -> SetupManifest {
    let plugins = (0..1000)
        .map(|i| PluginEntry {
            // Some plugins are only on one PC, some differ in version or format.
            name: Text::clean(&format!("Plugin {} (x64)", i + person * 50)),
            vendor: Some(Text::clean(&format!("Vendor {}", i % 40))),
            version: Some(Text::clean(&format!("{}.{person}", i % 5))),
            format: [PluginFormat::Vst2, PluginFormat::Vst3][(i + person) % 2],
            kind: PluginKind::Effect,
            class_id: None,
            is_64_bit: Some(true),
            location: None,
        })
        .collect();
    SetupManifest {
        plugins: List::new(plugins).unwrap(),
        ..SetupManifest::default()
    }
}

fn bench(c: &mut Criterion) {
    let setups: Vec<SetupManifest> = (0..4).map(setup).collect();
    let peers: Vec<_> = setups
        .iter()
        .zip(0u8..)
        .map(|(m, i)| (PeerId([i; 16]), format!("Peer {i}"), m))
        .collect();
    c.bench_function("compare 1000 plugins x 4 peers", |b| {
        b.iter(|| compare(&peers, &[]))
    });
}

criterion_group!(benches, bench);
criterion_main!(benches);
