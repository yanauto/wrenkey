use std::ffi::{c_char, c_int, c_void, CStr, CString};
use std::path::{Path, PathBuf};
use std::ptr;
use std::time::Instant;

use libloading::Library;
use wrenkey_core::WrenKeyConfig;

/* ----------------------------------------------------------------------- */
/* Exact transcribe.cpp v0.5.2 C ABI definitions                           */
/* ----------------------------------------------------------------------- */

const TR_OK: i32 = 0;
const TR_ERR_OUTPUT_TRUNCATED: i32 = 18;
const TR_ERR_OUTPUT_REPETITION: i32 = 19;

const TR_ABI_MODEL_LOAD_PARAMS: i32 = 0;
const TR_ABI_SESSION_PARAMS: i32 = 1;
const TR_ABI_RUN_PARAMS: i32 = 2;
const TR_ABI_TIMINGS: i32 = 5;

const TR_LOG_LEVEL_ERROR: i32 = 3;

const TR_BACKEND_AUTO: i32 = 0;
const TR_BACKEND_CPU: i32 = 1;
#[cfg(target_os = "macos")]
const TR_BACKEND_METAL: i32 = 2;

const TR_FEATURE_VOCABULARY: i32 = 7;
const TR_FEATURE_CONTEXT_PROMPT: i32 = 8;

#[repr(C)]
pub struct TrModel {
    _private: [u8; 0],
}

#[repr(C)]
pub struct TrSession {
    _private: [u8; 0],
}

#[repr(C)]
pub struct TrDevice {
    _private: [u8; 0],
}

#[repr(C)]
pub struct TrExt {
    _private: [u8; 0],
}

#[repr(C)]
pub struct TrModelLoadParams {
    pub struct_size: u64,
    pub backend: i32,
    pub device: *mut TrDevice,
    pub no_mmap: bool,
}

#[repr(C)]
pub struct TrSessionParams {
    pub struct_size: u64,
    pub n_threads: c_int,
    pub kv_type: i32,
    pub n_ctx: i32,
}

#[repr(C)]
pub struct TrRunParams {
    pub struct_size: u64,
    pub task: i32,
    pub timestamps: i32,
    pub pnc: i32,
    pub itn: i32,
    pub diarize: i32,
    pub language: *const c_char,
    pub target_language: *const c_char,
    pub keep_special_tags: bool,
    pub family: *const TrExt,
    pub spec_k_drafts: i32,
    pub vocabulary: *const *const c_char,
    pub n_vocabulary: i32,
    pub prompt: *const c_char,
    pub prefix: *const c_char,
}

#[repr(C)]
pub struct TrTimings {
    pub struct_size: u64,
    pub load_ms: f32,
    pub mel_ms: f32,
    pub encode_ms: f32,
    pub decode_ms: f32,
}

type TrLogCallback = extern "C" fn(level: i32, msg: *const c_char, userdata: *mut c_void);

type FnVersion = unsafe extern "C" fn() -> *const c_char;
type FnStatusString = unsafe extern "C" fn(c_int) -> *const c_char;
type FnAbiStructSize = unsafe extern "C" fn(i32) -> usize;
type FnLogSet = unsafe extern "C" fn(TrLogCallback, *mut c_void);
type FnInitBackendsDefault = unsafe extern "C" fn() -> i32;
type FnBackendAvailable = unsafe extern "C" fn(i32) -> bool;
type FnModelLoadParamsInit = unsafe extern "C" fn(*mut TrModelLoadParams);
type FnModelLoadFile =
    unsafe extern "C" fn(*const c_char, *const TrModelLoadParams, *mut *mut TrModel) -> i32;
type FnModelFree = unsafe extern "C" fn(*mut TrModel);
type FnModelBackend = unsafe extern "C" fn(*const TrModel) -> *const c_char;
type FnModelSupports = unsafe extern "C" fn(*const TrModel, i32) -> bool;
type FnSessionParamsInit = unsafe extern "C" fn(*mut TrSessionParams);
type FnSessionInit =
    unsafe extern "C" fn(*mut TrModel, *const TrSessionParams, *mut *mut TrSession) -> i32;
