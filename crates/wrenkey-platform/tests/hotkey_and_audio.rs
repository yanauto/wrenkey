use wrenkey_core::{HotkeyBinding, HotkeyEvent, WrenKeyConstants};
use wrenkey_platform::{
    compute_normalized_rms, downmix_interleaved_f32, downmix_interleaved_i16,
    downmix_interleaved_u16, is_synthetic_event_user_data, split_utf16_safe_chunks, HighPassFilter,
    HotkeyModifiers, HotkeyPhase, HotkeyRawInput, HotkeyRawKind, HotkeyStateMachine,
    InjectionRoute, InjectionTargetProfile, LinearResampler, LogicalKey, TextInjectionRouter,
    SYNTHETIC_USER_DATA_WREN, SYNTHETIC_USER_DATA_WRKY,
};

#[test]
fn fn_hold_debounce_release_and_short_tap() {
    let mut sm = HotkeyStateMachine::new(HotkeyBinding::Fn, 180);
    let fn_down = HotkeyModifiers {
        secondary_fn: true,
        ..Default::default()
    };

    // Short tap (< 180ms) must never trigger HoldStarted or Released.
    assert_eq!(
        sm.handle(HotkeyRawInput::new(
            HotkeyRawKind::FlagsChanged,
            LogicalKey::Fn,
            fn_down,
            0,
            1_000,
        )),
        None
    );
    assert_eq!(
        sm.phase(),
        HotkeyPhase::PendingHold {
            started_at_ms: 1_000
        }
    );
    assert_eq!(sm.poll_hold_threshold(1_120), None);
    assert_eq!(
        sm.handle(HotkeyRawInput::new(
            HotkeyRawKind::FlagsChanged,
            LogicalKey::Fn,
            HotkeyModifiers::default(),
            0,
            1_150,
        )),
        None
    );
    assert_eq!(sm.phase(), HotkeyPhase::Idle);

    // Hold >= 180ms transitions to Recording and releases cleanly.
    assert_eq!(
        sm.handle(HotkeyRawInput::new(
            HotkeyRawKind::FlagsChanged,
            LogicalKey::Fn,
            fn_down,
            0,
            2_000,
        )),
        None
    );
    assert_eq!(sm.poll_hold_threshold(2_179), None);
    assert_eq!(
        sm.poll_hold_threshold(2_180),
        Some(HotkeyEvent::HoldStarted)
    );
    assert_eq!(sm.phase(), HotkeyPhase::Recording);
    assert_eq!(
        sm.handle(HotkeyRawInput::new(
            HotkeyRawKind::FlagsChanged,
            LogicalKey::Fn,
            HotkeyModifiers::default(),
            0,
            2_900,
        )),
        Some(HotkeyEvent::Released)
    );
    assert_eq!(sm.phase(), HotkeyPhase::Idle);
}

#[test]
fn configurable_bindings_right_alt_right_ctrl_capslock_f13_and_custom() {
    let cases = [
        (HotkeyBinding::RightAlt, LogicalKey::RightAlt),
        (HotkeyBinding::RightCtrl, LogicalKey::RightCtrl),
        (HotkeyBinding::CapsLock, LogicalKey::CapsLock),
        (HotkeyBinding::F13, LogicalKey::F13),
        (
            HotkeyBinding::Custom {
                code: "0x7D".to_string(),
            },
            LogicalKey::Other(0x7D),
        ),
    ];

    for (binding, key) in cases {
        let mut sm = HotkeyStateMachine::new(binding.clone(), 180);
        assert_eq!(
            sm.handle(HotkeyRawInput::new(
                HotkeyRawKind::KeyDown,
                key,
                HotkeyModifiers::default(),
                0,
                100,
            )),
            None
        );
        // Key auto-repeat while pending must not restart timer.
        assert_eq!(
            sm.handle(HotkeyRawInput::new(
                HotkeyRawKind::KeyDown,
                key,
                HotkeyModifiers::default(),
                0,
                200,
            )),
            None
        );
        assert_eq!(
            sm.poll_hold_threshold(280),
            Some(HotkeyEvent::HoldStarted),
            "binding {binding:?} failed to start hold"
        );
        assert_eq!(
            sm.handle(HotkeyRawInput::new(
                HotkeyRawKind::KeyUp,
                key,
                HotkeyModifiers::default(),
                0,
                500,
            )),
            Some(HotkeyEvent::Released),
            "binding {binding:?} failed to release"
        );
        assert_eq!(sm.phase(), HotkeyPhase::Idle);
    }
}

