import { invoke } from "@tauri-apps/api/core";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import type {
  AppStatus,
  DownloadProgressEvent,
  EditablePairMode,
  EvolutionData,
  HardwareTier,
  PermissionKind,
  RawPipelineUpdate,
  WrenKeyConfig,
} from "./types";

declare global {
  interface Window {
    __TAURI_INTERNALS__?: unknown;
  }
}

export function isTauriRuntime(): boolean {
  return typeof window !== "undefined" && "__TAURI_INTERNALS__" in window;
}

// Interactive in-memory mock fallback for browser preview outside Tauri
const mockDownloadListeners = new Set<(ev: DownloadProgressEvent) => void>();
let mockNextPairId = 104;

const mockStatus: AppStatus = {
  setup_completed: false,
  enabled: true,
  platform: navigator.userAgent.includes("Windows") ? "windows" : "macos",
  hardware_profile: {
    os: navigator.userAgent.includes("Windows") ? "windows" : "macos",
    arch: navigator.userAgent.includes("Windows") ? "x86_64" : "aarch64",
    cpu_brand: navigator.userAgent.includes("Windows") ? "x86_64 Desktop CPU" : "Apple Silicon",
    cpu_cores: 10,
    total_ram_bytes: 32 * 1024 ** 3,
    available_ram_bytes: 22 * 1024 ** 3,
    gpu_backend: navigator.userAgent.includes("Windows") ? "cuda" : "metal",
    gpu_name: navigator.userAgent.includes("Windows") ? "NVIDIA CUDA" : "Apple Silicon Metal",
    recommended_tier: "full",
  },
  recommended_tier: "full",
  models: [
    {
      id: "qwen3-asr-1.7b-q8",
      name: "Qwen3-ASR 1.7B (Q8_0)",
      role: "asr",
      size_bytes: 2_120_000_000,
      installed: false,
      path: null,
    },
    {
      id: "qwen3.5-4b-q4km",
      name: "Qwen3.5 4B (Q4_K_M)",
      role: "refiner",
      size_bytes: 2_740_000_000,
      installed: false,
      path: null,
    },
  ],
  permissions: {
    microphone: true,
    accessibility: true,
    input_monitoring: true,
    fn_usage_optimal: true,
  },
  config: {
    language: "auto",
    primary_language: "zh",
    code_switch_lock: true,
    hotkey: { kind: navigator.userAgent.includes("Windows") ? "right_alt" : "fn" },
    hardware_tier: "auto",
    enable_llm_refiner: true,
    asr_idle_unload_secs: 60,
    llm_idle_unload_secs: 90,
    fn_hold_debounce_ms: 180,
    setup_completed: false,
  },
  diagnostics: {
    host_memory_mb: 14.2,
    asr_state: "unloaded",
    asr_memory_mb: 0,
    llm_state: "unloaded",
    llm_memory_mb: 0,
    active_rules_count: 3,
    utterances_count: 18,
  },
};

const now = Date.now();
const mockEvolution: EvolutionData = {
  rules: [],
  pairs: [
    {
      id: 101,
      rule_id: 1,
      wrong_surface: "酷伯内提斯",
      correct_surface: "Kubernetes",
      match_kind: "cross_script",
      phonetic_score: 0.84,
      apply_mode: "deterministic",
      confidence: 0.94,
      confirm_count: 4,
      applied_count: 11,
      revert_count: 0,
      updated_at_ms: now - 3600_000,
    },
    {
      id: 102,
      rule_id: 2,
      wrong_surface: "swift ui",
      correct_surface: "SwiftUI",
      match_kind: "casing_spacing",
      phonetic_score: 0.98,
      apply_mode: "deterministic",
      confidence: 0.96,
      confirm_count: 3,
      applied_count: 7,
      revert_count: 0,
      updated_at_ms: now - 7200_000,
    },
    {
      id: 103,
      rule_id: 3,
      wrong_surface: "严总",
      correct_surface: "研总",
      match_kind: "homophone",
      phonetic_score: 1.0,
      apply_mode: "llm_hint",
      confidence: 0.78,
      confirm_count: 1,
      applied_count: 2,
      revert_count: 1,
      updated_at_ms: now - 14400_000,
    },
  ],
  utterances: [
    {
      id: "utt-1",
      created_at_ms: now - 420_000,
      app_bundle_id: "com.microsoft.VSCode",
      raw_asr_text: "呃那个我们把酷伯内提斯的部署脚本整理一下吧",
      inserted_text: "我们把 Kubernetes 的部署脚本整理一下吧。",
      applied_rule_ids: [1],
      asr_latency_ms: 215,
      llm_latency_ms: 340,
    },
    {
      id: "utt-2",
      created_at_ms: now - 1800_000,
      app_bundle_id: "com.apple.Notes",
      raw_asr_text: "不错呀，还挺快",
      inserted_text: "不错呀，还挺快。",
      applied_rule_ids: [],
      asr_latency_ms: 170,
      llm_latency_ms: 1,
    },
  ],
  edit_events: [
    {
      id: 201,
      utterance_id: "utt-1",
      observed_at_ms: now - 410_000,
      end_reason: "quiet_after_edit",
      observed_span: "我们把 Kubernetes 的部署脚本整理一下吧。",
      lcs_ratio: 0.89,
      decision: "learned",
      reject_reason: null,
    },
    {
      id: 202,
      utterance_id: "utt-2",
      observed_at_ms: now - 1790_000,
      end_reason: "return_pressed",
      observed_span: "周四下午三点开会",
      lcs_ratio: 0.82,
      decision: "rejected",
      reject_reason: "NUMERAL_OR_DATE_MUTABLE",
    },
  ],
};

function clone<T>(v: T): T {
  return JSON.parse(JSON.stringify(v)) as T;
}