type FnSessionFree = unsafe extern "C" fn(*mut TrSession);
type FnRunParamsInit = unsafe extern "C" fn(*mut TrRunParams);
type FnRun = unsafe extern "C" fn(*mut TrSession, *const f32, c_int, *const TrRunParams) -> i32;
type FnFullText = unsafe extern "C" fn(*const TrSession) -> *const c_char;
type FnTimingsInit = unsafe extern "C" fn(*mut TrTimings);
type FnGetTimings = unsafe extern "C" fn(*const TrSession, *mut TrTimings) -> i32;
type FnResetTimings = unsafe extern "C" fn(*mut TrSession);

/// Routes ggml/transcribe error diagnostics strictly to stderr so stdout stays pure NDJSON.
extern "C" fn quiet_log_callback(level: i32, msg: *const c_char, _userdata: *mut c_void) {
    if level == TR_LOG_LEVEL_ERROR && !msg.is_null() {
        let text = unsafe { CStr::from_ptr(msg) }.to_string_lossy();
        if !text.is_empty() {
            if text.ends_with('\n') {
                eprint!("[libtranscribe] {text}");
            } else {
                eprintln!("[libtranscribe] {text}");
            }
        }
    }
}

struct TranscribeApi {
    _library: Library,
    loaded_path: PathBuf,
    version: FnVersion,
    status_string: FnStatusString,
    _abi_struct_size: FnAbiStructSize,
    _log_set: FnLogSet,
    _init_backends_default: FnInitBackendsDefault,
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    backend_available: FnBackendAvailable,
    model_load_params_init: FnModelLoadParamsInit,
    model_load_file: FnModelLoadFile,
    model_free: FnModelFree,
    model_backend: FnModelBackend,
    model_supports: FnModelSupports,
    session_params_init: FnSessionParamsInit,
    session_init: FnSessionInit,
    session_free: FnSessionFree,
    run_params_init: FnRunParamsInit,
    run: FnRun,
    full_text: FnFullText,
    timings_init: FnTimingsInit,
    get_timings: FnGetTimings,
    reset_timings: FnResetTimings,
}

