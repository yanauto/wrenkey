pub mod audio;
pub mod pipeline;
pub mod simulated;

#[cfg(target_os = "macos")]
pub mod macos;

#[cfg(target_os = "windows")]
pub mod windows;

pub use audio::CpalAudioCapture;
pub use pipeline::VoicePipelineCoordinator;
pub use simulated::SimulatedFocusedEditor;
