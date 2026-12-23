//! Pretend producers, a pretend bad network, pretend attackers, and a fuzzer.
//!
//! Everything runs inside this one program and only talks to `127.0.0.1`:
//!
//! * [`lan`]: a room of simulated FL Studios that edit at random, then a strict comparison.
//! * [`hostile`]: attackers against a live room, while honest people keep working in it.
//! * [`fuzz`]: damaged input for every decoder of outside data.
//!
//! The simulation uses the real `net`, `sync`, `fl-bridge` and `assets` crates. Only FL Studio
//! itself is replaced, by `mixerlink_fl_bridge::fake::FakeFl`.

pub mod fuzz;
pub mod hostile;
pub mod lan;
pub mod report;

mod checks;
mod memory;
mod node;
mod probe;
mod proxy;
mod rng;
mod transfer;
mod world;

use std::sync::{Mutex, MutexGuard, PoisonError};
use std::task::Poll;

/// Runs all of them at the same time in the calling task, and waits for the last one.
async fn join_all<F: Future<Output = ()>>(all: impl Iterator<Item = F>) {
    let mut running: Vec<_> = all.map(Box::pin).collect();
    std::future::poll_fn(|cx| {
        running.retain_mut(|f| f.as_mut().poll(cx).is_pending());
        if running.is_empty() {
            Poll::Ready(())
        } else {
            Poll::Pending
        }
    })
    .await;
}

/// Locks a mutex. A panic elsewhere must not hide the result of the run.
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}
