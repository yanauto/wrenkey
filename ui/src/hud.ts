import "./hud.css";
import { listen } from "@tauri-apps/api/event";
import { normalizeHudUpdate, type NormalizedHudUpdate, type RawPipelineUpdate } from "./types";

const BAR_COUNT = 7;
const BAR_WEIGHTS = [0.42, 0.68, 0.92, 1.0, 0.88, 0.64, 0.4];
const BAR_PHASES = [0.0, 1.1, 2.3, 0.6, 1.9, 3.0, 1.4];

const isZh = (navigator.language || "en").toLowerCase().startsWith("zh");
const TEXT_LISTENING = isZh ? "聆听中…" : "Listening…";
const TEXT_REFINING = isZh ? "整理中…" : "Refining…";
const TEXT_LEARNED = isZh ? "已学习" : "Learned";

let current: NormalizedHudUpdate = {
  state: "idle",
  audio_level: 0,
  partial_text: "",
  toast_message: "",
};

let smoothedLevel = 0;
let rafId: number | null = null;
let capsuleEl: HTMLDivElement | null = null;
let barsWrapEl: HTMLDivElement | null = null;
let iconEl: HTMLSpanElement | null = null;
let textEl: HTMLSpanElement | null = null;
let barEls: HTMLSpanElement[] = [];

function isTauri(): boolean {
  return typeof window !== "undefined" && "__TAURI_INTERNALS__" in window;
}

function tailSlice(text: string, maxChars = 28): string {
  const trimmed = text.trim();
  if (trimmed.length <= maxChars) return trimmed;
  return `…${trimmed.slice(trimmed.length - (maxChars - 1))}`;
}

function mountHud(): void {
  const root = document.querySelector<HTMLElement>("#hud-root");
  if (!root) return;

  capsuleEl = document.createElement("div");
  capsuleEl.className = "capsule state-idle";

  barsWrapEl = document.createElement("div");
  barsWrapEl.className = "waveform";
  barEls = [];
  for (let i = 0; i < BAR_COUNT; i++) {
    const bar = document.createElement("span");
    bar.className = "wave-bar";
    barsWrapEl.appendChild(bar);
    barEls.push(bar);
  }

  iconEl = document.createElement("span");
  iconEl.className = "hud-icon";
  iconEl.hidden = true;

  textEl = document.createElement("span");
  textEl.className = "hud-text";

  capsuleEl.append(barsWrapEl, iconEl, textEl);
  root.replaceChildren(capsuleEl);
}

function tickWave(nowMs: number): void {
  if (current.state !== "recording" && current.state !== "refining") {
    rafId = null;
    return;
  }

  const target =
    current.state === "recording" ? Math.max(0.08, current.audio_level) : 0.28;
  smoothedLevel += (target - smoothedLevel) * 0.24;

  const tSec = nowMs * 0.008;
  for (let i = 0; i < barEls.length; i++) {
    const wave =
      current.state === "recording"
        ? 0.55 + 0.45 * Math.sin(tSec * 1.4 + BAR_PHASES[i])
        : 0.45 + 0.35 * Math.sin(tSec * 0.8 + i * 0.65);
    const heightPx = 4 + 14 * smoothedLevel * BAR_WEIGHTS[i] * wave;
    barEls[i].style.height = `${heightPx.toFixed(1)}px`;
  }

  rafId = window.requestAnimationFrame(tickWave);
}

function ensureWaveLoop(): void {
  if (rafId === null) {
    rafId = window.requestAnimationFrame(tickWave);
  }
}

function stopWaveLoop(): void {
  if (rafId !== null) {
    window.cancelAnimationFrame(rafId);
    rafId = null;
  }
}

function applyUpdate(update: NormalizedHudUpdate): void {
  current = update;
  if (!capsuleEl || !barsWrapEl || !iconEl || !textEl) return;

  const isVisible = update.state !== "idle";
  capsuleEl.className = `capsule state-${update.state}${isVisible ? " visible" : ""}`;

  if (update.state === "recording") {
    barsWrapEl.hidden = false;
    iconEl.hidden = true;
    const display = update.partial_text
      ? tailSlice(update.partial_text)
      : TEXT_LISTENING;
    textEl.textContent = display;
    textEl.className = update.partial_text ? "hud-text" : "hud-text muted";
    ensureWaveLoop();
  } else if (update.state === "refining") {
    barsWrapEl.hidden = false;
    iconEl.hidden = true;
    textEl.textContent = update.partial_text
      ? tailSlice(update.partial_text)
      : TEXT_REFINING;
    textEl.className = "hud-text muted";
    ensureWaveLoop();
  } else if (update.state === "learned_toast") {
    stopWaveLoop();
    barsWrapEl.hidden = true;
    iconEl.hidden = false;
    iconEl.className = "hud-icon green";
    iconEl.innerHTML = `<svg width="15" height="15" viewBox="0 0 16 16" fill="none" aria-hidden="true"><circle cx="8" cy="8" r="6.8" stroke="currentColor" stroke-width="1.5"/><path d="M5.2 8.2L7.1 10.1L11 6.2" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round"/></svg>`;
    textEl.textContent = update.toast_message || TEXT_LEARNED;
    textEl.className = "hud-text";
  } else if (update.state === "error") {
    stopWaveLoop();
    barsWrapEl.hidden = true;
    iconEl.hidden = false;
    iconEl.className = "hud-icon red";
    iconEl.innerHTML = `<svg width="15" height="15" viewBox="0 0 16 16" fill="none" aria-hidden="true"><circle cx="8" cy="8" r="6.8" stroke="currentColor" stroke-width="1.5"/><path d="M8 4.8V8.5M8 11.1H8.01" stroke="currentColor" stroke-width="1.5" stroke-linecap="round"/></svg>`;
    textEl.textContent = update.toast_message || "Error";
    textEl.className = "hud-text";
  } else {
    stopWaveLoop();
  }
}

async function bootstrapHud(): Promise<void> {
  mountHud();
  if (isTauri()) {
    await listen<RawPipelineUpdate>("pipeline-update", (e) => {
      applyUpdate(normalizeHudUpdate(e.payload));
    });
    return;
  }

  // Preview demo only when opened outside Tauri in a browser
  const mode = new URLSearchParams(window.location.search).get("demo") || "recording";
  if (mode === "learned") {
    applyUpdate({
      state: "learned_toast",
      audio_level: 0,
      partial_text: "",
      toast_message: "Learned: 酷伯内提斯 → Kubernetes",
    });
  } else if (mode === "refining") {
    applyUpdate({
      state: "refining",
      audio_level: 0.25,
      partial_text: "我们把 Kubernetes 部署脚本整理一下",
      toast_message: "",
    });
  } else {
    applyUpdate({
      state: "recording",
      audio_level: 0.65,
      partial_text: "我们把 Kubernetes 部署脚本整理一下",
      toast_message: "",
    });
  }
}

void bootstrapHud();
