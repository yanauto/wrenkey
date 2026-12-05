# WrenKey Technical Architecture

WrenKey (`io.wrenkey.app`) is a cross-platform (macOS + Windows), strictly offline, self-evolving local voice input system written in Rust and Tauri 2. It delivers push-to-talk streaming dictation directly into any focused application, refines spoken disfluencies locally, and automatically learns user terminology from post-insertion manual corrections.

---

## 1. Core Differentiators & Hard Architectural Constraints

| Pillar | Architectural Contract |
|---|---|
| **Zero-Maintenance Self-Evolving Edit Loop** | Captures pre-insertion context, watches post-insertion user edits in the background (with Enter-submit rolling-buffer protection for chat apps), strips continuation typing via 3-tier anchoring + Gotoh affine-gap alignment, filters noise through 10 strict gates, scores phonetic/cross-script similarity offline, persists atomically to SQLite WAL, and feeds learned rules back into both ASR hotwords (Stage 1) and Refiner deterministic/LLM hints (Stage 2) with automatic revert decay to prevent ping-pong learning. |
| **Ultra-Low Idle RAM** | Tray-first host process keeps WebView windows lazy (created on demand for Settings/Lexicon Inspector/Setup Wizard and closed when hidden). Heavy inference runs strictly in ephemeral child worker processes (`wrenkey-asr-worker` and `llama-server`) that terminate after configurable idle timeouts (`60s` ASR / `90s` LLM), allowing the OS kernel to reclaim **100%** of GPU/Metal/CUDA/Vulkan and unified memory down to **0 MB**. |
| **100% Strictly Offline Runtime** | Zero telemetry, zero analytics, zero background update checks, zero cloud APIs. The only network code lives inside the explicit first-run `model_hub` setup module (SHA-256 verified downloads). Once `setup_completed = true` (or when models are imported from local disk), runtime execution performs zero outbound network requests. Worker IPC uses anonymous `stdin`/`stdout` NDJSON pipes and `0600` `AF_UNIX` domain sockets (or loopback-only `127.0.0.1` fallback with proxy variables stripped on Windows). |
| **Multilingual (30 Languages) & Pluggable Phonetics** | Powered by `Qwen3-ASR` (30 languages) + `Qwen3.5-4B` (`reasoning` disabled for ~40x speedup). A pluggable `PhoneticMatcher` trait supports Mandarin Pinyin (with polyphone and fuzzy-initial/final normalization), cross-script ZH↔EN consonant skeletons (e.g., `酷伯内提斯` ↔ `Kubernetes`), and Latin/European orthographic & phonetic matching. Optional `code_switch_lock` pins primary recognition language to prevent short code-switched prefixes from triggering unwanted translation. |
| **Cross-Platform Shared Core** | All state machines, streaming grapheme LCP diffing, phonetic matching, 10-gate self-evolution, SQLite WAL storage, ASR worker management, 3-stage text refiner, and hardware detection live in pure cross-platform Rust (`wrenkey-core`). OS-specific hotkey hooks, text injection, accessibility observers, and `cpal` audio capture are isolated in `wrenkey-platform`. |

---

## 2. End-to-End Runtime Pipeline