#[test]
fn chord_cancellation_on_key_down_and_other_modifier() {
    let mut sm = HotkeyStateMachine::new(HotkeyBinding::Fn, 180);
    let fn_only = HotkeyModifiers {
        secondary_fn: true,
        ..Default::default()
    };

    sm.handle(HotkeyRawInput::new(
        HotkeyRawKind::FlagsChanged,
        LogicalKey::Fn,
        fn_only,
        0,
        1_000,
    ));
    assert_eq!(
        sm.poll_hold_threshold(1_200),
        Some(HotkeyEvent::HoldStarted)
    );

    // Pressing another key while holding Fn cancels recording immediately.
    assert_eq!(
        sm.handle(HotkeyRawInput::new(
            HotkeyRawKind::KeyDown,
            LogicalKey::Other(12),
            fn_only,
            0,
            1_300,
        )),
        Some(HotkeyEvent::ChordCancelled)
    );
    assert_eq!(sm.phase(), HotkeyPhase::ChordCancelled);

    // Releasing Fn after chord cancel returns to Idle without emitting Released.
    assert_eq!(
        sm.handle(HotkeyRawInput::new(
            HotkeyRawKind::FlagsChanged,
            LogicalKey::Fn,
            HotkeyModifiers::default(),
            0,
            1_400,
        )),
        None
    );
    assert_eq!(sm.phase(), HotkeyPhase::Idle);

    // Modifier chord (Fn + Command) also cancels while pending.
    sm.handle(HotkeyRawInput::new(
        HotkeyRawKind::FlagsChanged,
        LogicalKey::Fn,
        fn_only,
        0,
        2_000,
    ));
    assert_eq!(
        sm.handle(HotkeyRawInput::new(
            HotkeyRawKind::FlagsChanged,
            LogicalKey::RightCommand,
            HotkeyModifiers {
                secondary_fn: true,
                command: true,
                ..Default::default()
            },
            0,
            2_050,
        )),
        Some(HotkeyEvent::ChordCancelled)
    );
}

#[test]
fn synthetic_event_loop_guard_ignores_both_wrky_and_wren_tags() {
    assert!(is_synthetic_event_user_data(SYNTHETIC_USER_DATA_WRKY));
    assert!(is_synthetic_event_user_data(SYNTHETIC_USER_DATA_WREN));
    assert!(is_synthetic_event_user_data(
        WrenKeyConstants::SYNTHETIC_EVENT_USER_DATA
    ));
    assert!(!is_synthetic_event_user_data(0));

    let mut sm = HotkeyStateMachine::new(HotkeyBinding::Fn, 180);
    let fn_only = HotkeyModifiers {
        secondary_fn: true,
        ..Default::default()
    };
    sm.handle(HotkeyRawInput::new(
        HotkeyRawKind::FlagsChanged,
        LogicalKey::Fn,
        fn_only,
        0,
        1_000,
    ));
    assert_eq!(
        sm.poll_hold_threshold(1_200),
        Some(HotkeyEvent::HoldStarted)
    );

    // Synthetic keystrokes from WrenKey's own injector must NEVER trip chord cancel.
    for tag in [SYNTHETIC_USER_DATA_WRKY, SYNTHETIC_USER_DATA_WREN] {
        assert_eq!(
            sm.handle(HotkeyRawInput::new(
                HotkeyRawKind::KeyDown,
                LogicalKey::Other(0),
                fn_only,
                tag,
                1_250,
            )),
            None
        );
        assert_eq!(sm.phase(), HotkeyPhase::Recording);
    }

    // Synthetic Return while idle must also be ignored.
    sm.reset();
    for tag in [SYNTHETIC_USER_DATA_WRKY, SYNTHETIC_USER_DATA_WREN] {
        assert_eq!(
            sm.handle(HotkeyRawInput::new(
                HotkeyRawKind::KeyDown,
                LogicalKey::Return,
                HotkeyModifiers::default(),
                tag,
                2_000,
            )),
            None
        );
    }
}

#[test]
fn enter_emits_return_pressed_while_shift_enter_is_ignored() {
    let mut sm = HotkeyStateMachine::new(HotkeyBinding::RightAlt, 180);

    // Plain Return and KeypadEnter emit ReturnPressed while idle.
    assert_eq!(
        sm.handle(HotkeyRawInput::new(
            HotkeyRawKind::KeyDown,
            LogicalKey::Return,
            HotkeyModifiers::default(),
            0,
            100,
        )),
        Some(HotkeyEvent::ReturnPressed)
    );
    assert_eq!(
        sm.handle(HotkeyRawInput::new(
            HotkeyRawKind::KeyDown,
            LogicalKey::KeypadEnter,
            HotkeyModifiers::default(),
            0,
            150,
        )),
        Some(HotkeyEvent::ReturnPressed)
    );

    // Shift+Enter, Ctrl+Enter, Alt+Enter, Cmd+Enter must be ignored (newline / chord, not send).
    let chord_mods = [
        HotkeyModifiers {
            shift: true,
            ..Default::default()
        },
        HotkeyModifiers {
            control: true,
            ..Default::default()
        },
        HotkeyModifiers {
            option: true,
            ..Default::default()
        },
        HotkeyModifiers {
            command: true,
            ..Default::default()
        },
    ];
    for mods in chord_mods {
        assert_eq!(
            sm.handle(HotkeyRawInput::new(
                HotkeyRawKind::KeyDown,
                LogicalKey::Return,
                mods,
                0,
                200,
            )),
            None
        );
    }
}

