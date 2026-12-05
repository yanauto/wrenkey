#![allow(non_camel_case_types, non_upper_case_globals, dead_code)]

use std::ffi::{c_char, c_double, c_float, c_int, c_long, c_void, CStr, CString};
use std::ptr;

use core_foundation::base::{CFIndex, CFRange, CFRelease, CFRetain, CFTypeID, CFTypeRef, TCFType};
use core_foundation::mach_port::CFMachPortRef;
use core_foundation::number::CFNumber;
use core_foundation::runloop::{
    CFRunLoopMode, CFRunLoopRef, CFRunLoopSourceContext, CFRunLoopSourceRef,
};
use core_foundation::string::{CFString, CFStringRef};

// -------------------------------------------------------------------------
// CoreGraphics / Quartz Event Services constants (verified against macOS SDK)
// -------------------------------------------------------------------------

pub type CGEventRef = *mut c_void;
pub type CGEventSourceRef = *mut c_void;
pub type CGEventTapProxy = *mut c_void;
pub type CGEventMask = u64;
pub type CGEventFlags = u64;
pub type CGKeyCode = u16;
pub type CGEventType = u32;
pub type CGEventField = u32;
pub type CGEventTapLocation = u32;
pub type CGEventTapPlacement = u32;
pub type CGEventTapOptions = u32;
pub type CGEventSourceStateID = i32;
pub type CGEventSuppressionState = u32;
pub type CGEventFilterMask = u32;

pub const kCGHIDEventTap: CGEventTapLocation = 0;
pub const kCGSessionEventTap: CGEventTapLocation = 1;
pub const kCGAnnotatedSessionEventTap: CGEventTapLocation = 2;

pub const kCGHeadInsertEventTap: CGEventTapPlacement = 0;
pub const kCGTailAppendEventTap: CGEventTapPlacement = 1;

pub const kCGEventTapOptionDefault: CGEventTapOptions = 0;
pub const kCGEventTapOptionListenOnly: CGEventTapOptions = 1;

pub const kCGEventKeyDown: CGEventType = 10;
pub const kCGEventFlagsChanged: CGEventType = 12;
pub const kCGEventTapDisabledByTimeout: CGEventType = 0xFFFF_FFFE;
pub const kCGEventTapDisabledByUserInput: CGEventType = 0xFFFF_FFFF;

pub const kCGKeyboardEventKeycode: CGEventField = 9;
pub const kCGEventSourceUserData: CGEventField = 42;

pub const kCGEventSourceStatePrivate: CGEventSourceStateID = -1;
pub const kCGEventSourceStateHIDSystemState: CGEventSourceStateID = 1;

pub const kCGEventSuppressionStateSuppressionInterval: CGEventSuppressionState = 0;
pub const kCGEventSuppressionStateRemoteMouseDrag: CGEventSuppressionState = 1;

pub const kCGEventFilterMaskPermitLocalMouseEvents: CGEventFilterMask = 0x0000_0001;
pub const kCGEventFilterMaskPermitLocalKeyboardEvents: CGEventFilterMask = 0x0000_0002;
pub const kCGEventFilterMaskPermitSystemDefinedEvents: CGEventFilterMask = 0x0000_0004;
pub const kCGEventFilterMaskPermitAllEvents: CGEventFilterMask =
    kCGEventFilterMaskPermitLocalMouseEvents
        | kCGEventFilterMaskPermitLocalKeyboardEvents
        | kCGEventFilterMaskPermitSystemDefinedEvents;

pub const kCGEventFlagMaskAlphaShift: CGEventFlags = 0x0001_0000;
pub const kCGEventFlagMaskShift: CGEventFlags = 0x0002_0000;
pub const kCGEventFlagMaskControl: CGEventFlags = 0x0004_0000;
pub const kCGEventFlagMaskAlternate: CGEventFlags = 0x0008_0000;
pub const kCGEventFlagMaskCommand: CGEventFlags = 0x0010_0000;
pub const kCGEventFlagMaskSecondaryFn: CGEventFlags = 0x0080_0000;