export async function getStatus(): Promise<AppStatus> {
  if (isTauriRuntime()) {
    return invoke<AppStatus>("get_status");
  }
  return clone(mockStatus);
}

export async function startModelDownload(tier: HardwareTier): Promise<void> {
  if (isTauriRuntime()) {
    await invoke("start_model_download", { tier });
    return;
  }
  const activeModels =
    tier === "lite" ? mockStatus.models.slice(0, 1) : mockStatus.models;
  for (const model of activeModels) {
    if (model.installed) continue;
    for (let step = 1; step <= 10; step++) {
      await new Promise((r) => setTimeout(r, 95));
      const downloaded = Math.round((model.size_bytes * step) / 10);
      const ev: DownloadProgressEvent = {
        model_id: model.id,
        downloaded_bytes: downloaded,
        total_bytes: model.size_bytes,
        status: step < 10 ? "downloading" : "verifying",
        error: null,
      };
      mockDownloadListeners.forEach((cb) => cb(ev));
    }
    await new Promise((r) => setTimeout(r, 140));
    model.installed = true;
    model.path = `~/.local/share/WrenKey/models/${model.id}.gguf`;
    const doneEv: DownloadProgressEvent = {
      model_id: model.id,
      downloaded_bytes: model.size_bytes,
      total_bytes: model.size_bytes,
      status: "completed",
      error: null,
    };
    mockDownloadListeners.forEach((cb) => cb(doneEv));
  }
}

export async function completeSetup(): Promise<void> {
  if (isTauriRuntime()) {
    await invoke("complete_setup");
    return;
  }
  mockStatus.setup_completed = true;
  mockStatus.config.setup_completed = true;
}

export async function getEvolutionData(): Promise<EvolutionData> {
  if (isTauriRuntime()) {
    return invoke<EvolutionData>("get_evolution_data");
  }
  return clone(mockEvolution);
}

export async function addManualRule(
  wrong: string,
  correct: string,
  pinned: boolean,
): Promise<void> {
  if (isTauriRuntime()) {
    await invoke("add_manual_rule", { wrong, correct, pinned });
    return;
  }
  const id = mockNextPairId++;
  mockEvolution.pairs.unshift({
    id,
    rule_id: id,
    wrong_surface: wrong,
    correct_surface: correct,
    match_kind: "manual",
    phonetic_score: 1.0,
    apply_mode: pinned ? "deterministic" : "llm_hint",
    confidence: 1.0,
    confirm_count: 1,
    applied_count: 0,
    revert_count: 0,
    updated_at_ms: Date.now(),
  });
  mockStatus.diagnostics.active_rules_count = mockEvolution.pairs.filter(
    (p) => p.apply_mode !== "disabled",
  ).length;
}

export async function setPairMode(id: number, mode: EditablePairMode): Promise<void> {
  if (isTauriRuntime()) {
    await invoke("set_pair_mode", { id, mode });
    return;
  }
  const found = mockEvolution.pairs.find((p) => p.id === id);
  if (found) {
    found.apply_mode = mode;
    found.updated_at_ms = Date.now();
  }
  mockStatus.diagnostics.active_rules_count = mockEvolution.pairs.filter(
    (p) => p.apply_mode !== "disabled",
  ).length;
}

export async function deletePair(id: number): Promise<void> {
  if (isTauriRuntime()) {
    await invoke("delete_pair", { id });
    return;
  }
  mockEvolution.pairs = mockEvolution.pairs.filter((p) => p.id !== id);
  mockStatus.diagnostics.active_rules_count = mockEvolution.pairs.filter(
    (p) => p.apply_mode !== "disabled",
  ).length;
}

export async function saveConfig(config: WrenKeyConfig): Promise<void> {
  if (isTauriRuntime()) {
    await invoke("save_config", { config });
    return;
  }
  mockStatus.config = clone(config);
}

export async function toggleEnabled(enabled: boolean): Promise<void> {
  if (isTauriRuntime()) {
    await invoke("toggle_enabled", { enabled });
    return;
  }
  mockStatus.enabled = enabled;
}

export async function unloadModelsNow(): Promise<void> {
  if (isTauriRuntime()) {
    await invoke("unload_models_now");
    return;
  }
  mockStatus.diagnostics.asr_state = "unloaded";
  mockStatus.diagnostics.asr_memory_mb = 0;
  mockStatus.diagnostics.llm_state = "unloaded";
  mockStatus.diagnostics.llm_memory_mb = 0;
}

export async function openPermissionSettings(kind: PermissionKind): Promise<void> {
  if (isTauriRuntime()) {
    await invoke("open_permission_settings", { kind });
    return;
  }
  if (kind === "microphone") mockStatus.permissions.microphone = true;
  if (kind === "accessibility") mockStatus.permissions.accessibility = true;
  if (kind === "input_monitoring") mockStatus.permissions.input_monitoring = true;
}

export async function listenDownloadProgress(
  handler: (event: DownloadProgressEvent) => void,
): Promise<UnlistenFn> {
  if (isTauriRuntime()) {
    return listen<DownloadProgressEvent>("download-progress", (e) => handler(e.payload));
  }
  mockDownloadListeners.add(handler);
  return () => {
    mockDownloadListeners.delete(handler);
  };
}

export async function listenPipelineUpdate(
  handler: (event: RawPipelineUpdate) => void,
): Promise<UnlistenFn> {
  if (isTauriRuntime()) {
    return listen<RawPipelineUpdate>("pipeline-update", (e) => handler(e.payload));
  }
  return () => {};
}

export async function listenNavigate(handler: (view: string) => void): Promise<UnlistenFn> {
  if (isTauriRuntime()) {
    return listen<string>("navigate", (e) => handler(e.payload));
  }
  return () => {};
}