#[test]
fn resampler_downmix_and_rms_behave_accurately() {
    // Stereo 48kHz -> mono 16kHz across multiple callback chunks.
    let stereo_48k: Vec<f32> = (0..4_800)
        .flat_map(|i| {
            let s = (i as f32 * 0.02).sin() * 0.5;
            [s, s]
        })
        .collect();
    let mono_48k = downmix_interleaved_f32(&stereo_48k, 2);
    assert_eq!(mono_48k.len(), 4_800);

    let mut resampler = LinearResampler::new(48_000, 16_000);
    let mut out_16k = Vec::new();
    for block in mono_48k.chunks(480) {
        resampler.push_mono(block, &mut out_16k);
    }
    assert!((out_16k.len() as isize - 1_600).abs() <= 2);
    assert!(out_16k.iter().all(|s| s.is_finite()));

    let i16_mono = downmix_interleaved_i16(&[i16::MAX, 0, i16::MIN, 0], 2);
    assert_eq!(i16_mono.len(), 2);
    assert!(i16_mono[0] > 0.45 && i16_mono[0] < 0.55);

    let u16_mono = downmix_interleaved_u16(&[u16::MAX, u16::MAX], 2);
    assert_eq!(u16_mono.len(), 1);
    assert!(u16_mono[0] > 0.9);

    assert_eq!(compute_normalized_rms(&[]), 0.0);
    assert_eq!(compute_normalized_rms(&[0.0; 100]), 0.0);
    let speech_rms = compute_normalized_rms(&[0.1; 100]);
    assert!((speech_rms - 0.4).abs() < 0.01);
    assert_eq!(compute_normalized_rms(&[1.0; 100]), 1.0);

    // 80 Hz high-pass filter attenuates low-frequency keycap thump while preserving voice band.
    let mut thump_hpf = HighPassFilter::new_80hz_16k();
    let mut thump: Vec<f32> = (0..8_000)
        .map(|i| (std::f32::consts::TAU * 25.0 * i as f32 / 16_000.0).sin() * 0.25)
        .collect();
    let thump_before = compute_normalized_rms(&thump[1_600..]);
    thump_hpf.process_in_place(&mut thump);
    let thump_after = compute_normalized_rms(&thump[1_600..]);
    assert!(thump_after < thump_before * 0.45);

    let mut voice_hpf = HighPassFilter::new_80hz_16k();
    let mut voice: Vec<f32> = (0..8_000)
        .map(|i| (std::f32::consts::TAU * 440.0 * i as f32 / 16_000.0).sin() * 0.15)
        .collect();
    let voice_before = compute_normalized_rms(&voice[1_600..]);
    voice_hpf.process_in_place(&mut voice);
    let voice_after = compute_normalized_rms(&voice[1_600..]);
    assert!(voice_after > voice_before * 0.92);
}

#[test]
fn utf16_chunking_and_injection_routing_cover_macos_and_windows() {
    let mixed = "你好WrenKey🚀👨‍👩‍👧‍👦Kubernetes语音识别测试1234567890";
    let chunks = split_utf16_safe_chunks(mixed, WrenKeyConstants::MAX_UTF16_CHUNK_SIZE);
    assert!(chunks.len() >= 2);
    assert_eq!(chunks.concat(), mixed);
    for c in &chunks {
        assert!(
            c.encode_utf16().count() <= WrenKeyConstants::MAX_UTF16_CHUNK_SIZE,
            "chunk exceeded 16 UTF-16 code units: {c:?}"
        );
    }

    assert_eq!(
        TextInjectionRouter::profile_for(Some("Code.exe")),
        InjectionTargetProfile::ElectronChromium
    );
    assert_eq!(
        TextInjectionRouter::profile_for(Some("com.microsoft.VSCode")),
        InjectionTargetProfile::ElectronChromium
    );
    assert_eq!(
        TextInjectionRouter::profile_for(Some("WeChat.exe")),
        InjectionTargetProfile::ElectronChromium
    );
    assert_eq!(
        TextInjectionRouter::profile_for(Some("com.apple.Terminal")),
        InjectionTargetProfile::Terminal
    );
    assert_eq!(
        TextInjectionRouter::select_route("hello", false, InjectionTargetProfile::Native, false),
        InjectionRoute::UnicodeChunks
    );
    assert_eq!(
        TextInjectionRouter::select_route("hello", false, InjectionTargetProfile::Native, true),
        InjectionRoute::TransientPaste
    );
    assert_eq!(
        TextInjectionRouter::select_route(
            "你好",
            false,
            InjectionTargetProfile::ElectronChromium,
            false
        ),
        InjectionRoute::TransientPaste
    );
    assert_eq!(
        TextInjectionRouter::select_route(
            "this is definitely more than twelve graphemes",
            true,
            InjectionTargetProfile::Native,
            false
        ),
        InjectionRoute::TransientPaste
    );
}
