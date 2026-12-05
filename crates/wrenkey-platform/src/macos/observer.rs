use std::collections::HashSet;
use std::ffi::c_void;
use std::ptr;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError, SyncSender};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use core_foundation::base::{CFIndex, CFRange, CFRelease, CFTypeRef, TCFType};
use core_foundation::number::CFNumber;
use core_foundation::runloop::{
    CFRunLoopAddSource, CFRunLoopGetCurrent, CFRunLoopRef, CFRunLoopRemoveSource,
    CFRunLoopRunInMode, CFRunLoopSourceContext, CFRunLoopStop, CFRunLoopWakeUp,
};
use core_foundation::string::{CFString, CFStringRef};
use wrenkey_core::{
    now_epoch_ms, EditEndReason, EditFinalizedCallback, FocusedTextObserver, InsertionAnchor,
    ObservedEditSession, PreInsertionContext, Utf16Range, WrenKeyConfig, WrenKeyConstants,
};

use crate::macos::ffi::{self, OwnedCfRef};
use crate::router::TextInjectionRouter;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AxTextReadout {
    pub text: String,
    pub selected_range: Option<Utf16Range>,
    pub total_char_count: usize,
    pub window_origin_offset: usize,
}

#[derive(Clone)]
pub struct AxFocusedTarget {
    pub pid: libc::pid_t,
    pub bundle_id: String,
    pub element: OwnedCfRef,
}

pub type FocusedElementProvider = Arc<dyn Fn() -> Option<AxFocusedTarget> + Send + Sync>;

enum ObserverCmd {
    ValueChanged(u64),
    FocusChanged(u64),
    ReturnPressed,
    NextHotkeyPressed,
    Stop,
}

struct AxCallbackContext {
    token: u64,
    tx: SyncSender<ObserverCmd>,
}

/// SAFETY: Never performs synchronous AX IPC or teardown inside `AXObserverCallback`.
unsafe extern "C" fn ax_observer_callback(
    _observer: ffi::AXObserverRef,
    _element: ffi::AXUIElementRef,
    notification: CFStringRef,
    refcon: *mut c_void,
) {
    if refcon.is_null() || notification.is_null() {
        return;
    }
    let ctx = &*(refcon as *const AxCallbackContext);
    let Some(name) = ffi::cfstring_ref_to_rust(notification) else {
        return;
    };
    if name == "AXValueChanged" {
        let _ = ctx.tx.try_send(ObserverCmd::ValueChanged(ctx.token));
    } else if name == "AXFocusedUIElementChanged" {
        let _ = ctx.tx.try_send(ObserverCmd::FocusChanged(ctx.token));
    }
}

#[derive(Clone)]
struct AxRunLoopHandle {
    run_loop: OwnedCfRef,
    should_stop: Arc<AtomicBool>,
}

struct ActiveAxSession {
    cmd_tx: SyncSender<ObserverCmd>,
    ax_runloop: Arc<Mutex<Option<AxRunLoopHandle>>>,
    ax_thread: Option<JoinHandle<()>>,
    worker_thread: Option<JoinHandle<()>>,
}

/// Deadlock-proof macOS Accessibility (`AXUIElement` / `AXObserver`) focused-text observer.
/// Runs strictly on dedicated background threads with 0.25s `AXUIElementSetMessagingTimeout`
/// on every element and hard-blocks self PID, secure password fields, and system/IME daemons.
pub struct MacOsEditObserver {
    config: WrenKeyConfig,
    focused_provider: Option<FocusedElementProvider>,
    allow_self_pid_for_testing: bool,
    manual_ax_pids: Mutex<HashSet<libc::pid_t>>,
    next_token: AtomicU64,
    active: Mutex<Option<ActiveAxSession>>,
}

impl Default for MacOsEditObserver {
    fn default() -> Self {
        Self::new(WrenKeyConfig::default())
    }
}

impl MacOsEditObserver {
    pub const AX_MESSAGING_TIMEOUT_SECS: f32 = 0.25;
    pub const MAX_FULL_VALUE_CHARS: usize = 20_000;
    pub const LARGE_DOC_WINDOW_RADIUS: usize = 500;
    pub const DEFAULT_CONTEXT_WINDOW_CHARS: usize = 64;

