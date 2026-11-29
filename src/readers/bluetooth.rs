//! Bluetooth battery reader via Windows device properties (implemented in Task C).

use std::thread::{self, JoinHandle};

use crate::readers::ReaderCtx;

/// Spawn the Bluetooth battery reader thread.
///
/// Stub for Task A: returns immediately until Task C implements property polling.
pub fn spawn(_ctx: ReaderCtx) -> JoinHandle<()> {
    thread::spawn(|| {})
}