// macOS Carbon virtual keycodes
pub const kVK_ANSI_V: CGKeyCode = 0x09;
pub const kVK_Return: CGKeyCode = 0x24;
pub const kVK_Delete: CGKeyCode = 0x33;
pub const kVK_RightCommand: CGKeyCode = 0x36;
pub const kVK_CapsLock: CGKeyCode = 0x39;
pub const kVK_RightOption: CGKeyCode = 0x3D;
pub const kVK_RightControl: CGKeyCode = 0x3E;
pub const kVK_Function: CGKeyCode = 0x3F;
pub const kVK_ANSI_KeypadEnter: CGKeyCode = 0x4C;
pub const kVK_F13: CGKeyCode = 0x69;

pub type CGEventTapCallBack = unsafe extern "C" fn(
    proxy: CGEventTapProxy,
    event_type: CGEventType,
    event: CGEventRef,
    user_info: *mut c_void,
) -> CGEventRef;

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct CGEventTapInformation {
    pub event_tap_id: u32,
    pub tap_point: u32,
    pub options: u32,
    pub events_of_interest: u64,
    pub tapping_process: libc::pid_t,
    pub process_being_tapped: libc::pid_t,
    pub enabled: bool,
    pub min_usec_latency: f32,
    pub avg_usec_latency: f32,
    pub max_usec_latency: f32,
}

#[link(name = "CoreGraphics", kind = "framework")]
extern "C" {
    pub fn CGEventTapCreate(
        tap: CGEventTapLocation,
        place: CGEventTapPlacement,
        options: CGEventTapOptions,
        events_of_interest: CGEventMask,
        callback: CGEventTapCallBack,
        user_info: *mut c_void,
    ) -> CFMachPortRef;
    pub fn CGEventTapEnable(tap: CFMachPortRef, enable: bool);
    pub fn CGGetEventTapList(
        max_number_of_taps: u32,
        tap_list: *mut CGEventTapInformation,
        event_tap_count: *mut u32,
    ) -> i32;

    pub fn CGEventGetFlags(event: CGEventRef) -> CGEventFlags;
    pub fn CGEventSetFlags(event: CGEventRef, flags: CGEventFlags);
    pub fn CGEventGetIntegerValueField(event: CGEventRef, field: CGEventField) -> i64;
    pub fn CGEventSetIntegerValueField(event: CGEventRef, field: CGEventField, value: i64);
    pub fn CGEventCreateKeyboardEvent(
        source: CGEventSourceRef,
        virtual_key: CGKeyCode,
        key_down: bool,
    ) -> CGEventRef;
    pub fn CGEventKeyboardSetUnicodeString(
        event: CGEventRef,
        string_length: usize,
        unicode_string: *const u16,
    );
    pub fn CGEventPost(tap: CGEventTapLocation, event: CGEventRef);

    pub fn CGEventSourceCreate(state_id: CGEventSourceStateID) -> CGEventSourceRef;
    pub fn CGEventSourceFlagsState(state_id: CGEventSourceStateID) -> CGEventFlags;
    pub fn CGEventSourceSetLocalEventsSuppressionInterval(
        source: CGEventSourceRef,
        seconds: c_double,
    );
    pub fn CGEventSourceGetLocalEventsSuppressionInterval(source: CGEventSourceRef) -> c_double;
    pub fn CGEventSourceSetLocalEventsFilterDuringSuppressionState(
        source: CGEventSourceRef,
        filter: CGEventFilterMask,
        state: CGEventSuppressionState,
    );
    pub fn CGEventSourceGetLocalEventsFilterDuringSuppressionState(
        source: CGEventSourceRef,
        state: CGEventSuppressionState,
    ) -> CGEventFilterMask;

    pub fn CGPreflightListenEventAccess() -> bool;
}

// -------------------------------------------------------------------------
// CoreFoundation helpers
// -------------------------------------------------------------------------

#[link(name = "CoreFoundation", kind = "framework")]
extern "C" {
    pub static kCFBooleanTrue: CFTypeRef;
    pub fn CFEqual(cf1: CFTypeRef, cf2: CFTypeRef) -> u8;
    pub fn CFGetTypeID(cf: CFTypeRef) -> CFTypeID;
    pub fn CFMachPortIsValid(port: CFMachPortRef) -> u8;
    pub fn CFMachPortInvalidate(port: CFMachPortRef);
    pub fn CFMachPortCreateRunLoopSource(
        allocator: *const c_void,
        port: CFMachPortRef,
        order: CFIndex,
    ) -> CFRunLoopSourceRef;
    pub fn CFRunLoopSourceCreate(
        allocator: *const c_void,
        order: CFIndex,
        context: *mut CFRunLoopSourceContext,
    ) -> CFRunLoopSourceRef;
    pub fn CFRunLoopPerformBlock(rl: CFRunLoopRef, mode: CFTypeRef, block: *const c_void);
    pub fn CFPreferencesCopyAppValue(key: CFStringRef, application_id: CFStringRef) -> CFTypeRef;
}

