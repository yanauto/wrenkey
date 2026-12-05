use std::collections::VecDeque;
use std::ffi::c_void;
use std::ptr;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError, SyncSender};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use core_foundation::mach_port::CFMachPortRef;
use core_foundation::runloop::{
    CFRunLoopAddSource, CFRunLoopGetCurrent, CFRunLoopRef, CFRunLoopRemoveSource,
    CFRunLoopRunInMode, CFRunLoopSourceRef, CFRunLoopStop, CFRunLoopWakeUp,
};
use tokio::sync::broadcast;
use tracing::{info, warn};
use wrenkey_core::{now_epoch_ms, HotkeyBinding, HotkeyEvent, HotkeyMonitor, Result, WrenKeyError};

use crate::hotkey_state::{
    is_synthetic_event_user_data, HotkeyModifiers, HotkeyPhase, HotkeyRawInput, HotkeyRawKind,
    HotkeyStateMachine, LogicalKey,
};
use crate::macos::ffi::{self, OwnedCfRef};

/// Primitive event copied out of `CGEventTapCallBack` with ZERO heap allocation, logging, or locking.
#[derive(Debug, Clone, Copy)]
enum TapSignal {
    KeyEvent {
        event_type: u32,
        key_code: u16,
        flags: u64,
        user_data: i64,
        timestamp_ms: i64,
    },
    TapDisabledByUserInput,
    TapDisabledByTimeout,
    Shutdown,
}

struct TapCallbackContext {
    tx: SyncSender<TapSignal>,
}

/// SAFETY: C callback strictly copies scalar fields and uses non-blocking `SyncSender::try_send`.
/// Zero locks, zero heap allocations, zero logging. Returns `NULL` on tap-disabled notifications.
unsafe extern "C" fn passive_event_tap_callback(
    _proxy: ffi::CGEventTapProxy,
    event_type: ffi::CGEventType,
    event: ffi::CGEventRef,
    user_info: *mut c_void,
) -> ffi::CGEventRef {
    if user_info.is_null() {
        return event;
    }
    let ctx = &*(user_info as *const TapCallbackContext);

    if event_type == ffi::kCGEventTapDisabledByUserInput {
        let _ = ctx.tx.try_send(TapSignal::TapDisabledByUserInput);
        return ptr::null_mut();
    }
    if event_type == ffi::kCGEventTapDisabledByTimeout {
        let _ = ctx.tx.try_send(TapSignal::TapDisabledByTimeout);
        return ptr::null_mut();
    }

    let user_data = ffi::CGEventGetIntegerValueField(event, ffi::kCGEventSourceUserData);
    if is_synthetic_event_user_data(user_data) {
        return event;
    }

    let key_code = ffi::CGEventGetIntegerValueField(event, ffi::kCGKeyboardEventKeycode) as u16;
    let flags = ffi::CGEventGetFlags(event);
    let _ = ctx.tx.try_send(TapSignal::KeyEvent {
        event_type,
        key_code,
        flags,
        user_data,
        timestamp_ms: now_epoch_ms(),
    });
    event
}

#[derive(Clone)]
struct TapHandle {
    tap: OwnedCfRef,
    run_loop: OwnedCfRef,
    should_stop: Arc<AtomicBool>,
}

struct RunningSession {
    tap_handle: Arc<Mutex<Option<TapHandle>>>,
    signal_tx: SyncSender<TapSignal>,
    tap_thread: Option<JoinHandle<()>>,
    worker_thread: Option<JoinHandle<()>>,
}

/// Passive macOS push-to-talk hotkey monitor using `kCGEventTapOptionListenOnly` +
/// `kCGTailAppendEventTap` on `kCGSessionEventTap`, explicitly excluding `NX_SYSDEFINED` (bit 14).
pub struct MacOsHotkeyMonitor {
    binding: HotkeyBinding,
    hold_debounce_ms: u64,
    tx: broadcast::Sender<HotkeyEvent>,
    active_flag: Arc<AtomicBool>,
    next_session_id: AtomicU64,
    session: Mutex<Option<RunningSession>>,
}

impl std::fmt::Debug for MacOsHotkeyMonitor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MacOsHotkeyMonitor")
            .field("binding", &self.binding)
            .field("hold_debounce_ms", &self.hold_debounce_ms)
            .field("active", &self.active_flag.load(Ordering::SeqCst))
            .finish()
    }
}

