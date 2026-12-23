//! Runs the finished program with the same command lines as the scripts do. The seeds are
//! fixed and the runs short; `scripts` and CI use longer ones.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use serde_json::Value;
use std::process::{Command, Output};

fn sim(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_mixerlink-sim"))
        .args(args)
        .output()
        .unwrap()
}

/// Runs a command that has to pass, and returns what it printed.
fn passes(args: &[&str]) -> String {
    let output = sim(args);
    let text = String::from_utf8(output.stdout).unwrap();
    let errors = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "{args:?} failed:\n{text}\n{errors}"
    );
    text
}

fn is_usage_error(args: &[&str]) -> bool {
    sim(args).status.code() == Some(2)
}

#[test]
fn two_people() {
    let text = passes(&["lan", "--peers", "2", "--seed", "1", "--seconds", "3"]);
    assert!(text.contains("seed 1"), "{text}");
    assert!(text.contains("RESULT: passed"), "{text}");
}

#[test]
fn five_people_as_json() {
    let args = [
        "lan",
        "--peers",
        "5",
        "--seed",
        "2",
        "--seconds",
        "4",
        "--json",
    ];
    let result: Value = serde_json::from_str(&passes(&args)).unwrap();
    assert_eq!(result["passed"], true);
    assert_eq!(result["seed"], 2);
    assert_eq!(result["peers"], 5);
    for name in ["p50", "p95", "p99", "max"] {
        assert!(result["latency_ms"][name].is_f64(), "{result:#}");
    }
    assert!(result["latency_ms"]["samples"].as_u64().unwrap() > 0);
}

#[test]
fn three_people_on_a_bad_network() {
    let args = [
        "lan",
        "--peers",
        "3",
        "--chaos",
        "--seed",
        "3",
        "--seconds",
        "5",
    ];
    let text = passes(&args);
    assert!(text.contains("Network trouble:"), "{text}");
}

#[test]
fn a_full_room_on_a_bad_network() {
    passes(&[
        "lan",
        "--peers",
        "8",
        "--chaos",
        "--seed",
        "4",
        "--seconds",
        "5",
    ]);
}

#[test]
fn every_attack_once() {
    let text = passes(&["hostile", "--seconds", "1"]);
    assert!(text.contains("honest people kept working"), "{text}");
}

#[test]
fn a_few_seconds_of_damaged_input() {
    let text = passes(&["fuzz", "--seconds", "4", "--seed", "5"]);
    assert!(text.contains("sandbox"), "{text}");
}

#[test]
fn saved_inputs_can_be_repeated() {
    let folder = tempfile::tempdir().unwrap();
    let file = folder.path().join("input.bin");
    std::fs::write(&file, [0xFF; 40]).unwrap();
    let file = file.to_str().unwrap();
    let text = passes(&["fuzz", "--replay", file, "--target", "control"]);
    assert!(text.contains("refused, as it should be"), "{text}");
    assert!(is_usage_error(&[
        "fuzz", "--replay", file, "--target", "nothing"
    ]));
    assert!(is_usage_error(&["fuzz", "--replay", file]));
}

#[test]
fn wrong_arguments_are_refused() {
    assert!(is_usage_error(&["lan", "--peers", "1"]));
    assert!(is_usage_error(&["lan", "--peers", "9"]));
    assert!(is_usage_error(&["fuzz"]));
    // The attackers can only be pointed at this program's own room.
    for option in ["--host", "--addr", "--address", "--target", "--port"] {
        assert!(is_usage_error(&["hostile", option, "127.0.0.1"]));
    }
    assert!(is_usage_error(&["hostile", "127.0.0.1"]));
}