// -------------------------------------------------------------------------
// ApplicationServices (Accessibility / AXUIElement / AXObserver)
// -------------------------------------------------------------------------

pub type AXUIElementRef = *const c_void;
pub type AXObserverRef = *const c_void;
pub type AXValueRef = *const c_void;
pub type AXError = i32;
pub type AXValueType = u32;

pub const kAXErrorSuccess: AXError = 0;
pub const kAXValueTypeCFRange: AXValueType = 4;

pub type AXObserverCallback = unsafe extern "C" fn(
    observer: AXObserverRef,
    element: AXUIElementRef,
    notification: CFStringRef,
    refcon: *mut c_void,
);

#[link(name = "ApplicationServices", kind = "framework")]
extern "C" {
    pub fn AXIsProcessTrusted() -> bool;
    pub fn AXUIElementGetTypeID() -> CFTypeID;
    pub fn AXValueGetTypeID() -> CFTypeID;
    pub fn AXUIElementCreateSystemWide() -> AXUIElementRef;
    pub fn AXUIElementCreateApplication(pid: libc::pid_t) -> AXUIElementRef;
    pub fn AXUIElementGetPid(element: AXUIElementRef, pid: *mut libc::pid_t) -> AXError;
    pub fn AXUIElementSetMessagingTimeout(
        element: AXUIElementRef,
        timeout_in_seconds: c_float,
    ) -> AXError;
    pub fn AXUIElementCopyAttributeValue(
        element: AXUIElementRef,
        attribute: CFStringRef,
        value: *mut CFTypeRef,
    ) -> AXError;
    pub fn AXUIElementSetAttributeValue(
        element: AXUIElementRef,
        attribute: CFStringRef,
        value: CFTypeRef,
    ) -> AXError;
    pub fn AXUIElementCopyParameterizedAttributeValue(
        element: AXUIElementRef,
        parameterized_attribute: CFStringRef,
        parameter: CFTypeRef,
        result: *mut CFTypeRef,
    ) -> AXError;
    pub fn AXValueCreate(value_type: AXValueType, value_ptr: *const c_void) -> AXValueRef;
    pub fn AXValueGetValue(
        value: AXValueRef,
        value_type: AXValueType,
        value_ptr: *mut c_void,
    ) -> bool;

    pub fn AXObserverCreate(
        application: libc::pid_t,
        callback: AXObserverCallback,
        out_observer: *mut AXObserverRef,
    ) -> AXError;
    pub fn AXObserverAddNotification(
        observer: AXObserverRef,
        element: AXUIElementRef,
        notification: CFStringRef,
        refcon: *mut c_void,
    ) -> AXError;
    pub fn AXObserverRemoveNotification(
        observer: AXObserverRef,
        element: AXUIElementRef,
        notification: CFStringRef,
    ) -> AXError;
    pub fn AXObserverGetRunLoopSource(observer: AXObserverRef) -> CFRunLoopSourceRef;
}

// -------------------------------------------------------------------------
// Carbon (Text Input Sources for CJK IME detection)
// -------------------------------------------------------------------------

pub type TISInputSourceRef = *const c_void;

#[link(name = "Carbon", kind = "framework")]
extern "C" {
    pub static kTISPropertyInputSourceType: CFStringRef;
    pub static kTISPropertyInputSourceID: CFStringRef;
    pub static kTISTypeKeyboardInputMode: CFStringRef;

    pub fn TISCopyCurrentKeyboardInputSource() -> TISInputSourceRef;
    pub fn TISGetInputSourceProperty(
        input_source: TISInputSourceRef,
        property_key: CFStringRef,
    ) -> *const c_void;
}

// -------------------------------------------------------------------------
// libdispatch (safe main-queue check for HIToolbox TIS queries)
// -------------------------------------------------------------------------

