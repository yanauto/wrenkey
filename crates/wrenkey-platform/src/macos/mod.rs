//! macOS native backend: passive `.listenOnly` + `.tailAppendEventTap` `CGEventTap`,
//! zero-suppression `CGEventSource` text injection, and background `AXEditObserver`
//! with 0.25s timeout & daemon filtering (full implementation owned by `worker-platform-builder`).

use tokio::sync::broadcast;
use wrenkey_core::{HotkeyEvent, HotkeyMonitor, Result};

#[derive(Debug)]
pub struct MacOsHotkeyMonitor {
    tx: broadcast::Sender<HotkeyEvent>,
}

impl Default for MacOsHotkeyMonitor {
    fn default() -> Self {
        Self::new()
    }
}

impl MacOsHotkeyMonitor {
    pub fn new() -> Self {
        let (tx, _) = broadcast::channel(32);
        Self { tx }
    }
}

impl HotkeyMonitor for MacOsHotkeyMonitor {
    fn start(&self) -> Result<()> {
        Ok(())
    }

    fn stop(&self) {}

    fn subscribe(&self) -> broadcast::Receiver<HotkeyEvent> {
        self.tx.subscribe()
    }

    fn is_active(&self) -> bool {
        false
    }
}
