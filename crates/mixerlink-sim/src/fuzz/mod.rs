//! `mixerlink-sim fuzz`: damaged input for every decoder of outside data.
//!
//! Works with the normal Rust compiler. Each target gets valid messages, damaged in many
//! ways. Input `n` of a target depends only on the seed and `n`, never on timing or on the
//! number of threads.

mod mutate;
mod sandbox;
mod seeds;
mod targets;

use crate::report::Report;
use crate::rng::{Rng, fresh_seed};
use crate::{lock, memory};
use anyhow::{Context, Result, bail};
use serde_json::json;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};
use targets::{Outcome, Target};

const MAX_THREADS: usize = 6;
/// How long a thread stays with one target.
const TURN: Duration = Duration::from_millis(30);
/// Decoders need milliseconds. The generous limit is for `sandbox`, which waits for the disk:
/// a virus scanner on a busy PC was seen to hold a file for six seconds.
const TOO_SLOW: Duration = Duration::from_secs(20);
const MAX_GROWTH_KIB: u64 = 512 * 1024;
/// Relative, so that no printed path contains the user's name. Ignored by git.
const FAILURES: &str = "target/fuzz-failures";

#[derive(Debug, Clone, Copy)]
pub struct FuzzOptions {
    pub seconds: u64,
    /// `None` picks one; the report shows it.
    pub seed: Option<u64>,
}

struct Entry {
    target: Target,
    seeds: Vec<Vec<u8>>,
    /// Makes the random numbers of the targets independent.
    seed: u64,
    next: AtomicU64,
    done: AtomicU64,
    accepted: AtomicU64,
    slowest_us: AtomicU64,
    failure: Mutex<Option<Failure>>,
}

struct Failure {
    number: u64,
    why: String,
}

impl Entry {
    fn new(target: Target, seeds: Vec<Vec<u8>>, seed: u64) -> Self {
        Self {
            target,
            seeds,
            seed,
            next: AtomicU64::new(0),
            done: AtomicU64::new(0),
            accepted: AtomicU64::new(0),
            slowest_us: AtomicU64::new(0),
            failure: Mutex::new(None),
        }
    }

    fn fail(&self, number: u64, why: String) {
        lock(&self.failure).get_or_insert(Failure { number, why });
    }
}

/// What a thread is doing: the target, the number of the input and since when.
type Busy = Mutex<Option<(usize, u64, Instant)>>;

struct Shared {
    entries: Vec<Entry>,
    busy: Vec<Busy>,
    stop: AtomicBool,
}

fn all_targets() -> Vec<(Target, Vec<Vec<u8>>)> {
    let all = targets::ALL.into_iter().chain([sandbox::TARGET]);
    all.map(|t| (t, seeds::of(t.name))).collect()
}

pub fn run(options: FuzzOptions) -> Result<Report> {
    let seed = options.seed.unwrap_or_else(fresh_seed);
    let time = Duration::from_secs(options.seconds);
    run_targets(all_targets(), time, seed, TOO_SLOW, Path::new(FAILURES))
}

/// Runs a saved input again.
pub fn replay(file: &Path, target: &str) -> Result<Report> {
    let all = all_targets();
    let Some((found, _)) = all.iter().find(|(t, _)| t.name == target) else {
        let names: Vec<&str> = all.iter().map(|(t, _)| t.name).collect();
        bail!("no target {target:?}; there are: {}", names.join(", "));
    };
    let data = std::fs::read(file).context("the saved input could not be read")?;
    let mut report = Report::new(format!("One saved input of {} bytes", data.len()));
    let detail = match guarded(found.run, &data) {
        Ok(true) => Ok("accepted, and all rules were kept".to_owned()),
        Ok(false) => Ok("refused, as it should be for damaged input".to_owned()),
        Err(why) => Err(why),
    };
    let (passed, detail) = detail.map_or_else(|why| (false, why), |good| (true, good));
    report.check(target, passed, detail);
    Ok(report)
}

/// Turns a panic into an error.
fn guarded(run: fn(&[u8]) -> Outcome, data: &[u8]) -> Outcome {
    catch_unwind(AssertUnwindSafe(|| run(data))).unwrap_or_else(|panic| {
        let text = panic
            .downcast_ref::<String>()
            .map(String::as_str)
            .or_else(|| panic.downcast_ref::<&str>().copied());
        Err(format!("panicked: {}", text.unwrap_or("without a message")))
    })
}

