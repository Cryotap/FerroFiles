//! Progress and cancellation for a long operation, set per calling thread.
use crate::util::{err, Result};
use std::cell::RefCell;
use std::io::{Read, Write};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::Arc;

#[derive(Default)]
pub struct Progress {
    pub done: AtomicU64,
    pub total: AtomicU64,
    pub cancel: AtomicBool,
}
impl Progress {
    /// Count `n` more bytes, or fail if the user asked to stop.
    pub fn add(&self, n: u64) -> Result<()> {
        self.check()?;
        self.done.fetch_add(n, Relaxed);
        Ok(())
    }
    pub fn check(&self) -> Result<()> {
        if self.cancel.load(Relaxed) {
            return Err(err("cancelled"));
        }
        Ok(())
    }
    pub fn start(&self, total: u64) {
        self.done.store(0, Relaxed);
        self.total.store(total, Relaxed);
    }
    /// Fraction complete, if the total is known.
    pub fn fraction(&self) -> Option<f32> {
        let t = self.total.load(Relaxed);
        (t > 0).then(|| (self.done.load(Relaxed) as f32 / t as f32).min(1.0))
    }
}

thread_local!(static CURRENT: RefCell<Option<Arc<Progress>>> = const { RefCell::new(None) });

/// Report the progress of everything `f` does on this thread to `p`.
pub fn with<T>(p: Arc<Progress>, f: impl FnOnce() -> T) -> T {
    let old = CURRENT.with(|c| c.replace(Some(p)));
    let out = f();
    CURRENT.with(|c| c.replace(old));
    out
}
pub fn current() -> Arc<Progress> {
    CURRENT.with(|c| c.borrow().clone()).unwrap_or_default()
}

pub struct Tracked<T>(pub T, pub Arc<Progress>);
impl<T: Read> Read for Tracked<T> {
    fn read(&mut self, b: &mut [u8]) -> Result<usize> {
        self.1.check()?;
        let n = self.0.read(b)?;
        self.1.add(n as u64)?;
        Ok(n)
    }
}
impl<T: Write> Write for Tracked<T> {
    fn write(&mut self, b: &[u8]) -> Result<usize> {
        self.1.add(b.len() as u64)?;
        self.0.write_all(b)?;
        Ok(b.len())
    }
    fn flush(&mut self) -> Result<()> {
        self.0.flush()
    }
}
