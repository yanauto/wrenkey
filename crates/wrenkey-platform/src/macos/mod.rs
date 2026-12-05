//! macOS native backend: passive `.listenOnly` + `.tailAppendEventTap` `CGEventTap`,
//! zero-suppression `CGEventSource` text injection, and background `AXEditObserver`
//! with 0.25s timeout & system/IME daemon filtering.

pub mod ffi;
pub mod hotkey;
pub mod injector;
pub mod observer;

pub use ffi::{
    frontmost_app_bundle_id, is_accessibility_trusted, is_input_monitoring_granted,
    is_microphone_authorized, read_apple_fn_usage_type,
};
pub use hotkey::MacOsHotkeyMonitor;
pub use injector::{MacOsInjectorTestHooks, MacOsTextInjector};
pub use observer::{AxFocusedTarget, AxTextReadout, FocusedElementProvider, MacOsEditObserver};