fn run_targets(
    targets: Vec<(Target, Vec<Vec<u8>>)>,
    time: Duration,
    seed: u64,
    too_slow: Duration,
    failures: &Path,
) -> Result<Report> {
    let threads = thread::available_parallelism()
        .map_or(1, usize::from)
        .min(MAX_THREADS);
    let shared = Arc::new(Shared {
        entries: (0u64..)
            .zip(targets)
            .map(|(i, (target, seeds))| Entry::new(target, seeds, Rng::fork(seed, i).next()))
            .collect(),
        busy: (0..threads).map(|_| Mutex::new(None)).collect(),
        stop: AtomicBool::new(false),
    });
    let started = Instant::now();
    let before = memory::used_kib();
    let mut peak = before;
    let workers: Vec<_> = (0..threads)
        .map(|me| {
            let shared = Arc::clone(&shared);
            thread::spawn(move || shared.work(me))
        })
        .collect();

    let mut stuck = false;
    while !stuck && started.elapsed() < time {
        thread::sleep(Duration::from_millis(200).min(time));
        stuck = shared.find_stuck(too_slow);
        peak = peak.max(memory::used_kib());
    }
    shared.stop.store(true, Ordering::Relaxed);
    // Inputs that are still running also have to end in time.
    while !stuck && workers.iter().any(|w| !w.is_finished()) {
        thread::sleep(Duration::from_millis(5));
        stuck = shared.find_stuck(too_slow);
    }
    // A stuck thread cannot be stopped from outside; it ends together with the program.
    Ok(shared.report(seed, started.elapsed(), threads, before.zip(peak), failures))
}

impl Shared {
    fn work(&self, me: usize) {
        // Threads start at different targets.
        for turn in (me..).step_by(1) {
            let Some(index) = turn.checked_rem(self.entries.len()) else {
                return;
            };
            if self.stop.load(Ordering::Relaxed) {
                return;
            }
            let Some(entry) = self.entries.get(index) else {
                return;
            };
            if lock(&entry.failure).is_some() {
                // Nothing left to do here. Do not spin when all have failed.
                thread::sleep(Duration::from_millis(1));
                continue;
            }
            let end = Instant::now() + TURN;
            while Instant::now() < end && self.one(me, index, entry) {}
        }
    }

    /// Runs one input. `false` when it broke a rule.
    fn one(&self, me: usize, index: usize, entry: &Entry) -> bool {
        let number = entry.next.fetch_add(1, Ordering::Relaxed);
        let data = mutate::input(&entry.seeds, entry.seed, number);
        let started = Instant::now();
        let note = |state| {
            if let Some(busy) = self.busy.get(me) {
                *lock(busy) = state;
            }
        };
        note(Some((index, number, started)));
        let outcome = guarded(entry.target.run, &data);
        note(None);
        let took = u64::try_from(started.elapsed().as_micros()).unwrap_or(u64::MAX);
        entry.slowest_us.fetch_max(took, Ordering::Relaxed);
        entry.done.fetch_add(1, Ordering::Relaxed);
        match outcome {
            Ok(accepted) => {
                entry
                    .accepted
                    .fetch_add(u64::from(accepted), Ordering::Relaxed);
                true
            }
            Err(why) => {
                entry.fail(number, why);
                false
            }
        }
    }

    fn find_stuck(&self, too_slow: Duration) -> bool {
        let mut found = false;
        for busy in &self.busy {
            let state = *lock(busy);
            let Some((index, number, since)) = state.filter(|(.., s)| s.elapsed() > too_slow)
            else {
                continue;
            };
            if let Some(entry) = self.entries.get(index) {
                let why = format!(
                    "still not finished after {} ms",
                    since.elapsed().as_millis()
                );
                entry.fail(number, why);
                found = true;
            }
        }
        found
    }

    fn report(
        &self,
        seed: u64,
        time: Duration,
        threads: usize,
        memory: Option<(u64, u64)>,
        failures: &Path,
    ) -> Report {
        let title = format!(
            "Damaged input for {} decoders: {:.0} s on {threads} threads, seed {seed}",
            self.entries.len(),
            time.as_secs_f64()
        );
        let mut report = Report::new(title);
        let mut total = 0;
        for entry in &self.entries {
            let name = entry.target.name;
            let load = |n: &AtomicU64| n.load(Ordering::Relaxed);
            let (done, accepted) = (load(&entry.done), load(&entry.accepted));
            total += done;
            if let Some(failure) = &*lock(&entry.failure) {
                let detail = format!(
                    "input {}: {}\n{}",
                    failure.number,
                    failure.why,
                    save(entry, failure.number, failures)
                );
                report.check(name, false, detail);
                continue;
            }
            let detail = format!(
                "{done} inputs, {accepted} of them accepted, slowest {:.1} ms",
                load(&entry.slowest_us) as f64 / 1_000.0
            );
            // The valid messages come first. If none was accepted, the test itself is broken.
            report.check(name, accepted > 0, detail);
        }
        match memory {
            Some((before, peak)) => {
                let growth = peak.saturating_sub(before);
                let detail = format!("grew by at most {} MiB", growth / 1_024);
                report.check("memory stays bounded", growth <= MAX_GROWTH_KIB, detail);
            }
            None => report.check(
                "memory stays bounded",
                false,
                "Windows did not tell the memory use",
            ),
        }
        report.line(format!("{total} inputs in total."));
        report.line(format!(
            "To repeat the same inputs: mixerlink-sim fuzz --seconds {} --seed {seed}",
            time.as_secs().max(1)
        ));
        report.set("command", json!("fuzz"));
        report.set("seed", json!(seed));
        report.set("inputs", json!(total));
        report
    }
}

