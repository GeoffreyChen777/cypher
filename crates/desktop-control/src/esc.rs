//! RAII guard for the global physical `Esc` kill-switch monitor.

/// Active guard for a running physical `Esc` monitor (`CGEventTap` on macOS).
///
/// Stopping or dropping the guard disables the event tap, stops its background
/// `CFRunLoop`, and joins the monitor thread.
pub struct EscMonitorGuard {
    on_stop: Option<Box<dyn FnOnce() + Send>>,
}

impl std::fmt::Debug for EscMonitorGuard {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EscMonitorGuard")
            .field("active", &self.is_active())
            .finish()
    }
}

impl EscMonitorGuard {
    /// Wrap a teardown closure executed at most once on [`Self::stop`] or [`Drop`].
    pub fn new(on_stop: impl FnOnce() + Send + 'static) -> Self {
        Self {
            on_stop: Some(Box::new(on_stop)),
        }
    }

    /// True if the monitor has not yet been stopped.
    pub fn is_active(&self) -> bool {
        self.on_stop.is_some()
    }

    /// Explicitly stop the monitor (idempotent).
    pub fn stop(&mut self) {
        if let Some(stop_fn) = self.on_stop.take() {
            stop_fn();
        }
    }
}

impl Drop for EscMonitorGuard {
    fn drop(&mut self) {
        self.stop();
    }
}
