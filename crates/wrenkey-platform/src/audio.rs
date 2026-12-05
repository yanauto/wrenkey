use std::sync::atomic::{AtomicBool, Ordering};

use wrenkey_core::{AudioCapture, AudioChunkCallback, Result};

/// Cross-platform `cpal` audio capture stub (full implementation owned by `worker-platform-builder`).
#[derive(Debug, Default)]
pub struct CpalAudioCapture {
    capturing: AtomicBool,
}

impl CpalAudioCapture {
    pub fn new() -> Self {
        Self::default()
    }
}

impl AudioCapture for CpalAudioCapture {
    fn start_capture(&self, _on_chunk: AudioChunkCallback) -> Result<()> {
        self.capturing.store(true, Ordering::SeqCst);
        Ok(())
    }

    fn stop_capture(&self) {
        self.capturing.store(false, Ordering::SeqCst);
    }

    fn is_capturing(&self) -> bool {
        self.capturing.load(Ordering::SeqCst)
    }
}
