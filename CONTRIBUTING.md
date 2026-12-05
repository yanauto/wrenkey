# Contributing to WrenKey

Thank you for your interest in contributing to **WrenKey**! This guide covers repository layout, development workflow, hard architectural invariants, and our pull request checklist.

## Hard Architectural Invariants

Every pull request must preserve these four guarantees:

1. **100% Strictly Offline Runtime**:
   - No telemetry, analytics, crash-reporting endpoints, or background update checks.
   - Outbound HTTP code is strictly restricted to the explicit first-run setup module (`crates/wrenkey-core/src/model_hub.rs`).
   - Worker IPC must stay local (`stdin`/`stdout` NDJSON pipes, `0600` `AF_UNIX` sockets on Unix, loopback-only `127.0.0.1` with proxy variables stripped on Windows).
2. **Zero Idle Model Memory**:
   - Heavy inference runs exclusively in ephemeral child processes (`wrenkey-asr-worker`, `llama-server`) that exit after idle timeouts so the OS reclaims 100% of GPU and RAM.
   - Keep `ui/` lean (vanilla TypeScript + clean CSS, no heavy runtime framework bloat) and keep WebView windows lazy.
3. **OS Input & Accessibility Safety**:
   - **macOS**: Global hotkey hooks must remain passive (`kCGEventTapOptionListenOnly` + `kCGTailAppendEventTap`), never subscribe to `NX_SYSDEFINED`, do zero allocations/locks inside the C callback, set `localEventsSuppressionInterval = 0.0` on synthetic `CGEventSource`, and enforce `0.25s` `AXUIElementSetMessagingTimeout` on a dedicated background run loop while skipping self PID, password fields, and system daemons.
   - **Windows**: `WH_KEYBOARD_LL` runs on a dedicated pump thread and immediately chains `CallNextHookEx`; `IUIAutomation` runs on a dedicated MTA COM thread and skips password fields and Windows shell processes.
4. **Cross-Platform Shared Core**:
   - Business logic (streaming grapheme diffing, phonetics, 10-gate self-evolution, SQLite WAL persistence, refiner orchestration) belongs in `crates/wrenkey-core`.
   - OS-specific hooks, injection, and accessibility code belongs in `crates/wrenkey-platform`.

## Workspace Layout

| Path | Role |
|---|---|
| `crates/wrenkey-core` | Pure cross-platform domain models, config, streaming LCP diff, multilingual phonetics, 10-gate SQLite WAL self-evolution engine, 3-stage refiner, ASR manager, setup-only `model_hub` |
| `crates/wrenkey-asr-worker` | Standalone ephemeral child binary wrapping `transcribe.cpp` via `libloading` over `stdin`/`stdout` NDJSON |
| `crates/wrenkey-platform` | Cross-platform `cpal` audio capture, macOS/Windows native adapters, `VoicePipelineCoordinator`, `SimulatedFocusedEditor` |
| `src-tauri` | Tauri 2 system tray shell, lazy windows, IPC command bridge |
| `ui` | Lightweight vanilla TypeScript + CSS frontend (`index.html` main app + `hud.html` floating capsule) |
| `scripts` | Cross-platform runtime library fetchers (`fetch-runtime-deps.sh` / `.ps1`) |
| `docs/ARCHITECTURE.md` | Full technical architecture specification |

## Local Development Setup

### Prerequisites
- Rust `1.80+` (`rustup component add rustfmt clippy`)
- Node.js `22+` and pnpm `10+`
- macOS Xcode Command Line Tools, or Windows Visual Studio C++ Build Tools + WebView2

### Running Tests (No Permissions or Models Required)

```bash
# 1. Frontend type-check & production bundle
pnpm --dir ui install --frozen-lockfile
pnpm --dir ui build

# 2. Rust formatting, strict Clippy, and full unit + simulation suite
cargo fmt --all -- --check
RUSTFLAGS="-D warnings" cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

### Live Model Tests (Optional)

To run real-model integration tests locally after fetching runtime dependencies (`./scripts/fetch-runtime-deps.sh --with-llama` or `.\scripts\fetch-runtime-deps.ps1 -WithLlama`) and placing GGUF models in your local models directory:

```bash
WRENKEY_LIVE_TESTS=1 cargo test --workspace -- --ignored
```

## Pull Request Checklist

- [ ] `pnpm --dir ui build` succeeds with zero TypeScript errors.
- [ ] `cargo fmt --all -- --check` passes cleanly.
- [ ] `RUSTFLAGS="-D warnings" cargo clippy --workspace --all-targets -- -D warnings` passes with zero warnings.
- [ ] `cargo test --workspace` passes with new tests covering any behavior change or bug fix.
- [ ] No hardcoded user paths, credentials, personal data, or unrequested outbound network calls were introduced.
- [ ] User-visible changes update `README.md` / `README.zh-CN.md` or `docs/ARCHITECTURE.md` as appropriate.