impl TranscribeApi {
    fn load(extra_search_dirs: &[PathBuf]) -> Result<Self, String> {
        let lib_path = find_transcribe_library(extra_search_dirs).ok_or_else(|| {
            format!(
                "{} not found; pass --lib-dir or set WRENKEY_TRANSCRIBE_LIB_DIR",
                platform_library_filename()
            )
        })?;

        let library = load_dynamic_library(&lib_path)?;

        macro_rules! load_sym {
            ($name:literal, $ty:ty) => {{
                let sym = unsafe { library.get::<$ty>($name) }.map_err(|e| {
                    format!(
                        "missing required symbol {}: {e}",
                        String::from_utf8_lossy($name).trim_end_matches('\0')
                    )
                })?;
                *sym
            }};
        }

        let version = load_sym!(b"transcribe_version\0", FnVersion);
        let status_string = load_sym!(b"transcribe_status_string\0", FnStatusString);
        let abi_struct_size = load_sym!(b"transcribe_abi_struct_size\0", FnAbiStructSize);
        let log_set = load_sym!(b"transcribe_log_set\0", FnLogSet);
        let init_backends_default =
            load_sym!(b"transcribe_init_backends_default\0", FnInitBackendsDefault);
        let backend_available = load_sym!(b"transcribe_backend_available\0", FnBackendAvailable);
        let model_load_params_init = load_sym!(
            b"transcribe_model_load_params_init\0",
            FnModelLoadParamsInit
        );
        let model_load_file = load_sym!(b"transcribe_model_load_file\0", FnModelLoadFile);
        let model_free = load_sym!(b"transcribe_model_free\0", FnModelFree);
        let model_backend = load_sym!(b"transcribe_model_backend\0", FnModelBackend);
        let model_supports = load_sym!(b"transcribe_model_supports\0", FnModelSupports);
        let session_params_init =
            load_sym!(b"transcribe_session_params_init\0", FnSessionParamsInit);
        let session_init = load_sym!(b"transcribe_session_init\0", FnSessionInit);
        let session_free = load_sym!(b"transcribe_session_free\0", FnSessionFree);
        let run_params_init = load_sym!(b"transcribe_run_params_init\0", FnRunParamsInit);
        let run = load_sym!(b"transcribe_run\0", FnRun);
        let full_text = load_sym!(b"transcribe_full_text\0", FnFullText);
        let timings_init = load_sym!(b"transcribe_timings_init\0", FnTimingsInit);
        let get_timings = load_sym!(b"transcribe_get_timings\0", FnGetTimings);
        let reset_timings = load_sym!(b"transcribe_reset_timings\0", FnResetTimings);

        let s_load = unsafe { abi_struct_size(TR_ABI_MODEL_LOAD_PARAMS) };
        let s_sess = unsafe { abi_struct_size(TR_ABI_SESSION_PARAMS) };
        let s_run = unsafe { abi_struct_size(TR_ABI_RUN_PARAMS) };
        let s_tim = unsafe { abi_struct_size(TR_ABI_TIMINGS) };

        let exp_load = std::mem::size_of::<TrModelLoadParams>();
        let exp_sess = std::mem::size_of::<TrSessionParams>();
        let exp_run = std::mem::size_of::<TrRunParams>();
        let exp_tim = std::mem::size_of::<TrTimings>();

        if s_load != exp_load || s_sess != exp_sess || s_run != exp_run || s_tim != exp_tim {
            return Err(format!(
                "transcribe.cpp ABI mismatch (load={s_load}/{exp_load} sess={s_sess}/{exp_sess} run={s_run}/{exp_run} tim={s_tim}/{exp_tim})"
            ));
        }

        unsafe {
            log_set(quiet_log_callback, ptr::null_mut());
            let _ = init_backends_default();
        }

        Ok(Self {
            _library: library,
            loaded_path: lib_path,
            version,
            status_string,
            _abi_struct_size: abi_struct_size,
            _log_set: log_set,
            _init_backends_default: init_backends_default,
            backend_available,
            model_load_params_init,
            model_load_file,
            model_free,
            model_backend,
            model_supports,
            session_params_init,
            session_init,
            session_free,
            run_params_init,
            run,
            full_text,
            timings_init,
            get_timings,
            reset_timings,
        })
    }

    fn version_string(&self) -> String {
        let ptr = unsafe { (self.version)() };
        cstr_to_string(ptr)
    }

    fn status_text(&self, status: i32) -> String {
        let ptr = unsafe { (self.status_string)(status as c_int) };
        let s = cstr_to_string(ptr);
        if s.is_empty() {
            "unknown".to_string()
        } else {
            s
        }
    }
}

pub struct TranscribeEngine {
    api: TranscribeApi,
    model: *mut TrModel,
    session: *mut TrSession,
    backend_name: String,
    library_version: String,
    supports_vocab: bool,
    supports_prompt: bool,
}

#[derive(Debug, Clone)]
pub struct TranscribeDecodeOutput {
    pub text: String,
    pub wall_ms: f64,
    #[allow(dead_code)]
    pub decode_ms: f64,
}

