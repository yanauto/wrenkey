export type HardwareTier = "auto" | "full" | "balanced" | "lite";
export type PairMode = "deterministic" | "llm_hint" | "candidate" | "disabled";
export type EditablePairMode = "deterministic" | "llm_hint" | "disabled";
export type PermissionKind = "microphone" | "accessibility" | "input_monitoring";
export type UiLocale = "en" | "zh";
export type AppView = "setup" | "lexicon" | "settings";

export type HotkeyKind =
  | "fn"
  | "right_alt"
  | "right_ctrl"
  | "right_command"
  | "caps_lock"
  | "f13"
  | "custom";

export interface HotkeyBindingObj {
  kind: HotkeyKind;
  code?: string;
}

export type HotkeyBinding = HotkeyBindingObj | string;

export interface HardwareProfileObj {
  os?: string;
  arch?: string;
  cpu_brand?: string;
  cpu_cores?: number;
  total_ram_bytes?: number;
  available_ram_bytes?: number;
  gpu_backend?: "metal" | "cuda" | "vulkan" | "cpu_only" | string;
  gpu_name?: string | null;
  recommended_tier?: HardwareTier;
}

export interface ModelStatusItem {
  id: string;
  name: string;
  role: string;
  size_bytes: number;
  installed: boolean;
  path?: string | null;
}

export interface PermissionStatus {
  microphone: boolean;
  accessibility: boolean;
  input_monitoring: boolean;
  fn_usage_optimal: boolean;
}

export interface WrenKeyConfig {
  language: string;
  primary_language: string;
  code_switch_lock: boolean;
  hotkey: HotkeyBinding;
  hardware_tier: HardwareTier;
  enable_llm_refiner: boolean;
  refiner_backend_preference?: string;
  allow_refiner_fallback?: boolean;
  asr_idle_unload_secs: number;
  llm_idle_unload_secs: number;
  fn_hold_debounce_ms?: number;
  edit_watch_timeout_secs?: number;
  edit_quiet_finalize_ms?: number;
  edit_fallback_poll_interval_ms?: number;
  max_asr_hotwords?: number;
  max_llm_hints?: number;
  custom_models_dir?: string | null;
  setup_completed: boolean;
  [key: string]: unknown;
}

export type WorkerStateValue =
  | string
  | { state: string; pid?: number; memory_bytes?: number | null; message?: string };

export interface StatusDiagnostics {
  host_memory_mb: number;
  asr_state: WorkerStateValue;
  asr_memory_mb: number;
  llm_state: WorkerStateValue;
  llm_memory_mb: number;
  active_rules_count: number;
  utterances_count: number;
}

export interface AppStatus {
  setup_completed: boolean;
  enabled?: boolean;
  platform: "macos" | "windows" | string;
  hardware_profile: HardwareProfileObj | string;
  recommended_tier: HardwareTier;
  models: ModelStatusItem[];
  permissions: PermissionStatus;
  config: WrenKeyConfig;
  diagnostics: StatusDiagnostics;
}

export interface DownloadProgressEvent {
  model_id: string;
  downloaded_bytes: number;
  total_bytes: number;
  status?: string;
  phase?: string;
  percent?: number;
  error?: string | null;
}

export interface LexiconRule {
  id: number;
  canonical_term: string;
  pinyin_key?: string;
  term_kind?: string;
  status: string;
  confirm_count: number;
  hit_count: number;
  reject_count: number;
  pinned_by_user: boolean;
  updated_at_ms: number;
}

export interface CorrectionPair {
  id: number;
  rule_id: number;
  wrong_surface: string;
  correct_surface: string;
  match_kind: string;
  phonetic_score: number;
  apply_mode: PairMode | string;
  confidence: number;
  confirm_count: number;
  applied_count: number;
  revert_count: number;
  app_scope?: string;
  updated_at_ms: number;
}