    const DISALLOWED_EXACT_BUNDLE_IDS: &'static [&'static str] = &[
        "com.apple.dock",
        "com.apple.systemuiserver",
        "com.apple.controlcenter",
        "com.apple.spotlight",
        "com.apple.loginwindow",
        "com.apple.securityagent",
        "com.apple.coreservicesuiagent",
        "com.apple.windowmanager",
        "com.apple.windowserver",
        "windowserver",
        "com.apple.usernotificationcenter",
        "com.apple.notificationcenterui",
        "com.apple.universalaccessauthwarn",
        WrenKeyConstants::APP_BUNDLE_ID,
    ];

    const DISALLOWED_BUNDLE_PREFIXES: &'static [&'static str] = &["com.apple.inputmethod."];

    const CONTAINER_ROLES_WITHOUT_DIRECT_READ: &'static [&'static str] = &[
        "AXWebArea",
        "AXGroup",
        "AXWindow",
        "AXApplication",
        "AXScrollArea",
        "AXDocument",
    ];

    pub fn new(config: WrenKeyConfig) -> Self {
        Self {
            config,
            focused_provider: None,
            allow_self_pid_for_testing: false,
            manual_ax_pids: Mutex::new(HashSet::new()),
            next_token: AtomicU64::new(1),
            active: Mutex::new(None),
        }
    }

    pub fn with_provider(config: WrenKeyConfig, provider: FocusedElementProvider) -> Self {
        Self {
            config,
            focused_provider: Some(provider),
            allow_self_pid_for_testing: false,
            manual_ax_pids: Mutex::new(HashSet::new()),
            next_token: AtomicU64::new(1),
            active: Mutex::new(None),
        }
    }

    pub fn is_disallowed_target(pid: libc::pid_t, bundle_id: Option<&str>) -> bool {
        Self::is_disallowed_target_with_current_pid(pid, bundle_id, unsafe { libc::getpid() })
    }

    pub fn is_disallowed_target_with_current_pid(
        pid: libc::pid_t,
        bundle_id: Option<&str>,
        current_pid: libc::pid_t,
    ) -> bool {
        if pid <= 0 || pid == current_pid {
            return true;
        }
        Self::is_disallowed_system_bundle_id(bundle_id)
    }

    pub fn is_disallowed_system_bundle_id(bundle_id: Option<&str>) -> bool {
        let Some(raw) = bundle_id.map(str::trim).filter(|s| !s.is_empty()) else {
            return false;
        };
        let lower = raw.to_ascii_lowercase();
        if Self::DISALLOWED_EXACT_BUNDLE_IDS
            .iter()
            .any(|b| b.eq_ignore_ascii_case(&lower))
        {
            return true;
        }
        Self::DISALLOWED_BUNDLE_PREFIXES
            .iter()
            .any(|p| lower.starts_with(p))
    }

    pub fn is_secure_role(role: Option<&str>, subrole: Option<&str>) -> bool {
        matches!(role, Some("AXSecureTextField" | "AXSecureTextArea"))
            || matches!(subrole, Some("AXSecureTextField" | "AXSecureTextArea"))
    }

    pub fn extract_context(
        text: &str,
        cursor_utf16_offset: usize,
        window_origin_offset: usize,
        window_chars: usize,
    ) -> (String, String, usize) {
        let local_utf16 = cursor_utf16_offset.saturating_sub(window_origin_offset);
        let mut utf16_seen = 0usize;
        let mut byte_split = text.len();
        for (byte_idx, ch) in text.char_indices() {
            if utf16_seen >= local_utf16 {
                byte_split = byte_idx;
                break;
            }
            utf16_seen += ch.len_utf16();
        }
        if utf16_seen < local_utf16 {
            byte_split = text.len();
        }

        let prefix = &text[..byte_split];
        let suffix = &text[byte_split..];

        let before: String = prefix
            .chars()
            .rev()
            .take(window_chars)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect();
        let after: String = suffix.chars().take(window_chars).collect();
        (before, after, cursor_utf16_offset)
    }

    pub fn read_text_value(
        element: &OwnedCfRef,
        anchor_offset_hint: Option<usize>,
    ) -> Option<AxTextReadout> {
        let el = element.as_ptr();
        apply_messaging_timeout(el);

        let selected_range = read_selected_range(el);
        let char_count = read_int_attribute(el, "AXNumberOfCharacters");

        if let Some(count) = char_count {
            if count > Self::MAX_FULL_VALUE_CHARS {
                let pivot = selected_range
                    .map(|r| r.location)
                    .or(anchor_offset_hint)
                    .unwrap_or(count);
                let start = pivot
                    .saturating_sub(Self::LARGE_DOC_WINDOW_RADIUS)
                    .min(count);
                let end = pivot
                    .saturating_add(Self::LARGE_DOC_WINDOW_RADIUS)
                    .min(count);
                let len = end.saturating_sub(start);
                if let Some(windowed) = read_string_for_range(el, start, len) {
                    return Some(AxTextReadout {
                        text: windowed,
                        selected_range,
                        total_char_count: count,
                        window_origin_offset: start,
                    });
                }
                // Never fetch an unbounded AXValue on huge documents.
                return None;
            }
        }

        if char_count.is_none() {
            if let Some(role) = read_string_attribute(el, "AXRole") {
                if Self::CONTAINER_ROLES_WITHOUT_DIRECT_READ.contains(&role.as_str()) {
                    if let Some(range) = selected_range {
                        let start = range.location.saturating_sub(Self::LARGE_DOC_WINDOW_RADIUS);
                        let len = Self::LARGE_DOC_WINDOW_RADIUS * 2;
                        if let Some(windowed) = read_string_for_range(el, start, len) {
                            let utf16_len = windowed.encode_utf16().count();
                            return Some(AxTextReadout {
                                text: windowed,
                                selected_range,
                                total_char_count: start + utf16_len,
                                window_origin_offset: start,
                            });
                        }
                    }
                    return None;
                }
            }
        }

        let str_val = read_string_attribute(el, "AXValue")?;
        let total = char_count.unwrap_or_else(|| str_val.encode_utf16().count());
        Some(AxTextReadout {
            text: str_val,
            selected_range,
            total_char_count: total,
            window_origin_offset: 0,
        })
    }

    fn is_target_allowed(&self, pid: libc::pid_t, bundle_id: Option<&str>) -> bool {
        if pid <= 0 {
            return false;
        }
        if pid == unsafe { libc::getpid() } && !self.allow_self_pid_for_testing {
            return false;
        }
        !Self::is_disallowed_system_bundle_id(bundle_id)
    }

    fn resolve_focused_target(&self, allow_manual_ax_enable: bool) -> Option<AxFocusedTarget> {
        if let Some(ref provider) = self.focused_provider {
            let target = provider()?;
            if !self.is_target_allowed(target.pid, Some(&target.bundle_id)) {
                return None;
            }
            apply_messaging_timeout(target.element.as_ptr());
            return Some(target);
        }

        if !ffi::is_accessibility_trusted() {
            return None;
        }

        let (frontmost_pid, frontmost_bundle) = ffi::frontmost_app_info()?;
        if !self.is_target_allowed(frontmost_pid, Some(&frontmost_bundle)) {
            return None;
        }

        let system_wide =
            unsafe { OwnedCfRef::from_create_rule(ffi::AXUIElementCreateSystemWide()) }?;
        apply_messaging_timeout(system_wide.as_ptr());

        let focused_attr = CFString::new("AXFocusedUIElement");
        let mut focused_ref: CFTypeRef = ptr::null();
        let mut err = unsafe {
            ffi::AXUIElementCopyAttributeValue(
                system_wide.as_ptr(),
                focused_attr.as_concrete_TypeRef(),
                &mut focused_ref,
            )
        };

        let is_electron = TextInjectionRouter::is_electron_or_chromium(Some(&frontmost_bundle));
        let mut needs_manual_retry = false;

        if allow_manual_ax_enable {
            let already_enabled = self
                .manual_ax_pids
                .lock()
                .map(|s| s.contains(&frontmost_pid))
                .unwrap_or(true);
            if !already_enabled {
                if err != ffi::kAXErrorSuccess || focused_ref.is_null() {
                    needs_manual_retry = is_electron;
                } else if is_electron {
                    apply_messaging_timeout(focused_ref);
                    if let Some(role) = read_string_attribute(focused_ref, "AXRole") {
                        if matches!(role.as_str(), "AXWebArea" | "AXApplication" | "AXWindow") {
                            needs_manual_retry = true;
                        }
                    }
                }
            }
        }

        if needs_manual_retry {
            if !focused_ref.is_null() {
                unsafe { CFRelease(focused_ref) };
                focused_ref = ptr::null();
            }
            if let Ok(mut cache) = self.manual_ax_pids.lock() {
                if cache.len() >= 64 {
                    cache.clear();
                }
                cache.insert(frontmost_pid);
            }
            if let Some(ax_app) = unsafe {
                OwnedCfRef::from_create_rule(ffi::AXUIElementCreateApplication(frontmost_pid))
            } {
                apply_messaging_timeout(ax_app.as_ptr());
                let manual_attr = CFString::new("AXManualAccessibility");
                unsafe {
                    let _ = ffi::AXUIElementSetAttributeValue(
                        ax_app.as_ptr(),
                        manual_attr.as_concrete_TypeRef(),
                        ffi::kCFBooleanTrue,
                    );
                }
            }
            err = unsafe {
                ffi::AXUIElementCopyAttributeValue(
                    system_wide.as_ptr(),
                    focused_attr.as_concrete_TypeRef(),
                    &mut focused_ref,
                )
            };
        }

        if err != ffi::kAXErrorSuccess || focused_ref.is_null() {
            if !focused_ref.is_null() {
                unsafe { CFRelease(focused_ref) };
            }
            return None;
        }
        if unsafe { ffi::CFGetTypeID(focused_ref) != ffi::AXUIElementGetTypeID() } {
            unsafe { CFRelease(focused_ref) };
            return None;
        }

        let element = unsafe { OwnedCfRef::from_create_rule(focused_ref) }?;
        apply_messaging_timeout(element.as_ptr());

        let mut resolved_pid: libc::pid_t = 0;
        let pid_err = unsafe { ffi::AXUIElementGetPid(element.as_ptr(), &mut resolved_pid) };
        if pid_err != ffi::kAXErrorSuccess || resolved_pid <= 0 {
            resolved_pid = frontmost_pid;
        }
        let resolved_bundle = ffi::bundle_id_for_pid(resolved_pid).unwrap_or_else(|| {
            if resolved_pid == frontmost_pid {
                frontmost_bundle.clone()
            } else {
                String::new()
            }
        });

        if !self.is_target_allowed(resolved_pid, Some(&resolved_bundle)) {
            return None;
        }

        Some(AxFocusedTarget {
            pid: resolved_pid,
            bundle_id: resolved_bundle,
            element,
        })
    }
}