```text
[User holds Push-to-Talk hotkey (macOS: Fn / Windows: RightAlt) >= 180ms]
       │
       ├──► HotkeyMonitor (passive OS hook, 180ms debounce, chord cancel, synthetic-event guard)
       ├──► FocusedTextObserver ──► snapshot (app_id, context_before[<=64], context_after[<=64], offset)
       │                            (password / secure fields are unconditionally skipped)
       ├──► AudioCapture (cpal CoreAudio / WASAPI, 16kHz mono f32, opened ONLY while held)
       │          │
       │          ▼ (stdin NDJSON `pcm_f32_b64`)
       └──► wrenkey-asr-worker (transcribe.cpp C ABI via libloading + Qwen3-ASR GGUF)
                  │  Dynamic Top-50 active hotwords from SQLite + language/code-switch lock
                  │  Lookback Pause-Commit sliding window (RMS pause split + tail punct stripping)
                  ├──► ASREvent::Partial { committed, volatile }
                  │         └──► StreamingTextSession (grapheme LCP delta) ──► TextInjector + HUD
                  │
[User releases hotkey] ──┘
       │
       ├──► ASREvent::Final (<=15s full-context re-decode / >15s tail finalize)
       ├──► TextRefiner (3-stage pipeline)
       │      ├─ Stage 2A: Deterministic pre-match (<1ms; casing/cross-script/pinned safe rules only)
       │      ├─ Fast-Path: <=4 chars, no filler/self-correction cues, no LLM hint hit (<1ms skip)
       │      └─ Stage 2B: llama-server (AF_UNIX / loopback, --offline, --reasoning off, temp 0.0)
       │                   + static System Prompt (KV cache hit) + Top-12 dynamic llm_hints
       │                   + hallucination/length sanity fallback -> Stage 2A
       ├──► TextInjector ──► final grapheme LCP delta replacement
       ├──► SelfEvolutionStore::record_utterance(InsertionAnchor) ──► SQLite WAL
       └──► FocusedTextObserver (background event observer + 500ms fallback poll;
                                 ends on 2.5s quiet, focus change, non-synthetic Return,
                                 next hotkey press, or 25s hard timeout)
                  │
                  ▼ (ObservedEditSession with rolling `last_non_empty_observed_text`)
            SelfEvolutionEngine
              ├─ 3-tier anchoring + Gotoh affine-gap continuation stripping
              ├─ 10 noise-filter gates (rejects full rewrite, total delete, paste, punct-only, digits/dates)
              ├─ Offline PhoneticMatcher (Pinyin + polyphone + fuzzy + cross-script consonant skeleton + Latin)
              ├─ Admission: >=0.55 -> 1-shot Active; <0.55 & LCS>=0.60 -> 2-shot Candidate; Revert decay
              └─ Single atomic SQLite WAL transaction ──► feeds next utterance immediately
```

---

## 3. Hardware Auto-Tiering & First-Run Setup Wizard

WrenKey inspects total system RAM, CPU architecture, and GPU compute availability (`Metal` on Apple Silicon, `CUDA` on NVIDIA, `Vulkan` on AMD/Intel/discrete GPUs, or `CPU-only`) to build a `HardwareProfile` and resolve `HardwareTier::Auto`:

| Tier | Detection Rule (`Auto`) | Default ASR Model | Default Refiner Mode | Notes |
|---|---|---|---|---|
| **`Full`** | `>= 16 GB` RAM + GPU (Apple Silicon Metal / CUDA / Vulkan) | `Qwen3-ASR-1.7B-Q8_0.gguf` | `Qwen3.5-4B-Q4_K_M.gguf` (`llama-server`, reasoning off) | Highest accuracy across 30 languages & code-switching; sub-second refinement. |
| **`Balanced`** | `10–15 GB` RAM + GPU, or `>= 16 GB` CPU-only | `Qwen3-ASR-1.7B-Q8_0.gguf` (GPU) / `Qwen3-ASR-0.6B-Q8_0.gguf` (CPU) | `Qwen3.5-4B-Q4_K_M.gguf` (shorter idle unload) | Balances peak footprint with full spoken-text refinement. |
| **`Lite`** | `< 10 GB` RAM or CPU-only low-resource machines | `Qwen3-ASR-0.6B-Q8_0.gguf` | Deterministic + Rule-Only Refiner (`enable_llm_refiner = false`) | Minimal disk and RAM footprint; full self-evolution loop remains active. |

### First-Run 2-Model Setup Wizard

1. On first launch (`setup_completed == false`), WrenKey opens the Setup Wizard displaying the detected `HardwareProfile`, recommended `HardwareTier`, and exact disk sizes of the 2 models (ASR + optional Refiner).
2. Users may either:
   - Download verified GGUF artifacts explicitly via `model_hub` with live `DownloadProgress` and mandatory **SHA-256 verification**, or
   - Point `custom_models_dir` to pre-existing local GGUF files (or auto-discover existing local caches) for 100% air-gapped installation.
3. Once verified, WrenKey sets `setup_completed = true`. From that point forward, the application performs **zero outbound network connections**.

---

## 4. Platform Safety & Native Engineering Design

### 4.1 macOS Safety Architecture (`crates/wrenkey-platform/src/macos/`)

macOS global input hooks and Accessibility APIs can freeze WindowServer or corrupt user input if misconfigured. WrenKey enforces every battle-tested safety invariant:

