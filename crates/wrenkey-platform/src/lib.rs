pub mod audio;
pub mod hotkey_state;
pub mod pipeline;
pub mod router;
pub mod simulated;

#[cfg(target_os = "macos")]
pub mod macos;

#[cfg(target_os = "windows")]
pub mod windows;

pub use audio::{
    compute_normalized_rms, downmix_interleaved_f32, downmix_interleaved_i16,
    downmix_interleaved_u16, CpalAudioCapture, HighPassFilter, LinearResampler,
    HIGH_PASS_80HZ_16K_ALPHA,
};
pub use hotkey_state::{
    is_synthetic_event_user_data, HotkeyModifiers, HotkeyPhase, HotkeyRawInput, HotkeyRawKind,
    HotkeyStateMachine, LogicalKey, SYNTHETIC_USER_DATA_WREN, SYNTHETIC_USER_DATA_WRKY,
};
pub use pipeline::{FrontmostAppProvider, VoicePipelineCoordinator};
pub use router::{
    split_utf16_safe_chunks, InjectionRoute, InjectionTargetProfile, TextInjectionRouter,
};
pub use simulated::{AppliedDeltaRecord, SimulatedFocusedEditor};