/// Writes a bad input to a file and says how to run it again.
fn save(entry: &Entry, number: u64, folder: &Path) -> String {
    let data = mutate::input(&entry.seeds, entry.seed, number);
    let name = entry.target.name;
    let file: PathBuf = folder.join(format!("{name}-{:016x}-{number}.bin", entry.seed));
    let written = std::fs::create_dir_all(folder).and_then(|()| std::fs::write(&file, &data));
    match written {
        Ok(()) => format!(
            "saved ({} bytes). To repeat: mixerlink-sim fuzz --replay \"{}\" --target {name}",
            data.len(),
            file.display()
        ),
        Err(error) => format!("could not be saved: {error}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn planted(run: fn(&[u8]) -> Outcome) -> Vec<(Target, Vec<Vec<u8>>)> {
        let target = Target {
            name: "planted",
            run,
        };
        vec![(target, vec![b"valid".to_vec()])]
    }

    fn fuzz(run: fn(&[u8]) -> Outcome, too_slow: Duration) -> (Report, tempfile::TempDir) {
        let folder = tempfile::tempdir().unwrap();
        let time = Duration::from_millis(400);
        let report = run_targets(planted(run), time, 5, too_slow, folder.path()).unwrap();
        (report, folder)
    }

    fn saved_input(folder: &tempfile::TempDir) -> Vec<u8> {
        let file = std::fs::read_dir(folder.path())
            .unwrap()
            .next()
            .unwrap()
            .unwrap();
        std::fs::read(file.path()).unwrap()
    }

    #[test]
    fn every_target_accepts_its_seeds() {
        for (target, seeds) in all_targets() {
            assert!(!seeds.is_empty(), "{} has no seeds", target.name);
            let results: Vec<bool> = seeds
                .iter()
                .map(|s| guarded(target.run, s).unwrap_or_else(|e| panic!("{}: {e}", target.name)))
                .collect();
            assert!(results.contains(&true), "{} accepts nothing", target.name);
            let network = [
                "handshake",
                "stream-open",
                "control",
                "sync",
                "manifest",
                "bulk",
            ];
            if network.contains(&target.name) {
                assert!(results.iter().all(|ok| *ok), "{}: {results:?}", target.name);
            }
        }
    }

    #[test]
    fn the_same_seed_gives_the_same_inputs() {
        let seeds = seeds::of("control");
        for number in 0..200 {
            let input = mutate::input(&seeds, 9, number);
            assert_eq!(input, mutate::input(&seeds, 9, number));
        }
        assert_ne!(
            mutate::input(&seeds, 9, 100),
            mutate::input(&seeds, 10, 100)
        );
    }

    #[test]
    fn a_broken_rule_is_found_and_saved() {
        let run = |data: &[u8]| {
            if data.contains(&0xFF) {
                Err("planted".to_owned())
            } else {
                Ok(true)
            }
        };
        let (report, folder) = fuzz(run, TOO_SLOW);
        assert!(!report.passed());
        assert!(report.to_text().contains("--replay"));
        assert!(saved_input(&folder).contains(&0xFF));
    }

    #[test]
    fn a_panic_is_found_and_saved() {
        let run = |data: &[u8]| {
            assert!(data.len() < 9, "planted panic");
            Ok(true)
        };
        let (report, folder) = fuzz(run, TOO_SLOW);
        assert!(report.to_text().contains("panicked: planted panic"));
        assert!(saved_input(&folder).len() >= 9);
    }

    #[test]
    fn a_hanging_decoder_is_found() {
        let run = |data: &[u8]| {
            if data != b"valid" {
                thread::sleep(Duration::from_secs(3));
            }
            Ok(true)
        };
        let (report, _folder) = fuzz(run, Duration::from_millis(100));
        assert!(report.to_text().contains("still not finished"));
    }

    #[test]
    fn unknown_targets_are_named() {
        let error = replay(Path::new("x"), "nothing").unwrap_err().to_string();
        assert!(error.contains("sysex-frame"), "{error}");
    }
}