1. **Passive Read-Only `CGEventTap`**:
   - Created with `kCGSessionEventTap` + `kCGTailAppendEventTap` + **`kCGEventTapOptionListenOnly`**. Because a listen-only tap never re-injects events through WindowServer's `PostFilteredEventTapData` path, it is physically incapable of blocking or dropping mouse/keyboard HID input even under TCC revocation or thread stalls.
   - Subscribes strictly to `CGEventMaskBit(kCGEventFlagsChanged) | CGEventMaskBit(kCGEventKeyDown)`, explicitly **excluding `NX_SYSDEFINED` (bit 14)** so media keys, side mouse buttons, and power events are untouched.
   - The C callback performs zero locks, zero heap allocations, and zero logging—copying scalar fields into a lock-free channel.
   - **Circuit Breaker & TCC Watchdog**: `.tapDisabledByUserInput` detaches immediately without re-enabling; `.tapDisabledByTimeout` backs off and trips permanently after 3 timeouts within 30s. A background watchdog monitors `AXIsProcessTrusted()` and tap port health every 1.5–2.0s.
   - **Default Hotkey (`Fn`, `kVK_Function = 63`)**: Requires `maskSecondaryFn` with no Cmd/Ctrl/Opt/Shift modifiers, 180ms hold debounce, immediate `ChordCancelled` on any non-synthetic key chord, and loopback filtering via `eventSourceUserData = 0x5752_4B59` (`"WRKY"`).