impl Drop for MacOsEditObserver {
    fn drop(&mut self) {
        self.stop_observing();
    }
}

impl FocusedTextObserver for MacOsEditObserver {
    fn capture_pre_insertion_context(&self) -> Option<PreInsertionContext> {
        let target = self.resolve_focused_target(true)?;
        let role = read_string_attribute(target.element.as_ptr(), "AXRole");
        let subrole = read_string_attribute(target.element.as_ptr(), "AXSubrole");
        if Self::is_secure_role(role.as_deref(), subrole.as_deref()) {
            return Some(PreInsertionContext {
                app_bundle_id: target.bundle_id,
                context_before: String::new(),
                context_after: String::new(),
                insert_offset: 0,
                is_secure_field: true,
            });
        }
        if TextInjectionRouter::is_terminal(Some(&target.bundle_id)) {
            return Some(PreInsertionContext {
                app_bundle_id: target.bundle_id,
                context_before: String::new(),
                context_after: String::new(),
                insert_offset: 0,
                is_secure_field: false,
            });
        }

        let Some(readout) = Self::read_text_value(&target.element, None) else {
            return Some(PreInsertionContext {
                app_bundle_id: target.bundle_id,
                context_before: String::new(),
                context_after: String::new(),
                insert_offset: 0,
                is_secure_field: false,
            });
        };

        let cursor_offset = readout
            .selected_range
            .map(|r| r.location)
            .unwrap_or_else(|| readout.window_origin_offset + readout.text.encode_utf16().count());
        let (before, after, offset) = Self::extract_context(
            &readout.text,
            cursor_offset,
            readout.window_origin_offset,
            Self::DEFAULT_CONTEXT_WINDOW_CHARS,
        );
        Some(PreInsertionContext {
            app_bundle_id: target.bundle_id,
            context_before: before,
            context_after: after,
            insert_offset: offset,
            is_secure_field: false,
        })
    }