impl Default for MacOsHotkeyMonitor {
    fn default() -> Self {
        Self::new()
    }
}

impl MacOsHotkeyMonitor {
    pub const EVENT_TAP_LOCATION: ffi::CGEventTapLocation = ffi::kCGSessionEventTap;
    pub const EVENT_TAP_PLACEMENT: ffi::CGEventTapPlacement = ffi::kCGTailAppendEventTap;
    pub const EVENT_TAP_OPTIONS: ffi::CGEventTapOptions = ffi::kCGEventTapOptionListenOnly;
    /// Strictly masks FlagsChanged and KeyDown — NEVER bit 14 (`NX_SYSDEFINED`).
    pub const EVENT_TAP_MASK: ffi::CGEventMask =
        (1u64 << ffi::kCGEventFlagsChanged) | (1u64 << ffi::kCGEventKeyDown);

    const MAX_TIMEOUT_REENABLES_IN_WINDOW: usize = 3;
    const TIMEOUT_WINDOW_MS: i64 = 30_000;
    const TIMEOUT_BACKOFF_MS: [u64; 3] = [100, 250, 500];
    const WATCHDOG_INTERVAL: Duration = Duration::from_millis(1_500);
    const MAX_RECORDING_DURATION_MS: i64 = 180_000;

    pub fn new() -> Self {
        Self::with_config(HotkeyBinding::Fn, 180)
    }

    pub fn with_config(binding: HotkeyBinding, hold_debounce_ms: u64) -> Self {
        let (tx, _) = broadcast::channel(64);
        Self {
            binding,
            hold_debounce_ms,
            tx,
            active_flag: Arc::new(AtomicBool::new(false)),
            next_session_id: AtomicU64::new(1),
            session: Mutex::new(None),
        }
    }

    pub fn is_accessibility_trusted() -> bool {
        ffi::is_accessibility_trusted()
    }

    pub fn is_input_monitoring_granted() -> bool {
        ffi::is_input_monitoring_granted()
    }

    pub fn is_microphone_authorized() -> bool {
        ffi::is_microphone_authorized()
    }

    pub fn read_apple_fn_usage_type() -> Option<i64> {
        ffi::read_apple_fn_usage_type()
    }

    fn stop_tap_handle(handle_arc: &Arc<Mutex<Option<TapHandle>>>) {
        let handle = match handle_arc.lock() {
            Ok(mut g) => g.take(),
            Err(_) => None,
        };
        if let Some(h) = handle {
            h.should_stop.store(true, Ordering::SeqCst);
            let tap = h.tap.as_ptr() as CFMachPortRef;
            let rl = h.run_loop.as_ptr() as CFRunLoopRef;
            unsafe {
                if !tap.is_null() {
                    ffi::CGEventTapEnable(tap, false);
                }
                if !rl.is_null() {
                    CFRunLoopStop(rl);
                    CFRunLoopWakeUp(rl);
                }
            }
        }
    }
}

impl Drop for MacOsHotkeyMonitor {
    fn drop(&mut self) {
        self.stop();
    }
}