impl TranscribeEngine {
    pub fn open(
        model_path: &Path,
        extra_search_dirs: &[PathBuf],
        n_ctx: i32,
        prefer_gpu: bool,
        no_mmap: bool,
    ) -> Result<(Self, f64), String> {
        let api = TranscribeApi::load(extra_search_dirs)?;
        let library_version = api.version_string();

        let model_cstr = CString::new(model_path.to_string_lossy().as_bytes())
            .map_err(|_| "model path contains interior NUL byte".to_string())?;

        let started = Instant::now();
        let mut lp: TrModelLoadParams = unsafe { std::mem::zeroed() };
        unsafe { (api.model_load_params_init)(&mut lp) };
        lp.backend = select_backend(&api, prefer_gpu);
        lp.no_mmap = no_mmap;

        let mut model: *mut TrModel = ptr::null_mut();
        let st = unsafe { (api.model_load_file)(model_cstr.as_ptr(), &lp, &mut model) };
        if st != TR_OK || model.is_null() {
            return Err(format!(
                "transcribe_model_load_file failed ({st}: {})",
                api.status_text(st)
            ));
        }

        let mut sp: TrSessionParams = unsafe { std::mem::zeroed() };
        unsafe { (api.session_params_init)(&mut sp) };
        sp.n_ctx = if n_ctx > 0 { n_ctx } else { 4096 };

        let mut session: *mut TrSession = ptr::null_mut();
        let st = unsafe { (api.session_init)(model, &sp, &mut session) };
        if st != TR_OK || session.is_null() {
            unsafe { (api.model_free)(model) };
            return Err(format!(
                "transcribe_session_init failed ({st}: {})",
                api.status_text(st)
            ));
        }

        let backend_name = {
            let bn = cstr_to_string(unsafe { (api.model_backend)(model) });
            if bn.is_empty() {
                "unknown".to_string()
            } else {
                bn
            }
        };
        let supports_vocab = unsafe { (api.model_supports)(model, TR_FEATURE_VOCABULARY) };
        let supports_prompt = unsafe { (api.model_supports)(model, TR_FEATURE_CONTEXT_PROMPT) };
        let load_ms = started.elapsed().as_secs_f64() * 1000.0;

        let engine = Self {
            api,
            model,
            session,
            backend_name,
            library_version,
            supports_vocab,
            supports_prompt,
        };

        // Tiny silent warmup pass so Metal/CUDA/Vulkan kernels compile before first utterance.
        let silent = vec![0.0_f32; 3_200];
        let _ = engine.run(&silent, "zh", &[], None);

        Ok((engine, load_ms))
    }

    pub fn backend_name(&self) -> &str {
        &self.backend_name
    }

    pub fn library_version(&self) -> &str {
        &self.library_version
    }

    #[allow(dead_code)]
    pub fn loaded_library_path(&self) -> &Path {
        &self.api.loaded_path
    }