    fn start_observing(&self, anchor: InsertionAnchor, on_finalized: EditFinalizedCallback) {
        self.stop_observing();

        let Some(target) = self.resolve_focused_target(true) else {
            return;
        };
        let role = read_string_attribute(target.element.as_ptr(), "AXRole");
        let subrole = read_string_attribute(target.element.as_ptr(), "AXSubrole");
        if Self::is_secure_role(role.as_deref(), subrole.as_deref()) {
            return;
        }
        if TextInjectionRouter::is_terminal(Some(&target.bundle_id)) {
            return;
        }
        let Some(initial_readout) =
            Self::read_text_value(&target.element, Some(anchor.insert_offset))
        else {
            return;
        };
        let Some(app_element) = (unsafe {
            OwnedCfRef::from_create_rule(ffi::AXUIElementCreateApplication(target.pid))
        }) else {
            return;
        };
        apply_messaging_timeout(app_element.as_ptr());

        let token = self.next_token.fetch_add(1, Ordering::SeqCst);
        let (cmd_tx, cmd_rx) = mpsc::sync_channel::<ObserverCmd>(64);
        let ax_runloop: Arc<Mutex<Option<AxRunLoopHandle>>> = Arc::new(Mutex::new(None));
        let ax_should_stop = Arc::new(AtomicBool::new(false));

        let ax_rl_clone = Arc::clone(&ax_runloop);
        let ax_stop_clone = Arc::clone(&ax_should_stop);
        let cmd_tx_ax = cmd_tx.clone();
        let el_for_ax = target.element.clone();
        let app_for_ax = app_element.clone();
        let target_pid = target.pid;

        // Dedicated background CFRunLoop thread for AXObserver (NEVER CFRunLoopGetMain()).
        let ax_thread = thread::Builder::new()
            .name("wrenkey-ax-runloop".to_string())
            .spawn(move || {
                let mut observer: ffi::AXObserverRef = ptr::null();
                let err = unsafe {
                    ffi::AXObserverCreate(target_pid, ax_observer_callback, &mut observer)
                };
                if err != ffi::kAXErrorSuccess || observer.is_null() {
                    return;
                }
                let ctx = Box::new(AxCallbackContext {
                    token,
                    tx: cmd_tx_ax,
                });
                let ctx_ptr = Box::into_raw(ctx);

                let val_notif = CFString::new("AXValueChanged");
                let focus_notif = CFString::new("AXFocusedUIElementChanged");
                let rl = unsafe { CFRunLoopGetCurrent() };
                let mode = ffi::runloop_mode_default();

                extern "C" fn noop_perform(_info: *const c_void) {}
                let mut keep_alive_ctx = CFRunLoopSourceContext {
                    version: 0,
                    info: ptr::null_mut(),
                    retain: None,
                    release: None,
                    copyDescription: None,
                    equal: None,
                    hash: None,
                    schedule: None,
                    cancel: None,
                    perform: noop_perform,
                };
                let keep_alive =
                    unsafe { ffi::CFRunLoopSourceCreate(ptr::null(), 0, &mut keep_alive_ctx) };

                unsafe {
                    let _ = ffi::AXObserverAddNotification(
                        observer,
                        el_for_ax.as_ptr(),
                        val_notif.as_concrete_TypeRef(),
                        ctx_ptr.cast(),
                    );
                    let _ = ffi::AXObserverAddNotification(
                        observer,
                        app_for_ax.as_ptr(),
                        focus_notif.as_concrete_TypeRef(),
                        ctx_ptr.cast(),
                    );
                    let obs_source = ffi::AXObserverGetRunLoopSource(observer);
                    if !obs_source.is_null() {
                        CFRunLoopAddSource(rl, obs_source, mode);
                    }
                    if !keep_alive.is_null() {
                        CFRunLoopAddSource(rl, keep_alive, mode);
                    }
                }

                if let Some(retained_rl) = unsafe { OwnedCfRef::from_get_rule(rl.cast()) } {
                    if let Ok(mut g) = ax_rl_clone.lock() {
                        *g = Some(AxRunLoopHandle {
                            run_loop: retained_rl,
                            should_stop: Arc::clone(&ax_stop_clone),
                        });
                    }
                }

                while !ax_stop_clone.load(Ordering::SeqCst) {
                    unsafe { CFRunLoopRunInMode(mode, 0.25, 0) };
                }

                unsafe {
                    let _ = ffi::AXObserverRemoveNotification(
                        observer,
                        el_for_ax.as_ptr(),
                        val_notif.as_concrete_TypeRef(),
                    );
                    let _ = ffi::AXObserverRemoveNotification(
                        observer,
                        app_for_ax.as_ptr(),
                        focus_notif.as_concrete_TypeRef(),
                    );
                    let obs_source = ffi::AXObserverGetRunLoopSource(observer);
                    if !obs_source.is_null() {
                        CFRunLoopRemoveSource(rl, obs_source, mode);
                    }
                    if !keep_alive.is_null() {
                        CFRunLoopRemoveSource(rl, keep_alive, mode);
                        CFRelease(keep_alive.cast());
                    }
                    CFRelease(observer);
                    drop(Box::from_raw(ctx_ptr));
                }

                if let Ok(mut g) = ax_rl_clone.lock() {
                    *g = None;
                }
            })
            .ok();

        let poll_interval =
            Duration::from_millis(self.config.edit_fallback_poll_interval_ms.max(100));
        let quiet_duration = Duration::from_millis(self.config.edit_quiet_finalize_ms.max(100));
        let hard_timeout = Duration::from_secs(self.config.edit_watch_timeout_secs.max(1));
        let ax_rl_for_worker = Arc::clone(&ax_runloop);
        let watched_element = target.element.clone();
        let initial_text = initial_readout.text;

        let worker_thread = thread::Builder::new()
            .name("wrenkey-ax-observer".to_string())
            .spawn(move || {
                run_observation_worker(
                    token,
                    target_pid,
                    watched_element,
                    anchor,
                    initial_text,
                    poll_interval,
                    quiet_duration,
                    hard_timeout,
                    cmd_rx,
                    ax_rl_for_worker,
                    on_finalized,
                );
            })
            .ok();

        if let Ok(mut guard) = self.active.lock() {
            *guard = Some(ActiveAxSession {
                cmd_tx,
                ax_runloop,
                ax_thread,
                worker_thread,
            });
        }
    }