impl HotkeyMonitor for MacOsHotkeyMonitor {
    fn start(&self) -> Result<()> {
        let mut guard = self
            .session
            .lock()
            .map_err(|_| WrenKeyError::Platform("hotkey monitor mutex poisoned".to_string()))?;
        if guard.is_some() && self.active_flag.load(Ordering::SeqCst) {
            return Ok(());
        }
        // Clean up any dead session whose tap detached asynchronously.
        if let Some(mut stale) = guard.take() {
            Self::stop_tap_handle(&stale.tap_handle);
            let _ = stale.signal_tx.try_send(TapSignal::Shutdown);
            if let Some(t) = stale.tap_thread.take() {
                let _ = t.join();
            }
            if let Some(w) = stale.worker_thread.take() {
                let _ = w.join();
            }
        }

        if !Self::is_accessibility_trusted() {
            return Err(WrenKeyError::Platform(
                "Accessibility permission is required to monitor global hotkeys on macOS"
                    .to_string(),
            ));
        }

        let session_id = self.next_session_id.fetch_add(1, Ordering::SeqCst);
        let (signal_tx, signal_rx) = mpsc::sync_channel::<TapSignal>(256);
        let (ready_tx, ready_rx) = mpsc::sync_channel::<Result<()>>(1);
        let tap_handle: Arc<Mutex<Option<TapHandle>>> = Arc::new(Mutex::new(None));

        let tap_handle_for_tap = Arc::clone(&tap_handle);
        let signal_tx_for_tap = signal_tx.clone();
        let active_for_tap = Arc::clone(&self.active_flag);

        // Create CGEventTap strictly inside `tap_thread` before `CFRunLoopRun()` so the Mach port
        // is serviced immediately and CallbackContext outlives CFRunLoopRun() + CFMachPortInvalidate().
        let tap_thread = thread::Builder::new()
            .name("wrenkey-cgeventtap".to_string())
            .spawn(move || {
                let ctx = Box::new(TapCallbackContext {
                    tx: signal_tx_for_tap,
                });
                let ctx_ptr = Box::into_raw(ctx);

                let tap = unsafe {
                    ffi::CGEventTapCreate(
                        Self::EVENT_TAP_LOCATION,
                        Self::EVENT_TAP_PLACEMENT,
                        Self::EVENT_TAP_OPTIONS,
                        Self::EVENT_TAP_MASK,
                        passive_event_tap_callback,
                        ctx_ptr.cast(),
                    )
                };
                if tap.is_null() {
                    unsafe { drop(Box::from_raw(ctx_ptr)) };
                    let _ = ready_tx.send(Err(WrenKeyError::Platform(
                        "CGEventTapCreate failed (check Accessibility / Input Monitoring)"
                            .to_string(),
                    )));
                    return;
                }

                let source: CFRunLoopSourceRef =
                    unsafe { ffi::CFMachPortCreateRunLoopSource(ptr::null(), tap, 0) };
                if source.is_null() {
                    unsafe {
                        ffi::CGEventTapEnable(tap, false);
                        ffi::CFMachPortInvalidate(tap);
                        core_foundation::base::CFRelease(tap.cast());
                        drop(Box::from_raw(ctx_ptr));
                    }
                    let _ = ready_tx.send(Err(WrenKeyError::Platform(
                        "CFMachPortCreateRunLoopSource failed".to_string(),
                    )));
                    return;
                }

                let rl = unsafe { CFRunLoopGetCurrent() };
                let mode = ffi::runloop_mode_common();
                let default_mode = ffi::runloop_mode_default();
                let should_stop = Arc::new(AtomicBool::new(false));
                unsafe {
                    CFRunLoopAddSource(rl, source, mode);
                    ffi::CGEventTapEnable(tap, true);
                }

                let retained_tap = unsafe { OwnedCfRef::from_get_rule(tap.cast()) };
                let retained_rl = unsafe { OwnedCfRef::from_get_rule(rl.cast()) };
                if let (Some(rtap), Some(rrl)) = (retained_tap, retained_rl) {
                    if let Ok(mut h) = tap_handle_for_tap.lock() {
                        *h = Some(TapHandle {
                            tap: rtap,
                            run_loop: rrl,
                            should_stop: Arc::clone(&should_stop),
                        });
                    }
                }
                active_for_tap.store(true, Ordering::SeqCst);
                let _ = ready_tx.send(Ok(()));

                while !should_stop.load(Ordering::SeqCst) {
                    unsafe { CFRunLoopRunInMode(default_mode, 0.25, 0) };
                }

                unsafe {
                    ffi::CGEventTapEnable(tap, false);
                    CFRunLoopRemoveSource(rl, source, mode);
                    ffi::CFMachPortInvalidate(tap);
                    core_foundation::base::CFRelease(source.cast());
                    core_foundation::base::CFRelease(tap.cast());
                    drop(Box::from_raw(ctx_ptr));
                }

                if let Ok(mut h) = tap_handle_for_tap.lock() {
                    *h = None;
                }
                active_for_tap.store(false, Ordering::SeqCst);
            })
            .map_err(|e| WrenKeyError::Platform(format!("failed to spawn tap thread: {e}")))?;

        match ready_rx.recv_timeout(Duration::from_secs(2)) {
            Ok(Ok(())) => {}
            Ok(Err(err)) => {
                let _ = tap_thread.join();
                return Err(err);
            }
            Err(_) => {
                Self::stop_tap_handle(&tap_handle);
                let _ = tap_thread.join();
                return Err(WrenKeyError::Platform(
                    "timed out starting macOS CGEventTap".to_string(),
                ));
            }
        }

        let binding = self.binding.clone();
        let hold_debounce_ms = self.hold_debounce_ms;
        let tx = self.tx.clone();
        let tap_handle_for_worker = Arc::clone(&tap_handle);
        let active_for_worker = Arc::clone(&self.active_flag);

        let worker_thread = match thread::Builder::new()
            .name("wrenkey-hotkey-worker".to_string())
            .spawn(move || {
                run_hotkey_worker(
                    binding,
                    hold_debounce_ms,
                    signal_rx,
                    tx,
                    tap_handle_for_worker,
                    active_for_worker,
                );
            }) {
            Ok(handle) => handle,
            Err(e) => {
                Self::stop_tap_handle(&tap_handle);
                let _ = tap_thread.join();
                return Err(WrenKeyError::Platform(format!(
                    "failed to spawn hotkey worker thread: {e}"
                )));
            }
        };

        if let Some(fn_usage) = Self::read_apple_fn_usage_type() {
            if fn_usage != 0 && self.binding == HotkeyBinding::Fn {
                warn!(
                    apple_fn_usage_type = fn_usage,
                    "macOS Globe/Fn key is not set to Do Nothing"
                );
            }
        }
        info!(session_id, binding = ?self.binding, "MacOsHotkeyMonitor started (listenOnly tail tap)");

        *guard = Some(RunningSession {
            tap_handle,
            signal_tx,
            tap_thread: Some(tap_thread),
            worker_thread: Some(worker_thread),
        });
        Ok(())
    }