    pub fn run(
        &self,
        samples: &[f32],
        language: &str,
        vocabulary: &[String],
        prompt: Option<&str>,
    ) -> Result<TranscribeDecodeOutput, String> {
        if samples.is_empty() {
            return Ok(TranscribeDecodeOutput {
                text: String::new(),
                wall_ms: 0.0,
                decode_ms: 0.0,
            });
        }
        if samples.len() > c_int::MAX as usize {
            return Err("audio buffer exceeds maximum sample count".to_string());
        }

        let mut rp: TrRunParams = unsafe { std::mem::zeroed() };
        unsafe { (self.api.run_params_init)(&mut rp) };

        let lang_trimmed = language.trim();
        let lang_cstr = if !lang_trimmed.is_empty() && !lang_trimmed.eq_ignore_ascii_case("auto") {
            CString::new(lang_trimmed).ok()
        } else {
            None
        };
        rp.language = lang_cstr.as_ref().map_or(ptr::null(), |c| c.as_ptr());

        let vocab_cstrs: Vec<CString> = if self.supports_vocab {
            vocabulary
                .iter()
                .filter_map(|v| {
                    let trimmed = v.trim();
                    if trimmed.is_empty() {
                        None
                    } else {
                        CString::new(trimmed).ok()
                    }
                })
                .collect()
        } else {
            Vec::new()
        };
        let vocab_ptrs: Vec<*const c_char> = vocab_cstrs.iter().map(|c| c.as_ptr()).collect();
        if !vocab_ptrs.is_empty() {
            rp.vocabulary = vocab_ptrs.as_ptr();
            rp.n_vocabulary = vocab_ptrs.len().min(i32::MAX as usize) as i32;
        }

        let prompt_cstr = if self.supports_prompt {
            prompt
                .map(str::trim)
                .filter(|p| !p.is_empty())
                .and_then(|p| CString::new(p).ok())
        } else {
            None
        };
        if let Some(ref c) = prompt_cstr {
            rp.prompt = c.as_ptr();
        }

        unsafe { (self.api.reset_timings)(self.session) };
        let started = Instant::now();
        let st =
            unsafe { (self.api.run)(self.session, samples.as_ptr(), samples.len() as c_int, &rp) };
        let wall_ms = started.elapsed().as_secs_f64() * 1000.0;

        // TR_ERR_OUTPUT_TRUNCATED and TR_ERR_OUTPUT_REPETITION still populate usable partial text.
        let recoverable =
            st == TR_OK || st == TR_ERR_OUTPUT_TRUNCATED || st == TR_ERR_OUTPUT_REPETITION;
        if !recoverable {
            return Err(format!(
                "transcribe_run failed ({st}: {})",
                self.api.status_text(st)
            ));
        }

        let text = cstr_to_string(unsafe { (self.api.full_text)(self.session) })
            .trim()
            .to_string();

        let mut timings: TrTimings = unsafe { std::mem::zeroed() };
        unsafe {
            (self.api.timings_init)(&mut timings);
            let _ = (self.api.get_timings)(self.session, &mut timings);
        }

        Ok(TranscribeDecodeOutput {
            text,
            wall_ms,
            decode_ms: f64::from(timings.decode_ms),
        })
    }
}

impl Drop for TranscribeEngine {
    fn drop(&mut self) {
        unsafe {
            if !self.session.is_null() {
                (self.api.session_free)(self.session);
                self.session = ptr::null_mut();
            }
            if !self.model.is_null() {
                (self.api.model_free)(self.model);
                self.model = ptr::null_mut();
            }
        }
    }
}

fn select_backend(api: &TranscribeApi, prefer_gpu: bool) -> i32 {
    if !prefer_gpu {
        return TR_BACKEND_CPU;
    }
    #[cfg(target_os = "macos")]
    {
        if unsafe { (api.backend_available)(TR_BACKEND_METAL) } {
            return TR_BACKEND_METAL;
        }
    }
    let _ = api;
    TR_BACKEND_AUTO
}

pub fn platform_library_filename() -> &'static str {
    #[cfg(target_os = "macos")]
    {
        "libtranscribe.dylib"
    }
    #[cfg(target_os = "windows")]
    {
        "transcribe.dll"
    }
    #[cfg(all(not(target_os = "macos"), not(target_os = "windows")))]
    {
        "libtranscribe.so"
    }
}

/// Resolves `libtranscribe` in exact deterministic search order:
/// 1. `--lib-dir` args
/// 2. `WRENKEY_TRANSCRIBE_LIB_DIR` env
/// 3. sibling `../Frameworks/` (macOS `.app`)
/// 4. executable directory (Windows `.exe` dir & macOS sibling)
/// 5. `vendor/transcribe/lib/` (walking up from executable and cwd)
/// 6. app data `lib/`
pub fn find_transcribe_library(extra_search_dirs: &[PathBuf]) -> Option<PathBuf> {
    let filename = platform_library_filename();

    for dir in extra_search_dirs {
        if let Some(found) = probe_library_in_dir(dir, filename) {
            return Some(found);
        }
    }

    if let Some(env_val) = std::env::var_os("WRENKEY_TRANSCRIBE_LIB_DIR") {
        for dir in std::env::split_paths(&env_val) {
            if let Some(found) = probe_library_in_dir(&dir, filename) {
                return Some(found);
            }
        }
    }

    let exe_dir = std::env::current_exe()
        .ok()
        .and_then(|p| p.canonicalize().ok().or(Some(p)))
        .and_then(|p| p.parent().map(Path::to_path_buf));

    if let Some(ref dir) = exe_dir {
        if let Some(found) = probe_library_in_dir(&dir.join("../Frameworks"), filename) {
            return Some(found);
        }
        if let Some(found) = probe_library_in_dir(dir, filename) {
            return Some(found);
        }
    }

    if let Some(ref dir) = exe_dir {
        if let Some(found) = walk_up_for_vendor_lib(dir, filename) {
            return Some(found);
        }
    }

    if let Ok(cwd) = std::env::current_dir() {
        if let Some(found) = walk_up_for_vendor_lib(&cwd, filename) {
            return Some(found);
        }
    }

    let app_lib_dir = WrenKeyConfig::default_data_dir().join("lib");
    probe_library_in_dir(&app_lib_dir, filename)
}

