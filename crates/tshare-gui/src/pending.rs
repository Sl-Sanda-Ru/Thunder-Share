//! Hand-off of a background result to the UI thread.

use std::sync::{Arc, Mutex, MutexGuard};

use eframe::egui;

/// A value produced by background work (a Tokio task or a thread) and picked up by the UI.
/// Setting it wakes the UI so the result shows without waiting for the next timed repaint.
pub struct Pending<T> {
    slot: Arc<Mutex<Option<T>>>,
    ctx: Option<egui::Context>,
}

impl<T> Clone for Pending<T> {
    fn clone(&self) -> Self {
        Pending { slot: self.slot.clone(), ctx: self.ctx.clone() }
    }
}

impl<T> Pending<T> {
    pub fn new(ctx: Option<egui::Context>) -> Self {
        Pending { slot: Arc::new(Mutex::new(None)), ctx }
    }

    fn lock(&self) -> MutexGuard<'_, Option<T>> {
        // A panicking writer cannot leave a half-written Option behind, so poisoning is harmless.
        self.slot.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Store the result and wake the UI.
    pub fn set(&self, value: T) {
        *self.lock() = Some(value);
        if let Some(ctx) = &self.ctx {
            ctx.request_repaint();
        }
    }

    /// Take the result if it has arrived.
    pub fn take(&self) -> Option<T> {
        self.lock().take()
    }
}

#[cfg(test)]
mod tests {
    use super::Pending;

    #[test]
    fn set_then_take_once() {
        let p = Pending::<u32>::new(None);
        assert_eq!(p.take(), None);
        let writer = p.clone();
        std::thread::spawn(move || writer.set(7)).join().unwrap();
        assert_eq!(p.take(), Some(7));
        assert_eq!(p.take(), None);
    }
}