    fn stop(&self) {
        let taken = match self.session.lock() {
            Ok(mut guard) => guard.take(),
            Err(_) => None,
        };
        self.active_flag.store(false, Ordering::SeqCst);

        if let Some(mut sess) = taken {
            Self::stop_tap_handle(&sess.tap_handle);
            let _ = sess.signal_tx.try_send(TapSignal::Shutdown);
            if let Some(t) = sess.tap_thread.take() {
                let _ = t.join();
            }
            if let Some(w) = sess.worker_thread.take() {
                let _ = w.join();
            }
        }
    }

    fn subscribe(&self) -> broadcast::Receiver<HotkeyEvent> {
        self.tx.subscribe()
    }

    fn is_active(&self) -> bool {
        if !self.active_flag.load(Ordering::SeqCst) {
            return false;
        }
        let Ok(guard) = self.session.lock() else {
            return false;
        };
        let Some(ref sess) = *guard else {
            return false;
        };
        let Ok(h) = sess.tap_handle.lock() else {
            return false;
        };
        match *h {
            Some(ref th) => unsafe {
                ffi::CFMachPortIsValid(th.tap.as_ptr() as CFMachPortRef) != 0
            },
            _ => false,
        }
    }
}

fn run_hotkey_worker(
    binding: HotkeyBinding,
    hold_debounce_ms: u64,
    signal_rx: mpsc::Receiver<TapSignal>,
    tx: broadcast::Sender<HotkeyEvent>,
    tap_handle: Arc<Mutex<Option<TapHandle>>>,
    active_flag: Arc<AtomicBool>,
) {
    let mut sm = HotkeyStateMachine::new(binding.clone(), hold_debounce_ms);
    let mut timeout_history_ms: VecDeque<i64> = VecDeque::new();
    let mut pending_reenable_at: Option<Instant> = None;
    let mut next_watchdog = Instant::now() + MacOsHotkeyMonitor::WATCHDOG_INTERVAL;
    let mut recording_started_at_ms: Option<i64> = None;
    let mut consecutive_trigger_up_checks: u32 = 0;

    loop {
        let now = Instant::now();
        let mut wait_until = next_watchdog;

        if let HotkeyPhase::PendingHold { started_at_ms } = sm.phase() {
            let elapsed = now_epoch_ms().saturating_sub(started_at_ms).max(0) as u64;
            let remain = hold_debounce_ms.saturating_sub(elapsed);
            let debounce_deadline = now + Duration::from_millis(remain);
            if debounce_deadline < wait_until {
                wait_until = debounce_deadline;
            }
        }

        if let Some(reenable_at) = pending_reenable_at {
            if reenable_at < wait_until {
                wait_until = reenable_at;
            }
        }

        let timeout = wait_until.saturating_duration_since(now);
        match signal_rx.recv_timeout(timeout) {
            Ok(TapSignal::Shutdown) | Err(RecvTimeoutError::Disconnected) => {
                break;
            }
            Ok(TapSignal::TapDisabledByUserInput) => {
                warn!("CGEventTap disabled by user/system input; detaching without re-enabling");
                if sm.phase() == HotkeyPhase::Recording {
                    let _ = tx.send(HotkeyEvent::ChordCancelled);
                }
                sm.reset();
                MacOsHotkeyMonitor::stop_tap_handle(&tap_handle);
                active_flag.store(false, Ordering::SeqCst);
                break;
            }
            Ok(TapSignal::TapDisabledByTimeout) => {
                let now_ms = now_epoch_ms();
                while let Some(&front) = timeout_history_ms.front() {
                    if now_ms.saturating_sub(front) > MacOsHotkeyMonitor::TIMEOUT_WINDOW_MS {
                        timeout_history_ms.pop_front();
                    } else {
                        break;
                    }
                }
                timeout_history_ms.push_back(now_ms);
                let count = timeout_history_ms.len();
                let trusted = ffi::is_accessibility_trusted();
                let valid = tap_is_valid(&tap_handle);

                if !trusted || !valid || count > MacOsHotkeyMonitor::MAX_TIMEOUT_REENABLES_IN_WINDOW
                {
                    warn!(
                        trusted,
                        valid,
                        count,
                        "CGEventTap timeout circuit breaker tripped; detaching permanently"
                    );
                    if sm.phase() == HotkeyPhase::Recording {
                        let _ = tx.send(HotkeyEvent::ChordCancelled);
                    }
                    sm.reset();
                    MacOsHotkeyMonitor::stop_tap_handle(&tap_handle);
                    active_flag.store(false, Ordering::SeqCst);
                    break;
                }

                let backoff_ms = MacOsHotkeyMonitor::TIMEOUT_BACKOFF_MS
                    [(count - 1).min(MacOsHotkeyMonitor::TIMEOUT_BACKOFF_MS.len() - 1)];
                warn!(
                    backoff_ms,
                    count, "CGEventTap disabled by timeout; scheduling backed-off re-enable"
                );
                pending_reenable_at = Some(Instant::now() + Duration::from_millis(backoff_ms));
            }
            Ok(TapSignal::KeyEvent {
                event_type,
                key_code,
                flags,
                user_data,
                timestamp_ms,
            }) => {
                let kind = if event_type == ffi::kCGEventFlagsChanged {
                    HotkeyRawKind::FlagsChanged
                } else if event_type == ffi::kCGEventKeyDown {
                    HotkeyRawKind::KeyDown
                } else {
                    continue;
                };

                let raw = HotkeyRawInput::new(
                    kind,
                    map_macos_keycode(key_code),
                    map_macos_flags(flags),
                    user_data,
                    timestamp_ms,
                );
                let prev_phase = sm.phase();
                let emitted = sm.handle(raw);
                let new_phase = sm.phase();

                if prev_phase != new_phase {
                    if new_phase == HotkeyPhase::Recording {
                        recording_started_at_ms = Some(timestamp_ms);
                        consecutive_trigger_up_checks = 0;
                    } else {
                        recording_started_at_ms = None;
                        consecutive_trigger_up_checks = 0;
                    }
                }
                if let Some(ev) = emitted {
                    let _ = tx.send(ev);
                }
            }
            Err(RecvTimeoutError::Timeout) => {}
        }

        // Check hold debounce threshold.
        if let Some(ev) = sm.poll_hold_threshold(now_epoch_ms()) {
            if ev == HotkeyEvent::HoldStarted {
                recording_started_at_ms = Some(now_epoch_ms());
                consecutive_trigger_up_checks = 0;
            }
            let _ = tx.send(ev);
        }

        // Check backed-off timeout re-enable.
        if let Some(reenable_at) = pending_reenable_at {
            if Instant::now() >= reenable_at {
                pending_reenable_at = None;
                if ffi::is_accessibility_trusted() {
                    if let Ok(h) = tap_handle.lock() {
                        if let Some(ref th) = *h {
                            let tap = th.tap.as_ptr() as CFMachPortRef;
                            if unsafe { ffi::CFMachPortIsValid(tap) != 0 } {
                                unsafe { ffi::CGEventTapEnable(tap, true) };
                            }
                        }
                    }
                } else {
                    MacOsHotkeyMonitor::stop_tap_handle(&tap_handle);
                    active_flag.store(false, Ordering::SeqCst);
                    break;
                }
            }
        }

        // Periodic 1.5s TCC + stuck-key watchdog.
        if Instant::now() >= next_watchdog {
            next_watchdog = Instant::now() + MacOsHotkeyMonitor::WATCHDOG_INTERVAL;
            let trusted = ffi::is_accessibility_trusted();
            let valid = tap_is_valid(&tap_handle);
            if !trusted || !valid {
                warn!(
                    trusted,
                    valid, "Accessibility trust lost or CGEventTap invalidated; detaching tap"
                );
                if sm.phase() == HotkeyPhase::Recording {
                    let _ = tx.send(HotkeyEvent::ChordCancelled);
                }
                sm.reset();
                MacOsHotkeyMonitor::stop_tap_handle(&tap_handle);
                active_flag.store(false, Ordering::SeqCst);
                break;
            }

            if sm.phase() == HotkeyPhase::Recording {
                let now_ms = now_epoch_ms();
                let hid_flags =
                    unsafe { ffi::CGEventSourceFlagsState(ffi::kCGEventSourceStateHIDSystemState) };
                if let Some(held) = is_binding_physically_held(&binding, hid_flags) {
                    if held {
                        consecutive_trigger_up_checks = 0;
                    } else {
                        consecutive_trigger_up_checks += 1;
                    }
                }
                let elapsed_ms = now_ms.saturating_sub(recording_started_at_ms.unwrap_or(now_ms));
                if consecutive_trigger_up_checks >= 2
                    || elapsed_ms >= MacOsHotkeyMonitor::MAX_RECORDING_DURATION_MS
                {
                    warn!(
                        consecutive_trigger_up_checks,
                        elapsed_ms, "Auto-releasing stuck macOS recording state via watchdog"
                    );
                    sm.reset();
                    recording_started_at_ms = None;
                    consecutive_trigger_up_checks = 0;
                    let _ = tx.send(HotkeyEvent::Released);
                }
            }
        }
    }
}

