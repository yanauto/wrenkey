//! Windows native backend: `WH_KEYBOARD_LL` hotkey hook (`RightAlt` default),
//! `SendInput(KEYEVENTF_UNICODE)` + clipboard-preserving `Ctrl+V` injection,
//! and background MTA `IUIAutomation` focused-text observer (owned by `worker-platform-builder`).

use tokio::sync::broadcast;
use wrenkey_core::{HotkeyEvent, HotkeyMonitor, Result};

#[derive(Debug)]
pub struct WindowsHotkeyMonitor {
    tx: broadcast::Sender<HotkeyEvent>,
}

impl Default for WindowsHotkeyMonitor {
    fn default() -> Self {
        Self::new()
    }
}

impl WindowsHotkeyMonitor {
    pub fn new() -> Self {
        let (tx, _) = broadcast::channel(32);
        Self { tx }
    }
}

impl HotkeyMonitor for WindowsHotkeyMonitor {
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
