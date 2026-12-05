<div align="center">

<img src="assets/wrenkey-logo-256.png" width="112" height="112" alt="WrenKey 标志" />

# WrenKey

**专为 macOS 与 Windows 打造的纯本地、可自进化离线语音输入系统。**

[![CI](https://github.com/yanauto/wrenkey/actions/workflows/ci.yml/badge.svg)](https://github.com/yanauto/wrenkey/actions/workflows/ci.yml)
[![License: MIT](https://img.shields.io/badge/License-MIT-amber.svg)](LICENSE)
[![Platforms](https://img.shields.io/badge/Platforms-macOS%20arm64%20%7C%20Windows%20x64-1f2937)](#快速安装)
[![Offline Runtime](https://img.shields.io/badge/运行期网络流量-0%20字节-15803d)](#隐私与离线审计)

[English](README.md) · **简体中文**

</div>

---

按住一个键（macOS 默认 `Fn`，Windows 默认 `RightAlt`）自然说话，文字就会实时流式上屏到任意当前焦点输入框。当你手动改对一个被识别错的专有名词、人名或术语后，WrenKey 会自动捕捉并学习这次纠正——全程完全离线，越用越懂你。

## 核心亮点

### 1. 从你的手动修改中自动进化
无需手动维护词表。每次语音上屏后，WrenKey 在后台观察你的修改（自动严格跳过密码框与系统进程），通过 Gotoh 仿射空位对齐剥离后续续写，经过 **10 道噪音过滤门禁**与离线拼音/跨语种音近打分（如 `酷伯内提斯` ↔ `Kubernetes`、`swift ui` ↔ `SwiftUI`），以原子事务持久化到 SQLite WAL。下一次再说到该词时，学习结果会同时注入 ASR 热词与口语整理提示；若某条规则被你手动改回，系统还会自动降权退化，杜绝反复误纠。

### 2. 空闲自动卸载，模型内存归零
本地语音与大模型不该在日常工作中长期霸占数 GB 内存。WrenKey 采用极简托盘主进程 + 懒加载 WebView 架构，`wrenkey-asr-worker` 与 `llama-server` 均以独立按需子进程运行。空闲超过设定时长（默认 ASR `60 秒` / LLM `90 秒`）后子进程自动退出，由操作系统 **100% 回收**全部显存与统一内存至 **0 MB**。

### 3. 可审计的 100% 纯离线运行期
零遥测、零统计、零云端接口、零静默更新检查。整个仓库中唯一的 HTTP 下载逻辑被严格隔离在首次引导模块 `model_hub` 内；一旦本地 GGUF 模型通过 SHA-256 校验（或直接指向本机已有模型文件），日常运行期对外网络流量严格为 **0 字节**。子进程通信全程使用匿名 `stdin`/`stdout` 管道与 `0600` 权限 `AF_UNIX` 域套接字（Windows 使用剥离代理的纯本机 `127.0.0.1` 回环）。

---

## 特性对比

| 能力维度 | WrenKey | 云端语音输入法 | 常见本地 Whisper 工具 |
|---|---|---|---|
| **运行期隐私** | 100% 纯离线（对外流量 `0` 字节） | 音频与文本上传云端 | 本地识别，常夹带遥测或联网检查 |
| **流式边说边出字** | 字素级 LCP 增量流式上屏 | 支持 | 多数松手后整段输出 |
| **口语废词与改口整理** | 本地 `Qwen3.5-4B`（去「嗯/那个」与改口，保留自然语气词） | 云端处理 | 较少集成 |
| **自进化个人词库** | 后台自动捕捉手动纠正 + 10 门禁音近学习 + 回退衰减 | 云端画像 | 仅支持手工维护静态词表 |
| **空闲内存占用** | 主进程约 15 MB · 空闲后模型内存 **0 MB** | 本地占用低 | 常驻 1–4 GB 难以释放 |
| **系统安全设计** | macOS 被动只读 `.listenOnly` 钩子 / Windows 非阻塞 `WH_KEYBOARD_LL` | 系统集成 | 参差不齐 |

---

## 支持 30 种语言

基于 **Qwen3-ASR**（全量/均衡档 `1.7B`，轻量档 `0.6B`），原生支持 30 种语言与自动识别，并提供**中英混说主语锁定（Code-switch lock）**，防止夹杂短英文术语时触发意外跨语种翻译：

> 中文（普通话）、英语、粤语、日语、韩语、德语、法语、西班牙语、葡萄牙语、意大利语、俄语、阿拉伯语、印地语、印度尼西亚语、马来语、泰语、越南语、土耳其语、荷兰语、瑞典语、丹麦语、芬兰语、波兰语、捷克语、菲律宾语、波斯语、希腊语、罗马尼亚语、匈牙利语、马其顿语（以及自动检测）。

---

## 快速安装

前往 [GitHub Releases](https://github.com/yanauto/wrenkey/releases) 下载对应平台安装包：

- **macOS（Apple Silicon arm64）**：`WrenKey_*.dmg`（Metal GPU 加速）
- **Windows（x64）**：`WrenKey_*_x64-setup.exe` 或 `.msi`（Vulkan / CPU，可选 CUDA）

### 首次启动 2 模型引导

首次启动时，WrenKey 自动探测本机 CPU/GPU 与内存，并推荐最合适的性能档位：

| 硬件档位 | 自动匹配规则 | 语音识别模型（ASR） | 口语整理模型（Refiner） |
|---|---|---|---|
| **Full（全量）** | `>= 16 GB` 内存 + Metal / CUDA / Vulkan GPU | `Qwen3-ASR-1.7B-Q8_0.gguf`（约 2.0 GB） | `Qwen3.5-4B-Q4_K_M.gguf`（约 2.6 GB） |
| **Balanced（均衡）** | `10–15 GB` 内存 + GPU，或 `>= 16 GB` 纯 CPU | `Qwen3-ASR-1.7B` 或 `0.6B` | `Qwen3.5-4B-Q4_K_M.gguf` |
| **Lite（轻量）** | `< 10 GB` 内存或低配纯 CPU 机器 | `Qwen3-ASR-0.6B-Q8_0.gguf`（约 0.7 GB） | 纯确定性规则整理（零大模型显存开销） |

1. 点击 **「下载模型并开始」**（自动校验 SHA-256）——若本机目录或 HuggingFace 缓存已有对应 `.gguf` 文件，WrenKey 会自动识别，实现完全断网安装。
2. **macOS 权限**：按引导授予**麦克风**、**辅助功能**与**输入监控**权限；建议在 *系统设置 → 键盘 → 按下 🌐 键时* 选择「无操作」，获得最顺手的 `Fn` 按住说话体验。
3. **Windows**：开箱即用，无需额外授予系统权限；按住 `RightAlt`（可在设置中切换为 `RightCtrl`、`CapsLock` 或 `F13`）即可在任意窗口说话输入。

---

## 架构概览

```mermaid
flowchart LR
    HK["按住说话快捷键<br/>（被动只读系统钩子）"] --> CAP["cpal 音频采集<br/>（16 kHz 单声道 f32）"]
    CAP -->|"stdin/stdout NDJSON"| ASR["wrenkey-asr-worker<br/>（transcribe.cpp + Qwen3-ASR）"]
    ASR -->|"实时中间结果"| STR["字素级 LCP 增量上屏<br/>TextInjector + 悬浮 HUD"]
    ASR -->|"最终文本"| REF["三阶段口语整理器<br/>（规则预匹配 -> 短句快路径 -> llama-server）"]
    REF -->|"AF_UNIX / 本机回环"| STR
    STR --> OBS["后台编辑观察器<br/>（AX / IUIAutomation）"]
    OBS -->|"手动修改快照"| EVO["10 门禁自进化引擎<br/>（Gotoh 对齐 + 音近打分 + SQLite WAL）"]
    EVO -->|"Top-50 动态热词"| ASR
    EVO -->|"确定性规则与 LLM 提示"| REF
```

完整技术设计与平台安全约束（macOS WindowServer 防卡死机制、Windows `IUIAutomation` MTA 线程隔离、Gotoh 续写剥离及 10 道门禁规则）请阅读 [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md)。

---

## 隐私与离线审计

你无需仅凭信任，可以随时使用系统命令独立验证二进制依赖与实时网络连接：

### macOS
```bash
# 1. 检查 ASR 动态库链接项（无多余网络框架）
otool -L vendor/transcribe/lib/libtranscribe.dylib

# 2. 验证 libtranscribe.dylib 未引用任何网络符号
nm -u vendor/transcribe/lib/libtranscribe.dylib | grep -iE "(socket|connect|curl|http|nsurl|cfnetwork)" || echo "0 network symbols"

# 3. 语音输入期间验证零 TCP/UDP 外连端口
lsof -i -a -p "$(pgrep -d, -f 'WrenKey|wrenkey-asr-worker|llama-server')"
```

### Windows（PowerShell）
```powershell
# 确认 WrenKey 主进程及语音子进程无任何对外 TCP 连接
Get-Process | Where-Object { $_.ProcessName -match "wrenkey|llama-server" } | ForEach-Object {
    Get-NetTCPConnection -OwningProcess $_.Id -ErrorAction SilentlyContinue |
      Select-Object OwningProcess, LocalAddress, LocalPort, RemoteAddress, State
}
```

---

## 从源码构建

### 环境依赖
- **Rust** `1.80+`（含 `rustfmt` 与 `clippy`）
- **Node.js** `22+` 与 **pnpm** `10+`
- **macOS**：Xcode Command Line Tools（`xcode-select --install`）
- **Windows**：Visual Studio Build Tools（C++ 桌面开发组件）与 WebView2 Runtime

### 1. 拉取本地推理运行库
```bash
# macOS（自动匹配 Apple Silicon Metal 或 Intel CPU）
./scripts/fetch-runtime-deps.sh --with-llama
```
```powershell
# Windows（默认 Vulkan/CPU；NVIDIA 显卡可传 -Backend cuda）
.\scripts\fetch-runtime-deps.ps1 -WithLlama
```

### 2. 构建前端并运行全量测试
```bash
pnpm --dir ui install --frozen-lockfile
pnpm --dir ui build

cargo test --workspace
cargo build --release --workspace
```

全部单元测试、30+ 自进化矩阵用例以及基于 `SimulatedFocusedEditor` 的跨平台端到端测试均可在**无系统权限、无模型文件**的环境下秒级运行。

---

## 参与贡献与开源协议

欢迎提交 Issue 与 Pull Request！请先阅读 [CONTRIBUTING.md](CONTRIBUTING.md) 了解模块边界、隐私红线与测试规范。

本项目采用 [MIT License](LICENSE) 开源。