    fn notify_non_synthetic_return(&self) {
        if let Ok(guard) = self.active.lock() {
            if let Some(ref sess) = *guard {
                let _ = sess.cmd_tx.try_send(ObserverCmd::ReturnPressed);
            }
        }
    }

    fn notify_next_hotkey_pressed(&self) {
        if let Ok(guard) = self.active.lock() {
            if let Some(ref sess) = *guard {
                let _ = sess.cmd_tx.try_send(ObserverCmd::NextHotkeyPressed);
            }
        }
    }

    fn stop_observing(&self) {
        let taken = match self.active.lock() {
            Ok(mut guard) => guard.take(),
            Err(_) => None,
        };
        if let Some(mut sess) = taken {
            let _ = sess.cmd_tx.try_send(ObserverCmd::Stop);
            stop_ax_runloop(&sess.ax_runloop);
            if let Some(w) = sess.worker_thread.take() {
                let _ = w.join();
            }
            if let Some(ax) = sess.ax_thread.take() {
                let _ = ax.join();
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn run_observation_worker(
    token: u64,
    target_pid: libc::pid_t,
    watched_element: OwnedCfRef,
    anchor: InsertionAnchor,
    initial_text: String,
    poll_interval: Duration,
    quiet_duration: Duration,
    hard_timeout: Duration,
    cmd_rx: mpsc::Receiver<ObserverCmd>,
    ax_runloop: Arc<Mutex<Option<AxRunLoopHandle>>>,
    on_finalized: EditFinalizedCallback,
) {
    let mut last_observed = initial_text.clone();
    let mut last_non_empty = if initial_text.trim().is_empty() {
        anchor.inserted_text.clone()
    } else {
        initial_text.clone()
    };
    let hard_deadline = Instant::now() + hard_timeout;
    let mut quiet_deadline: Option<Instant> = None;
    let mut next_poll = Instant::now() + poll_interval;

    let poll_text =
        |last_obs: &mut String, last_ne: &mut String, quiet_dl: &mut Option<Instant>| {
            if let Some(readout) =
                MacOsEditObserver::read_text_value(&watched_element, Some(anchor.insert_offset))
            {
                if readout.text != *last_obs {
                    *last_obs = readout.text.clone();
                    if !readout.text.trim().is_empty() {
                        *last_ne = readout.text;
                    }
                    if *last_obs != initial_text {
                        *quiet_dl = Some(Instant::now() + quiet_duration);
                    }
                }
            }
        };

    let end_reason: Option<EditEndReason> = loop {
        let now = Instant::now();
        if now >= hard_deadline {
            poll_text(&mut last_observed, &mut last_non_empty, &mut quiet_deadline);
            break Some(EditEndReason::Timeout);
        }
        if let Some(qd) = quiet_deadline {
            if now >= qd {
                poll_text(&mut last_observed, &mut last_non_empty, &mut quiet_deadline);
                break Some(EditEndReason::QuietAfterEdit);
            }
        }

        let mut next_wake = hard_deadline.min(next_poll);
        if let Some(qd) = quiet_deadline {
            next_wake = next_wake.min(qd);
        }
        let wait = next_wake.saturating_duration_since(now);

        match cmd_rx.recv_timeout(wait) {
            Ok(ObserverCmd::Stop) | Err(RecvTimeoutError::Disconnected) => {
                break None;
            }
            Ok(ObserverCmd::ValueChanged(t)) if t == token => {
                poll_text(&mut last_observed, &mut last_non_empty, &mut quiet_deadline);
            }
            Ok(ObserverCmd::FocusChanged(t)) if t == token => {
                if !is_element_still_focused(&watched_element) {
                    poll_text(&mut last_observed, &mut last_non_empty, &mut quiet_deadline);
                    break Some(EditEndReason::FocusChanged);
                }
            }
            Ok(ObserverCmd::ReturnPressed) => {
                poll_text(&mut last_observed, &mut last_non_empty, &mut quiet_deadline);
                break Some(EditEndReason::ReturnPressed);
            }
            Ok(ObserverCmd::NextHotkeyPressed) => {
                poll_text(&mut last_observed, &mut last_non_empty, &mut quiet_deadline);
                break Some(EditEndReason::NextHotkeyPressed);
            }
            Ok(_) => {}
            Err(RecvTimeoutError::Timeout) => {
                if Instant::now() >= next_poll {
                    next_poll = Instant::now() + poll_interval;
                    if let Some((front_pid, _)) = ffi::frontmost_app_info() {
                        if front_pid != target_pid {
                            poll_text(&mut last_observed, &mut last_non_empty, &mut quiet_deadline);
                            break Some(EditEndReason::FocusChanged);
                        }
                    }
                    poll_text(&mut last_observed, &mut last_non_empty, &mut quiet_deadline);
                }
            }
        }
    };

    stop_ax_runloop(&ax_runloop);

    if let Some(reason) = end_reason {
        let session = ObservedEditSession {
            anchor,
            final_observed_text: last_observed,
            last_non_empty_observed_text: last_non_empty,
            end_reason: reason,
            observed_at_ms: now_epoch_ms(),
        };
        on_finalized(session);
    }
}

fn stop_ax_runloop(ax_runloop: &Arc<Mutex<Option<AxRunLoopHandle>>>) {
    let handle = match ax_runloop.lock() {
        Ok(mut g) => g.take(),
        Err(_) => None,
    };
    if let Some(h) = handle {
        h.should_stop.store(true, Ordering::SeqCst);
        let rl_ptr = h.run_loop.as_ptr() as CFRunLoopRef;
        if !rl_ptr.is_null() {
            unsafe {
                CFRunLoopStop(rl_ptr);
                CFRunLoopWakeUp(rl_ptr);
            }
        }
    }
}

fn is_element_still_focused(watched: &OwnedCfRef) -> bool {
    let Some(system_wide) =
        (unsafe { OwnedCfRef::from_create_rule(ffi::AXUIElementCreateSystemWide()) })
    else {
        return false;
    };
    apply_messaging_timeout(system_wide.as_ptr());
    let focused_attr = CFString::new("AXFocusedUIElement");
    let mut focused_ref: CFTypeRef = ptr::null();
    let err = unsafe {
        ffi::AXUIElementCopyAttributeValue(
            system_wide.as_ptr(),
            focused_attr.as_concrete_TypeRef(),
            &mut focused_ref,
        )
    };
    if err != ffi::kAXErrorSuccess || focused_ref.is_null() {
        if !focused_ref.is_null() {
            unsafe { CFRelease(focused_ref) };
        }
        return false;
    }
    let same = unsafe { ffi::CFEqual(focused_ref, watched.as_ptr()) != 0 };
    unsafe { CFRelease(focused_ref) };
    same
}

fn apply_messaging_timeout(element: ffi::AXUIElementRef) {
    if !element.is_null() {
        unsafe {
            let _ = ffi::AXUIElementSetMessagingTimeout(
                element,
                MacOsEditObserver::AX_MESSAGING_TIMEOUT_SECS,
            );
        }
    }
}

fn read_string_attribute(element: ffi::AXUIElementRef, attribute: &str) -> Option<String> {
    let attr = CFString::new(attribute);
    let mut value_ref: CFTypeRef = ptr::null();
    let err = unsafe {
        ffi::AXUIElementCopyAttributeValue(element, attr.as_concrete_TypeRef(), &mut value_ref)
    };
    if err != ffi::kAXErrorSuccess || value_ref.is_null() {
        if !value_ref.is_null() {
            unsafe { CFRelease(value_ref) };
        }
        return None;
    }
    let is_str = unsafe { ffi::CFGetTypeID(value_ref) == CFString::type_id() };
    let out = if is_str {
        unsafe { ffi::cfstring_ref_to_rust(value_ref.cast()) }
    } else {
        None
    };
    unsafe { CFRelease(value_ref) };
    out
}

fn read_int_attribute(element: ffi::AXUIElementRef, attribute: &str) -> Option<usize> {
    let attr = CFString::new(attribute);
    let mut value_ref: CFTypeRef = ptr::null();
    let err = unsafe {
        ffi::AXUIElementCopyAttributeValue(element, attr.as_concrete_TypeRef(), &mut value_ref)
    };
    if err != ffi::kAXErrorSuccess || value_ref.is_null() {
        if !value_ref.is_null() {
            unsafe { CFRelease(value_ref) };
        }
        return None;
    }
    let is_num = unsafe { ffi::CFGetTypeID(value_ref) == CFNumber::type_id() };
    if is_num {
        let num = unsafe { CFNumber::wrap_under_create_rule(value_ref.cast()) };
        num.to_i64().and_then(|v| usize::try_from(v).ok())
    } else {
        unsafe { CFRelease(value_ref) };
        None
    }
}

fn read_selected_range(element: ffi::AXUIElementRef) -> Option<Utf16Range> {
    let attr = CFString::new("AXSelectedTextRange");
    let mut value_ref: CFTypeRef = ptr::null();
    let err = unsafe {
        ffi::AXUIElementCopyAttributeValue(element, attr.as_concrete_TypeRef(), &mut value_ref)
    };
    if err != ffi::kAXErrorSuccess || value_ref.is_null() {
        if !value_ref.is_null() {
            unsafe { CFRelease(value_ref) };
        }
        return None;
    }
    let is_ax_val = unsafe { ffi::CFGetTypeID(value_ref) == ffi::AXValueGetTypeID() };
    let mut range: CFRange = ffi::empty_cfrange();
    let ok = is_ax_val
        && unsafe {
            ffi::AXValueGetValue(
                value_ref,
                ffi::kAXValueTypeCFRange,
                (&mut range as *mut CFRange).cast(),
            )
        };
    unsafe { CFRelease(value_ref) };
    if ok {
        Some(Utf16Range::new(
            range.location.max(0) as usize,
            range.length.max(0) as usize,
        ))
    } else {
        None
    }
}

fn read_string_for_range(
    element: ffi::AXUIElementRef,
    location: usize,
    length: usize,
) -> Option<String> {
    let ax_range = ffi::cf_range_to_ax_value(location as CFIndex, length as CFIndex)?;
    let attr = CFString::new("AXStringForRange");
    let mut result_ref: CFTypeRef = ptr::null();
    let err = unsafe {
        ffi::AXUIElementCopyParameterizedAttributeValue(
            element,
            attr.as_concrete_TypeRef(),
            ax_range.as_ptr(),
            &mut result_ref,
        )
    };
    if err != ffi::kAXErrorSuccess || result_ref.is_null() {
        if !result_ref.is_null() {
            unsafe { CFRelease(result_ref) };
        }
        return None;
    }
    let is_str = unsafe { ffi::CFGetTypeID(result_ref) == CFString::type_id() };
    let out = if is_str {
        unsafe { ffi::cfstring_ref_to_rust(result_ref.cast()) }
    } else {
        None
    };
    unsafe { CFRelease(result_ref) };
    out
}
