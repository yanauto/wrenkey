<div align="center">

<img src="assets/wrenkey-logo-256.png" width="112" height="112" alt="WrenKey logo" />

# WrenKey

**Strictly offline, self-evolving local voice input for macOS & Windows.**

[![CI](https://github.com/yanauto/wrenkey/actions/workflows/ci.yml/badge.svg)](https://github.com/yanauto/wrenkey/actions/workflows/ci.yml)
[![License: MIT](https://img.shields.io/badge/License-MIT-amber.svg)](LICENSE)
[![Platforms](https://img.shields.io/badge/Platforms-macOS%20arm64%20%7C%20Windows%20x64-1f2937)](#quick-install)
[![Offline Runtime](https://img.shields.io/badge/Runtime%20Network-0%20bytes-15803d)](#privacy--offline-verification)

**English** · [简体中文](README.zh-CN.md)

</div>

---

Hold one key (`Fn` on macOS, `RightAlt` on Windows), speak naturally, and watch clean text stream into any focused app. When WrenKey misrecognizes a name, acronym, or domain term and you fix it manually, WrenKey learns from your edit automatically—completely offline.

## Why WrenKey?

### 1. Learns from your manual edits
No manual dictionary maintenance required. After every dictation, WrenKey observes post-insertion corrections in the background (while unconditionally skipping password fields and system daemons), strips subsequent continuation typing with Gotoh affine-gap alignment, filters noise through **10 strict gates**, scores offline phonetic and cross-script similarity (e.g. `酷伯内提斯` ↔ `Kubernetes`, `swift ui` ↔ `SwiftUI`), and persists rules atomically to SQLite WAL. On your very next utterance, learned terms boost both ASR hotwords and post-refinement—with automatic revert decay if you undo a rule.

### 2. Unloads to ~0 MB model RAM when idle
Local speech and language models should not hold 4–6 GB of memory hostage while you work. WrenKey runs as a tiny tray host with lazy WebView windows, spawning `wrenkey-asr-worker` and `llama-server` on demand as isolated child processes. After configurable idle timeouts (`60s` ASR / `90s` LLM by default), child workers exit cleanly so macOS and Windows reclaim **100%** of GPU and RAM back to **0 MB**.

### 3. Auditable 100% offline runtime
Zero telemetry, zero analytics, zero cloud APIs, zero background update checks. The only HTTP client in the workspace lives in the explicit first-run model setup module (`model_hub`). Once your local GGUF models are verified via SHA-256 (or pointed to existing local files), runtime execution makes **zero outbound network connections**. Child worker IPC runs over anonymous `stdin`/`stdout` pipes and `0600` `AF_UNIX` domain sockets (loopback-only on Windows with proxy variables stripped).

---

## Feature Comparison

| Capability | WrenKey | Cloud Voice IMEs | Typical Local Whisper Tools |
|---|---|---|---|
| **Runtime Privacy** | 100% offline (`0` bytes outbound) | Audio & text sent to cloud | Local, often bundles update/telemetry checks |
| **Streaming Input** | Real-time grapheme LCP delta streaming | Yes | Usually batch after release |
| **Spoken Disfluency Cleanup** | Local `Qwen3.5-4B` (strips fillers & self-corrections, preserves tone) | Server-side | Rarely integrated |
| **Self-Evolving Lexicon** | Automatic post-edit capture + 10-gate phonetic learning + revert decay | Cloud user profile | Manual static word list only |
| **Idle Memory Footprint** | ~15 MB host · **0 MB** model RAM after idle timeout | Low local RAM | Often keeps 1–4 GB resident indefinitely |
| **Platform Safety** | Passive `.listenOnly` macOS `CGEventTap` & non-blocking Win32 `WH_KEYBOARD_LL` | OS-integrated | Varies |

---

## 30 Supported Languages

Powered by **Qwen3-ASR** (`1.7B` Full/Balanced or `0.6B` Lite) with native multilingual recognition and an optional **code-switch lock** that pins your primary language (`zh` / `en` / etc.) so short mixed-language technical terms do not trigger unwanted translation:

> Chinese (Mandarin), English, Cantonese, Japanese, Korean, German, French, Spanish, Portuguese, Italian, Russian, Arabic, Hindi, Indonesian, Malay, Thai, Vietnamese, Turkish, Dutch, Swedish, Danish, Finnish, Polish, Czech, Filipino, Persian, Greek, Romanian, Hungarian, Macedonian — plus Auto-detect.

---

## Quick Install

Download the latest prebuilt installer from [GitHub Releases](https://github.com/yanauto/wrenkey/releases):

- **macOS (Apple Silicon arm64)**: `WrenKey_*.dmg` (Metal accelerated)
- **Windows (x64)**: `WrenKey_*_x64-setup.exe` or `.msi` (Vulkan / CPU; CUDA optional)

### First-Run 2-Model Setup Flow

On first launch, WrenKey detects your CPU/GPU/RAM and opens a focused setup screen:

| Hardware Tier | Auto-Detection Rule | ASR Model | Spoken Refiner |
|---|---|---|---|
| **Full** | `>= 16 GB` RAM + Metal / CUDA / Vulkan GPU | `Qwen3-ASR-1.7B-Q8_0.gguf` (~2.0 GB) | `Qwen3.5-4B-Q4_K_M.gguf` (~2.6 GB) |
| **Balanced** | `10–15 GB` RAM + GPU, or `>= 16 GB` CPU | `Qwen3-ASR-1.7B` or `0.6B` | `Qwen3.5-4B-Q4_K_M.gguf` |
| **Lite** | `< 10 GB` RAM or low-resource CPU | `Qwen3-ASR-0.6B-Q8_0.gguf` (~0.7 GB) | Rule-only deterministic refiner |

1. Click **Download Models & Start** (SHA-256 verified) — or place existing `.gguf` files in the local models folder / HuggingFace cache for a 100% air-gapped setup.
2. **macOS permissions**: Grant **Microphone**, **Accessibility**, and **Input Monitoring** when prompted. For the smoothest `Fn` push-to-talk feel, set *System Settings → Keyboard → Press 🌐 key to → Do Nothing*.
3. **Windows**: Ready out of the box—no special permissions required. Hold `RightAlt` (customizable to `RightCtrl`, `CapsLock`, or `F13`) to dictate anywhere.

---

## Architecture Overview

```mermaid
flowchart LR
    HK["Push-to-Talk Hotkey<br/>(Passive OS Hook)"] --> CAP["cpal Audio Capture<br/>(16 kHz Mono f32)"]
    CAP -->|"stdin/stdout NDJSON"| ASR["wrenkey-asr-worker<br/>(transcribe.cpp + Qwen3-ASR)"]
    ASR -->|"Streaming Partials"| STR["Grapheme LCP Diff<br/>& TextInjector + HUD"]
    ASR -->|"Final Text"| REF["3-Stage TextRefiner<br/>(Deterministic -> Fast-Path -> llama-server)"]
    REF -->|"AF_UNIX / Loopback"| STR
    STR --> OBS["Background Edit Observer<br/>(AX / IUIAutomation)"]
    OBS -->|"Post-Edit Snapshot"| EVO["10-Gate Self-Evolution<br/>(Gotoh + Phonetics + SQLite WAL)"]
    EVO -->|"Top-50 Hotwords"| ASR
    EVO -->|"Rules & LLM Hints"| REF
```

For full design details—including macOS WindowServer safety invariants, Windows `IUIAutomation` MTA isolation, Gotoh continuation stripping, and all 10 noise-rejection gates—see [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md).

---

## Privacy & Offline Verification

You do not need to take our word for it. Audit the binaries and running processes directly:

### macOS
```bash
# 1. Inspect linked libraries on the ASR runtime (no unexpected network frameworks)
otool -L vendor/transcribe/lib/libtranscribe.dylib

# 2. Verify zero undefined network symbols in libtranscribe.dylib
nm -u vendor/transcribe/lib/libtranscribe.dylib | grep -iE "(socket|connect|curl|http|nsurl|cfnetwork)" || echo "0 network symbols"

# 3. Verify zero open TCP/UDP sockets during active dictation
lsof -i -a -p "$(pgrep -d, -f 'WrenKey|wrenkey-asr-worker|llama-server')"
```

### Windows (PowerShell)
```powershell
# Confirm WrenKey host and ASR worker hold zero external TCP connections
Get-Process | Where-Object { $_.ProcessName -match "wrenkey|llama-server" } | ForEach-Object {
    Get-NetTCPConnection -OwningProcess $_.Id -ErrorAction SilentlyContinue |
      Select-Object OwningProcess, LocalAddress, LocalPort, RemoteAddress, State
}
```

---

## Build from Source

### Prerequisites
- **Rust** `1.80+` (`rustup` with `rustfmt` & `clippy`)
- **Node.js** `22+` and **pnpm** `10+`
- **macOS**: Xcode Command Line Tools (`xcode-select --install`)
- **Windows**: Visual Studio Build Tools (C++ workload) + WebView2 Runtime

### 1. Fetch prebuilt native runtime libraries
```bash
# macOS (Apple Silicon Metal / Intel CPU)
./scripts/fetch-runtime-deps.sh --with-llama
```
```powershell
# Windows (Vulkan/CPU default; pass -Backend cuda for NVIDIA CUDA)
.\scripts\fetch-runtime-deps.ps1 -WithLlama
```

### 2. Build frontend & verify Rust workspace
```bash
pnpm --dir ui install --frozen-lockfile
pnpm --dir ui build

cargo test --workspace
cargo build --release --workspace
```

All unit tests, 30+ self-evolution matrix tests, and end-to-end `SimulatedFocusedEditor` pipeline tests run hermetically with **zero OS permissions** and **zero downloaded models**.

---

## Contributing & License

Contributions are welcome! See [CONTRIBUTING.md](CONTRIBUTING.md) for workspace conventions, privacy invariants, and testing guidelines.

Released under the [MIT License](LICENSE).