fn tap_is_valid(tap_handle: &Arc<Mutex<Option<TapHandle>>>) -> bool {
    let Ok(h) = tap_handle.lock() else {
        return false;
    };
    match *h {
        Some(ref th) => unsafe { ffi::CFMachPortIsValid(th.tap.as_ptr() as CFMachPortRef) != 0 },
        _ => false,
    }
}

fn is_binding_physically_held(
    binding: &HotkeyBinding,
    hid_flags: ffi::CGEventFlags,
) -> Option<bool> {
    match binding {
        HotkeyBinding::Fn => Some((hid_flags & ffi::kCGEventFlagMaskSecondaryFn) != 0),
        HotkeyBinding::RightAlt => Some((hid_flags & ffi::kCGEventFlagMaskAlternate) != 0),
        HotkeyBinding::RightCtrl => Some((hid_flags & ffi::kCGEventFlagMaskControl) != 0),
        HotkeyBinding::RightCommand => Some((hid_flags & ffi::kCGEventFlagMaskCommand) != 0),
        HotkeyBinding::CapsLock => Some((hid_flags & ffi::kCGEventFlagMaskAlphaShift) != 0),
        HotkeyBinding::F13 | HotkeyBinding::Custom { .. } => None,
    }
}

pub fn map_macos_keycode(key_code: u16) -> LogicalKey {
    match key_code {
        ffi::kVK_Function => LogicalKey::Fn,
        ffi::kVK_RightOption => LogicalKey::RightAlt,
        ffi::kVK_RightControl => LogicalKey::RightCtrl,
        ffi::kVK_RightCommand => LogicalKey::RightCommand,
        ffi::kVK_CapsLock => LogicalKey::CapsLock,
        ffi::kVK_F13 => LogicalKey::F13,
        ffi::kVK_Return => LogicalKey::Return,
        ffi::kVK_ANSI_KeypadEnter => LogicalKey::KeypadEnter,
        other => LogicalKey::Other(other),
    }
}

pub fn map_macos_flags(flags: ffi::CGEventFlags) -> HotkeyModifiers {
    HotkeyModifiers {
        secondary_fn: (flags & ffi::kCGEventFlagMaskSecondaryFn) != 0,
        command: (flags & ffi::kCGEventFlagMaskCommand) != 0,
        control: (flags & ffi::kCGEventFlagMaskControl) != 0,
        option: (flags & ffi::kCGEventFlagMaskAlternate) != 0,
        shift: (flags & ffi::kCGEventFlagMaskShift) != 0,
        caps_lock: (flags & ffi::kCGEventFlagMaskAlphaShift) != 0,
    }
}