extern "C" {
    pub static _dispatch_main_q: c_void;
    pub fn dispatch_async_f(
        queue: *const c_void,
        context: *mut c_void,
        work: extern "C" fn(*mut c_void),
    );
    pub fn pthread_main_np() -> c_int;
}

// -------------------------------------------------------------------------
// Objective-C Runtime + Foundation / AppKit / AVFoundation links
// -------------------------------------------------------------------------

#[link(name = "Foundation", kind = "framework")]
extern "C" {}

#[link(name = "AppKit", kind = "framework")]
extern "C" {}

#[link(name = "AVFoundation", kind = "framework")]
extern "C" {}

#[link(name = "objc")]
extern "C" {
    pub fn objc_getClass(name: *const c_char) -> *mut c_void;
    pub fn sel_registerName(name: *const c_char) -> *mut c_void;
    pub fn objc_msgSend();
    pub fn objc_autoreleasePoolPush() -> *mut c_void;
    pub fn objc_autoreleasePoolPop(pool: *mut c_void);
}

pub struct AutoreleasePool(*mut c_void);

impl Default for AutoreleasePool {
    fn default() -> Self {
        Self::new()
    }
}

impl AutoreleasePool {
    pub fn new() -> Self {
        Self(unsafe { objc_autoreleasePoolPush() })
    }
}

impl Drop for AutoreleasePool {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { objc_autoreleasePoolPop(self.0) };
        }
    }
}

pub(crate) unsafe fn objc_cls(name: &str) -> *mut c_void {
    let cstr = CString::new(name).expect("valid class name");
    objc_getClass(cstr.as_ptr())
}

pub(crate) unsafe fn objc_sel(name: &str) -> *mut c_void {
    let cstr = CString::new(name).expect("valid selector name");
    sel_registerName(cstr.as_ptr())
}

pub(crate) unsafe fn msg_send_0_ptr(obj: *mut c_void, sel: *mut c_void) -> *mut c_void {
    let f: unsafe extern "C" fn(*mut c_void, *mut c_void) -> *mut c_void =
        std::mem::transmute(objc_msgSend as *const c_void);
    f(obj, sel)
}

pub(crate) unsafe fn msg_send_0_i64(obj: *mut c_void, sel: *mut c_void) -> c_long {
    let f: unsafe extern "C" fn(*mut c_void, *mut c_void) -> c_long =
        std::mem::transmute(objc_msgSend as *const c_void);
    f(obj, sel)
}

pub(crate) unsafe fn msg_send_0_i32(obj: *mut c_void, sel: *mut c_void) -> c_int {
    let f: unsafe extern "C" fn(*mut c_void, *mut c_void) -> c_int =
        std::mem::transmute(objc_msgSend as *const c_void);
    f(obj, sel)
}

pub(crate) unsafe fn msg_send_0_usize(obj: *mut c_void, sel: *mut c_void) -> usize {
    let f: unsafe extern "C" fn(*mut c_void, *mut c_void) -> usize =
        std::mem::transmute(objc_msgSend as *const c_void);
    f(obj, sel)
}

pub(crate) unsafe fn msg_send_0_cstr(obj: *mut c_void, sel: *mut c_void) -> *const c_char {
    let f: unsafe extern "C" fn(*mut c_void, *mut c_void) -> *const c_char =
        std::mem::transmute(objc_msgSend as *const c_void);
    f(obj, sel)
}

pub(crate) unsafe fn msg_send_1_ptr(
    obj: *mut c_void,
    sel: *mut c_void,
    arg1: *mut c_void,
) -> *mut c_void {
    let f: unsafe extern "C" fn(*mut c_void, *mut c_void, *mut c_void) -> *mut c_void =
        std::mem::transmute(objc_msgSend as *const c_void);
    f(obj, sel, arg1)
}

pub(crate) unsafe fn msg_send_1_i64(
    obj: *mut c_void,
    sel: *mut c_void,
    arg1: *mut c_void,
) -> c_long {
    let f: unsafe extern "C" fn(*mut c_void, *mut c_void, *mut c_void) -> c_long =
        std::mem::transmute(objc_msgSend as *const c_void);
    f(obj, sel, arg1)
}

pub(crate) unsafe fn msg_send_1_i32_ret_ptr(
    obj: *mut c_void,
    sel: *mut c_void,
    arg1: c_int,
) -> *mut c_void {
    let f: unsafe extern "C" fn(*mut c_void, *mut c_void, c_int) -> *mut c_void =
        std::mem::transmute(objc_msgSend as *const c_void);
    f(obj, sel, arg1)
}