2. **Zero-Suppression Text Injection**:
   - Reuses a single `CGEventSource(kCGEventSourceStatePrivate)` configured with `localEventsSuppressionInterval = 0.0` and explicit permit-all (`permitLocalMouseEvents | permitLocalKeyboardEvents | permitSystemDefinedEvents`) on both `kCGEventSuppressionStateSuppressionInterval` and `kCGEventSuppressionStateRemoteMouseDrag`.
   - Posts synthetic events exclusively to `kCGAnnotatedSessionEventTap`, capping single-delta backspaces at 256 and honoring task cancellation immediately.
   - Clears modifier flags (`flags = 0`) on synthetic keys so holding physical `Fn` never turns `kVK_Delete` into `ForwardDelete`.
   - Splits `CGEventKeyboardSetUnicodeString` payloads into **`<= 16` UTF-16 code units** without splitting surrogate pairs or extended grapheme clusters (avoiding WindowServer/Electron's silent 20-UniChar truncation).
   - Queries `TISCopyCurrentKeyboardInputSource()` without switching layouts: uses transient `Cmd+V` with `org.nspasteboard.TransientType` + `org.nspasteboard.AutoGeneratedType` (plus `<= 2 MB` clipboard snapshot/restore verified by `changeCount`) for Electron/Chromium multi-char deltas and ASCII deltas while a CJK IME is active.
3. **Deadlock-Proof Background `AXEditObserver`**:
   - Runs strictly off the main thread on a dedicated background `CFRunLoop` with **`0.25s` `AXUIElementSetMessagingTimeout`** on every element handle.
   - Hard-filters self PID, `AXSecureTextField` password inputs, and system UI/IME daemons (`Dock`, `SystemUIServer`, `ControlCenter`, `Spotlight`, `loginwindow`, `SecurityAgent`, `CoreServicesUIAgent`, `WindowServer`, `com.apple.inputmethod.*`).
   - Maintains `last_non_empty_observed_text` so chat apps clearing the input box on `Return` never trigger false `TOTAL_DELETION`, paired with a 500ms fallback poll.

### 4.2 Windows Safety Architecture (`crates/wrenkey-platform/src/windows/`)

1. **Low-Level Keyboard Hook (`WH_KEYBOARD_LL`)**:
   - Hosted on a dedicated Win32 message-pump thread (`GetMessageW` / `DispatchMessageW`); callback immediately copies `KBDLLHOOKSTRUCT` scalars into a non-blocking channel and chains `CallNextHookEx` so Windows never hits `LowLevelHooksTimeout`.
   - Default hotkey is customizable **`RightAlt` (`VK_RMENU`)** (configurable to `RightCtrl`, `CapsLock`, `F13`, etc.), sharing the exact 180ms debounce and chord-cancellation state machine.
   - Ignores synthetic events tagged with `dwExtraInfo == 0x5752_4B59` (`"WRKY"`) or `LLKHF_INJECTED` from WrenKey's own injector.
2. **Unicode & Clipboard-Preserving Injection**:
   - Primary path uses `SendInput` with `INPUT_KEYBOARD` + `KEYEVENTF_UNICODE` (encoding UTF-16 code units including surrogate pairs, completely layout-independent) and bounded `VK_BACK` deltas.
   - High-throughput / Electron multi-character fallback snapshots clipboard `CF_UNICODETEXT`, writes the delta while marking `ExcludeClipboardContentFromMonitorProcessing` and `CanIncludeInClipboardHistory = 0` so Windows Clipboard History (`Win+V`) stays unpolluted, sends `Ctrl+V`, and restores the previous clipboard after sequence-number (`GetClipboardSequenceNumber`) verification.
3. **Background MTA `IUIAutomation` Edit Observer**:
   - Dedicated background thread initialized with `CoInitializeEx(COINIT_MULTITHREADED)` to avoid blocking the Tauri STA UI thread.
   - Inspects `GetFocusedElement()` via `IUIAutomationTextPattern` / `IUIAutomationValuePattern`, unconditionally skipping elements where `UIA_IsPasswordPropertyId == true`, self PID, and Windows shell/IME system processes (`explorer.exe` shell overlays, `SearchHost.exe`, `TextInputHost.exe`).
   - Uses `IUIAutomationFocusChangedEventHandler` + 500ms polling with the same rolling `last_non_empty_observed_text` buffer and 2.5s quiet / 25s timeout finalization semantics.
4. **Audio Capture (`cpal`)**:
   - Shared `cpal` host abstraction (CoreAudio on macOS, WASAPI shared mode on Windows) capturing default input device audio strictly while push-to-talk is active, downmixing/resampling to 16 kHz mono `f32` chunks with real-time RMS metering.

---

## 5. Self-Evolution Engine & SQLite WAL Schema

The self-evolution engine in `wrenkey-core` runs identically on macOS and Windows:

1. **3-Tier Anchoring & Continuation Stripping**:
   - Tier 1: Progressive suffix match on `context_before` (`64 -> 32 -> 16 -> 8 -> 4`) and prefix match on `context_after`.
   - Tier 2: When `context_after` is empty, if the observed span shares `< 2` trailing chars with `S0`, Gotoh affine-gap semi-global alignment (`match +2.5`, `case-match +2.0`, `mismatch -0.8`, `gap-open -1.5`, `gap-extend -0.25`) strips subsequent continuation typing while preserving full Latin word boundaries.
   - Tier 3: Fuzzy trigram/LCS re-anchoring within `insert_offset ± 500` (`>= 0.45`), else reject with `ANCHOR_LOST`.
2. **10 Noise-Filter Gates**:
   `NO_CHANGE`, `TOTAL_DELETION`/`NEAR_TOTAL_DELETION`, `LARGE_PASTE_OR_EXPANSION`, `PUNCT_ONLY` (preserving ASCII case/spaces), `SCATTERED_REWRITE`, `WHOLE_SENTENCE_REWRITE` (except high-phonetic single-span replacements `>= 0.55`), `PURE_CLAUSE_INSERT_DELETE`, script-safe segmentation & single-CJK-char expansion (no 1-char CJK rules), volatile numbers/time/weekday blacklist, and span length caps (`wrong <= 16`, `right <= 32`).
3. **Admission, Dual-Stage Feedback & Revert Decay**:
   - Phonetic/orthographic score `>= 0.55` -> **1-shot `Active`** immediately.
   - Score `< 0.55` with `LCS >= 0.60` -> **2-shot `Candidate`** (promotes to `Active` on second confirmation; expires after 30 days).
   - If the user reverts `correct_surface` back to `wrong_surface` on a rule in `applied_rule_ids`, no reverse rule is created; instead `revert_count += 1`, `apply_mode` demotes from `deterministic` to `llm_hint`, `confidence *= 0.45`, and unpinned pairs disable at `revert_count >= 2`.
4. **SQLite WAL Persistence (`wrenkey.db`, `0600` on Unix)**:
   - Tables: `utterances`, `edit_events`, `lexicon_rules`, `correction_pairs` with `PRAGMA journal_mode=WAL; PRAGMA synchronous=NORMAL; PRAGMA foreign_keys=ON;`.

---

## 6. Cargo Workspace Crate Graph & Module Ownership

```text
                       ┌──────────────────────┐
                       │      src-tauri       │  (Tauri 2 tray, lazy WebView windows,
                       │    + ui/ (Vite TS)   │   IPC commands, setup wizard, HUD, inspector)
                       └──────────┬───────────┘
                                  │
                   ┌──────────────┴──────────────┐
                   ▼                             ▼
       ┌───────────────────────┐     ┌───────────────────────┐
       │   wrenkey-platform    │────►│     wrenkey-core      │
       │ (macOS/Win HAL, cpal, │     │ (frozen models/config/│
       │  pipeline, simulator) │     │  traits, streaming,   │
       └───────────────────────┘     │  phonetics, evolution,│
                                     │  refiner, asr, hub)   │
                                     └───────────▲───────────┘
                                                 │
                       ┌─────────────────────────┴───────────┐
                       │         wrenkey-asr-worker          │
                       │ (standalone child binary: stdin/out │
                       │  NDJSON + libloading transcribe.cpp)│
                       └─────────────────────────────────────┘
```

### Crate & Directory Ownership Map

| Crate / Directory | Responsibilities | Primary Owner |
|---|---|---|
| `crates/wrenkey-core` (`models.rs`, `config.rs`, `traits.rs`, `memory.rs`, `lib.rs`) | Frozen data models, cross-platform config & discovery, async/sync traits, process RSS & hardware profiling | `wrenkey-architect` (frozen in Phase 1) |
| `crates/wrenkey-core` (`streaming.rs`, `phonetics.rs`, `evolution.rs`, `refiner.rs`, `asr.rs`, `model_hub.rs`) | Grapheme LCP streaming session, pluggable `PhoneticMatcher`, 10-gate SQLite WAL self-evolution engine, 3-stage `llama-server` / Ollama / rule-only refiner, ASR worker lifecycle manager, SHA-256 first-run model downloader | `core-builder` |
| `crates/wrenkey-asr-worker` | Standalone ephemeral child binary: NDJSON `stdin`/`stdout` protocol, dynamic `libtranscribe` loading (`libloading`), Lookback Pause-Commit sliding window | `worker-platform-builder` |
| `crates/wrenkey-platform` | Cross-platform `cpal` audio capture, macOS passive `CGEventTap` + `CGEventSource` injector + `AXEditObserver`, Windows `WH_KEYBOARD_LL` + `SendInput`/`Ctrl+V` + `IUIAutomation` observer, `VoicePipelineCoordinator`, `SimulatedFocusedEditor` | `worker-platform-builder` |
| `src-tauri` + `ui/` | Tauri 2 system tray, lazy HUD / Settings / Lexicon Inspector / Setup Wizard windows, Tauri commands & event bridge, lightweight vanilla TypeScript UI | `tauri-ui-builder` |

---

## 7. Frozen Shared Traits (`wrenkey_core::traits`)

All cross-crate boundaries compile against these frozen traits (using `async_trait` for object-safe `Arc<dyn Trait>` sharing across Tokio tasks and Tauri managed state):

- **`AsrEngine`**: `start_utterance`, `feed_audio`, `finish_utterance`, `cancel_utterance`, `warmup`, `unload`, `runtime_state`.
- **`TextRefiner`**: `refine`, `warmup`, `unload`, `runtime_state`.
- **`SelfEvolutionStore`**: `record_utterance`, `process_observed_edit`, `export_asr_hotwords`, `apply_deterministic_prematch`, `retrieve_llm_hints`, `list_rules`, `list_correction_pairs`, `list_recent_utterances`, `list_recent_edit_events`, `add_manual_rule`, `set_pair_status`, `delete_pair`, `checkpoint`.
- **`PhoneticMatcher`**: `id`, `supports_language`, `index_keys`, `similarity_score`.
- **`HotkeyMonitor`**: `start`, `stop`, `subscribe`.
- **`AudioCapture`**: `start_capture`, `stop_capture`, `is_capturing`.
- **`TextInjector`**: `begin_utterance`, `apply_delta`, `end_utterance`.
- **`FocusedTextObserver`**: `capture_pre_insertion_context`, `start_observing`, `notify_non_synthetic_return`, `notify_next_hotkey_pressed`, `stop_observing`.

---

## 8. Testing & Verification Strategy

1. **Zero-Permission Cross-Platform Unit & Simulation Suite (`cargo test --workspace`)**:
   - Config/model serialization, hardware tiering, process memory sampling.
   - Grapheme-safe streaming LCP diffing & 16-UTF-16 chunking.
   - 26+ self-evolution matrix cases (homophones, cross-script transliterations, continuation stripping, chat Enter-submit empty buffer, whole-sentence rewrite rejection, number/date rejection, revert decay, SQLite WAL persistence).
   - 3-stage refiner (Stage 2A deterministic pre-match, fast-path skip, static system prompt construction, hallucination fallback, mock `AF_UNIX` protocol).
   - Push-to-talk debounce/chord-cancel/loopback state machine & end-to-end `SimulatedFocusedEditor` pipeline.
2. **Offline & Privacy Audit**:
   - Zero network calls outside `model_hub` (which only runs during explicit user-triggered setup downloads).
   - Zero personal paths, credentials, or telemetry endpoints anywhere in the repository.