fn probe_library_in_dir(dir: &Path, filename: &str) -> Option<PathBuf> {
    if dir.as_os_str().is_empty() {
        return None;
    }
    let candidate = if dir.is_file() {
        dir.to_path_buf()
    } else {
        dir.join(filename)
    };
    if candidate.is_file() {
        return Some(candidate.canonicalize().unwrap_or(candidate));
    }
    None
}

fn walk_up_for_vendor_lib(start_dir: &Path, filename: &str) -> Option<PathBuf> {
    let mut current = start_dir
        .canonicalize()
        .unwrap_or_else(|_| start_dir.to_path_buf());
    for _ in 0..8 {
        let vendor_lib = current.join("vendor").join("transcribe").join("lib");
        if let Some(found) = probe_library_in_dir(&vendor_lib, filename) {
            return Some(found);
        }
        if !current.pop() {
            break;
        }
    }
    None
}

fn load_dynamic_library(path: &Path) -> Result<Library, String> {
    #[cfg(target_os = "windows")]
    {
        // LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR (0x100) | LOAD_LIBRARY_SEARCH_DEFAULT_DIRS (0x1000)
        // lets Windows resolve sibling ggml*.dll dependencies next to transcribe.dll.
        const SEARCH_FLAGS: u32 = 0x0000_0100 | 0x0000_1000;
        if let Ok(win_lib) =
            unsafe { libloading::os::windows::Library::load_with_flags(path, SEARCH_FLAGS) }
        {
            return Ok(win_lib.into());
        }
    }
    unsafe { Library::new(path) }.map_err(|e| format!("failed to load {}: {e}", path.display()))
}

fn cstr_to_string(ptr: *const c_char) -> String {
    if ptr.is_null() {
        return String::new();
    }
    unsafe { CStr::from_ptr(ptr) }
        .to_string_lossy()
        .into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn abi_struct_sizes_match_v0_5_2_64bit_layout() {
        #[cfg(target_pointer_width = "64")]
        {
            assert_eq!(std::mem::size_of::<TrModelLoadParams>(), 32);
            assert_eq!(std::mem::size_of::<TrSessionParams>(), 24);
            assert_eq!(std::mem::size_of::<TrRunParams>(), 104);
            assert_eq!(std::mem::size_of::<TrTimings>(), 24);
        }
    }

    #[test]
    fn search_order_respects_explicit_lib_dir() {
        let tmp =
            std::env::temp_dir().join(format!("wrenkey-asr-search-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).expect("create temp dir");
        let fake_lib = tmp.join(platform_library_filename());
        std::fs::write(&fake_lib, b"placeholder").expect("write placeholder");

        let found = find_transcribe_library(std::slice::from_ref(&tmp));
        let _ = std::fs::remove_dir_all(&tmp);
        assert_eq!(
            found.as_deref().and_then(|p| p.file_name()),
            Some(std::ffi::OsStr::new(platform_library_filename()))
        );
    }
}