pub(crate) unsafe fn msg_send_1_usize_ret_ptr(
    obj: *mut c_void,
    sel: *mut c_void,
    arg1: usize,
) -> *mut c_void {
    let f: unsafe extern "C" fn(*mut c_void, *mut c_void, usize) -> *mut c_void =
        std::mem::transmute(objc_msgSend as *const c_void);
    f(obj, sel, arg1)
}

pub(crate) unsafe fn msg_send_1_ptr_ret_bool(
    obj: *mut c_void,
    sel: *mut c_void,
    arg1: *mut c_void,
) -> bool {
    let f: unsafe extern "C" fn(*mut c_void, *mut c_void, *mut c_void) -> bool =
        std::mem::transmute(objc_msgSend as *const c_void);
    f(obj, sel, arg1)
}

pub(crate) unsafe fn msg_send_2_ptr_ret_bool(
    obj: *mut c_void,
    sel: *mut c_void,
    arg1: *mut c_void,
    arg2: *mut c_void,
) -> bool {
    let f: unsafe extern "C" fn(*mut c_void, *mut c_void, *mut c_void, *mut c_void) -> bool =
        std::mem::transmute(objc_msgSend as *const c_void);
    f(obj, sel, arg1, arg2)
}

pub(crate) unsafe fn msg_send_2_bytes_len_ret_ptr(
    obj: *mut c_void,
    sel: *mut c_void,
    bytes: *const c_void,
    len: usize,
) -> *mut c_void {
    let f: unsafe extern "C" fn(*mut c_void, *mut c_void, *const c_void, usize) -> *mut c_void =
        std::mem::transmute(objc_msgSend as *const c_void);
    f(obj, sel, bytes, len)
}

pub(crate) unsafe fn nsstring_to_rust(ns_str: *mut c_void) -> Option<String> {
    if ns_str.is_null() {
        return None;
    }
    let cstr = msg_send_0_cstr(ns_str, objc_sel("UTF8String"));
    if cstr.is_null() {
        return None;
    }
    Some(CStr::from_ptr(cstr).to_string_lossy().into_owned())
}

pub(crate) unsafe fn cfstring_ref_to_rust(cf_str: CFStringRef) -> Option<String> {
    if cf_str.is_null() {
        return None;
    }
    let s = CFString::wrap_under_get_rule(cf_str);
    Some(s.to_string())
}

pub fn is_accessibility_trusted() -> bool {
    unsafe { AXIsProcessTrusted() }
}

pub fn is_input_monitoring_granted() -> bool {
    unsafe { CGPreflightListenEventAccess() }
}

/// Checks `AVCaptureDevice.authorizationStatus(for: .audio) == .authorized` (3)
/// without ever prompting a modal TCC alert.
pub fn is_microphone_authorized() -> bool {
    let _pool = AutoreleasePool::new();
    unsafe {
        let cls = objc_cls("AVCaptureDevice");
        if cls.is_null() {
            return false;
        }
        // AVMediaTypeAudio == "soun"; CFString is toll-free bridged to NSString.
        let media_type = CFString::new("soun");
        let status = msg_send_1_i64(
            cls,
            objc_sel("authorizationStatusForMediaType:"),
            media_type.as_concrete_TypeRef() as *mut c_void,
        );
        status == 3
    }
}

/// Reads `com.apple.HIToolbox`'s `AppleFnUsageType` preference (0 == Do Nothing).
pub fn read_apple_fn_usage_type() -> Option<i64> {
    let key = CFString::new("AppleFnUsageType");
    let app_id = CFString::new("com.apple.HIToolbox");
    let val = unsafe {
        CFPreferencesCopyAppValue(key.as_concrete_TypeRef(), app_id.as_concrete_TypeRef())
    };
    if val.is_null() {
        return None;
    }
    let num_type_id = CFNumber::type_id();
    let got_type_id = unsafe { CFGetTypeID(val) };
    if got_type_id == num_type_id {
        let num = unsafe { CFNumber::wrap_under_create_rule(val as *const _) };
        num.to_i64()
    } else {
        unsafe { CFRelease(val) };
        None
    }
}