export interface UtteranceRecord {
  id: string;
  created_at_ms: number;
  app_bundle_id: string;
  raw_asr_text: string;
  prematched_text?: string;
  inserted_text: string;
  applied_rule_ids: number[];
  asr_latency_ms: number;
  llm_latency_ms: number;
}

export interface EditEventRecord {
  id: number;
  utterance_id: string;
  observed_at_ms: number;
  end_reason: string;
  observed_span: string;
  lcs_ratio: number;
  decision: "learned" | "reverted" | "rejected" | string;
  reject_reason?: string | null;
  extracted_pairs_json?: string;
}

export interface EvolutionData {
  rules: LexiconRule[];
  pairs: CorrectionPair[];
  utterances: UtteranceRecord[];
  edit_events: EditEventRecord[];
}

export type HudStateName = "idle" | "recording" | "refining" | "learned_toast" | "error";

export interface RawPipelineUpdate {
  state: HudStateName | { state: HudStateName; message?: string };
  audio_level?: number;
  partial_text?: string;
  committed_text?: string;
  volatile_text?: string;
  toast_message?: string | null;
  last_final_text?: string | null;
}

export interface NormalizedHudUpdate {
  state: HudStateName;
  audio_level: number;
  partial_text: string;
  toast_message: string;
}

export function normalizeWorkerState(value: WorkerStateValue): string {
  if (typeof value === "string") return value.toLowerCase();
  if (value && typeof value === "object" && typeof value.state === "string") {
    return value.state.toLowerCase();
  }
  return "unloaded";
}

export function normalizeHotkeyKind(binding: HotkeyBinding | undefined): HotkeyKind {
  if (!binding) return "fn";
  if (typeof binding === "string") return binding.toLowerCase() as HotkeyKind;
  return (binding.kind || "fn").toLowerCase() as HotkeyKind;
}

export function serializeHotkey(kind: HotkeyKind): HotkeyBindingObj {
  return { kind };
}

export function formatHardwareSummary(profile: HardwareProfileObj | string): string {
  if (typeof profile === "string") return profile;
  const backendMap: Record<string, string> = {
    metal: "Apple Silicon Metal",
    cuda: "NVIDIA CUDA",
    vulkan: "Vulkan GPU",
    cpu_only: "CPU Lite",
  };
  const gpu = profile.gpu_name?.trim() || backendMap[(profile.gpu_backend || "").toLowerCase()] || "Local Compute";
  const ramGb =
    typeof profile.total_ram_bytes === "number" && profile.total_ram_bytes > 0
      ? `${Math.round(profile.total_ram_bytes / (1024 ** 3))} GB RAM`
      : null;
  return ramGb ? `${gpu} · ${ramGb}` : gpu;
}

export function normalizeHudUpdate(raw: RawPipelineUpdate): NormalizedHudUpdate {
  let state: HudStateName = "idle";
  let taggedMsg = "";
  if (typeof raw.state === "string") {
    state = raw.state;
  } else if (raw.state && typeof raw.state === "object") {
    state = raw.state.state;
    taggedMsg = raw.state.message || "";
  }
  const combined =
    raw.partial_text !== undefined
      ? raw.partial_text
      : `${raw.committed_text || ""}${raw.volatile_text || ""}`;
  return {
    state,
    audio_level: Math.max(0, Math.min(1, Number(raw.audio_level ?? 0))),
    partial_text: combined.trim(),
    toast_message: (raw.toast_message || taggedMsg || "").trim(),
  };
}

export function formatBytes(bytes: number): string {
  if (!Number.isFinite(bytes) || bytes <= 0) return "0 B";
  const gb = bytes / (1024 ** 3);
  if (gb >= 1) return `${gb.toFixed(gb >= 10 ? 1 : 2)} GB`;
  const mb = bytes / (1024 ** 2);
  if (mb >= 1) return `${mb.toFixed(mb >= 100 ? 0 : 1)} MB`;
  return `${Math.round(bytes / 1024)} KB`;
}
