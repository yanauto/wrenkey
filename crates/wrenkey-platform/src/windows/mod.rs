//! Windows native backend: `WH_KEYBOARD_LL` hotkey hook (`RightAlt` default),
//! `SendInput(KEYEVENTF_UNICODE)` + clipboard-preserving `Ctrl+V` injection,
//! and background MTA `IUIAutomation` focused-text observer.

pub mod hotkey;
pub mod injector;
pub mod observer;
pub mod util;

pub use hotkey::WindowsHotkeyMonitor;
pub use injector::WindowsTextInjector;
pub use observer::WindowsEditObserver;
pub use util::frontmost_app_id;