/// Returns `(pid, bundle_id)` of the frontmost macOS application via `NSWorkspace`.
pub fn frontmost_app_info() -> Option<(libc::pid_t, String)> {
    let _pool = AutoreleasePool::new();
    unsafe {
        let ws_cls = objc_cls("NSWorkspace");
        if ws_cls.is_null() {
            return None;
        }
        let ws = msg_send_0_ptr(ws_cls, objc_sel("sharedWorkspace"));
        if ws.is_null() {
            return None;
        }
        let app = msg_send_0_ptr(ws, objc_sel("frontmostApplication"));
        if app.is_null() {
            return None;
        }
        let pid = msg_send_0_i32(app, objc_sel("processIdentifier")) as libc::pid_t;
        let bundle_ns = msg_send_0_ptr(app, objc_sel("bundleIdentifier"));
        let bundle_id = nsstring_to_rust(bundle_ns).unwrap_or_default();
        Some((pid, bundle_id))
    }
}

pub fn frontmost_app_bundle_id() -> Option<String> {
    frontmost_app_info()
        .map(|(_, bundle)| bundle)
        .filter(|b| !b.is_empty())
}

/// Resolves the bundle identifier for a given PID via `NSRunningApplication`.
pub fn bundle_id_for_pid(pid: libc::pid_t) -> Option<String> {
    if pid <= 0 {
        return None;
    }
    let _pool = AutoreleasePool::new();
    unsafe {
        let cls = objc_cls("NSRunningApplication");
        if cls.is_null() {
            return None;
        }
        let app = msg_send_1_i32_ret_ptr(
            cls,
            objc_sel("runningApplicationWithProcessIdentifier:"),
            pid,
        );
        if app.is_null() {
            return None;
        }
        let bundle_ns = msg_send_0_ptr(app, objc_sel("bundleIdentifier"));
        nsstring_to_rust(bundle_ns).filter(|b| !b.is_empty())
    }
}

/// Owned wrapper around a CoreFoundation / AXUIElement reference (`CFRetain`/`CFRelease`).
#[derive(Debug)]
pub struct OwnedCfRef(CFTypeRef);

unsafe impl Send for OwnedCfRef {}
unsafe impl Sync for OwnedCfRef {}

impl OwnedCfRef {
    /// Takes ownership of a CoreFoundation object returned under the Create Rule.
    ///
    /// # Safety
    /// `ptr` must be null or a valid, caller-owned `CFTypeRef` that can be released with `CFRelease`.
    pub unsafe fn from_create_rule(ptr: CFTypeRef) -> Option<Self> {
        if ptr.is_null() {
            None
        } else {
            Some(Self(ptr))
        }
    }

    /// Retains a borrowed CoreFoundation object returned under the Get Rule.
    ///
    /// # Safety
    /// `ptr` must be null or a valid `CFTypeRef` that supports `CFRetain` and `CFRelease`.
    pub unsafe fn from_get_rule(ptr: CFTypeRef) -> Option<Self> {
        if ptr.is_null() {
            None
        } else {
            CFRetain(ptr);
            Some(Self(ptr))
        }
    }

    pub fn as_ptr(&self) -> CFTypeRef {
        self.0
    }
}

impl Clone for OwnedCfRef {
    fn clone(&self) -> Self {
        unsafe { CFRetain(self.0) };
        Self(self.0)
    }
}

impl Drop for OwnedCfRef {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { CFRelease(self.0) };
        }
    }
}

pub fn cf_range_to_ax_value(location: CFIndex, length: CFIndex) -> Option<OwnedCfRef> {
    let range = CFRange { location, length };
    let val = unsafe { AXValueCreate(kAXValueTypeCFRange, (&range as *const CFRange).cast()) };
    unsafe { OwnedCfRef::from_create_rule(val) }
}

pub fn runloop_mode_common() -> CFRunLoopMode {
    unsafe { core_foundation::runloop::kCFRunLoopCommonModes }
}

pub fn runloop_mode_default() -> CFRunLoopMode {
    unsafe { core_foundation::runloop::kCFRunLoopDefaultMode }
}

pub fn ensure_cf_type_ptr_non_null(p: *const c_void) -> bool {
    !p.is_null()
}

pub fn empty_cfrange() -> CFRange {
    CFRange {
        location: 0,
        length: 0,
    }
}

pub fn null_mut_void() -> *mut c_void {
    ptr::null_mut()
}
