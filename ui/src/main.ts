import "./styles.css";
import {
  detectInitialLocale,
  formatEndReason,
  formatMatchKind,
  persistLocale,
  QWEN3_ASR_LANGUAGES,
  t,
  type I18nKey,
} from "./i18n";
import {
  addManualRule,
  completeSetup,
  deletePair,
  getEvolutionData,
  getStatus,
  isTauriRuntime,
  listenDownloadProgress,
  listenNavigate,
  openPermissionSettings,
  saveConfig,
  setPairMode,
  startModelDownload,
  toggleEnabled,
  unloadModelsNow,
} from "./ipc";
import {
  formatBytes,
  formatHardwareSummary,
  normalizeHotkeyKind,
  normalizeWorkerState,
  serializeHotkey,
  type AppStatus,
  type AppView,
  type DownloadProgressEvent,
  type EditablePairMode,
  type EvolutionData,
  type HardwareTier,
  type HotkeyKind,
  type PermissionKind,
  type UiLocale,
} from "./types";

interface AppState {
  locale: UiLocale;
  view: AppView;
  status: AppStatus | null;
  evolution: EvolutionData | null;
  selectedTier: HardwareTier;
  downloading: boolean;
  downloads: Record<string, DownloadProgressEvent>;
  pairFilter: "all" | "active" | "candidate" | "disabled";
  pairSearch: string;
  activityTab: "utterances" | "audit";
  toastText: string;
  errorText: string;
}

const state: AppState = {
  locale: detectInitialLocale(),
  view: "setup",
  status: null,
  evolution: null,
  selectedTier: "full",
  downloading: false,
  downloads: {},
  pairFilter: "all",
  pairSearch: "",
  activityTab: "utterances",
  toastText: "",
  errorText: "",
};

let toastTimer: number | null = null;
let diagTimer: number | null = null;

function esc(str: string | number | null | undefined): string {
  return String(str ?? "")
    .replace(/&/g, "&amp;")
    .replace(/</g, "&lt;")
    .replace(/>/g, "&gt;")
    .replace(/"/g, "&quot;")
    .replace(/'/g, "&#39;");
}

function tr(key: I18nKey): string {
  return t(state.locale, key);
}

function showToast(msg: string): void {
  state.toastText = msg;
  const el = document.querySelector<HTMLElement>("#wk-toast");
  if (el) {
    el.textContent = msg;
    el.classList.add("visible");
  }
  if (toastTimer !== null) window.clearTimeout(toastTimer);
  toastTimer = window.setTimeout(() => {
    state.toastText = "";
    const target = document.querySelector<HTMLElement>("#wk-toast");
    if (target) target.classList.remove("visible");
  }, 2200);
}

function formatTime(epochMs: number): string {
  if (!epochMs) return "";
  try {
    return new Date(epochMs).toLocaleTimeString(state.locale === "zh" ? "zh-CN" : "en-US", {
      hour: "2-digit",
      minute: "2-digit",
      second: "2-digit",
    });
  } catch {
    return "";
  }
}

function parseRouteView(): AppView | null {
  const hash = window.location.hash.replace(/^#\/?/, "").toLowerCase();
  const query = new URLSearchParams(window.location.search).get("view")?.toLowerCase() || "";
  const candidate = hash || query;
  if (candidate === "setup" || candidate === "lexicon" || candidate === "settings") {
    return candidate;
  }
  return null;
}

function modelsForSelectedTier(status: AppStatus): AppStatus["models"] {
  const asrModels = status.models.filter((m) => m.role.toLowerCase() === "asr");
  const refinerModels = status.models.filter((m) => m.role.toLowerCase() === "refiner");
  if (state.selectedTier === "lite") {
    const liteAsr = asrModels.find((m) => m.id.includes("0.6b")) ?? asrModels[0];
    return liteAsr ? [liteAsr] : status.models.slice(0, 1);
  }
  const fullAsr = asrModels.find((m) => m.id.includes("1.7b")) ?? asrModels[0];
  return [...(fullAsr ? [fullAsr] : []), ...refinerModels];
}

function allRequiredModelsInstalled(status: AppStatus): boolean {
  const list = modelsForSelectedTier(status);
  return list.length > 0 && list.every((m) => m.installed);
}

async function refreshAll(initial = false): Promise<void> {
  try {
    const status = await getStatus();
    state.status = status;
    if (initial) {
      state.selectedTier =
        status.recommended_tier === "auto" ? "full" : status.recommended_tier;
      const requested = parseRouteView();
      if (!status.setup_completed) {
        state.view = "setup";
      } else {
        state.view = requested ?? "lexicon";
      }
    }
    if (state.view === "lexicon" || state.evolution === null) {
      state.evolution = await getEvolutionData();
    }
    state.errorText = "";
  } catch (err) {
    state.errorText = err instanceof Error ? err.message : String(err);
  }
  render();
}

async function refreshDiagnosticsOnly(): Promise<void> {
  if (document.hidden || state.view !== "settings" || !state.status) return;
  try {
    state.status = await getStatus();
    render();
  } catch {
    // Keep existing UI state on transient poll error
  }
}

function renderHeader(): string {
  const status = state.status;
  const enabled = status ? (status.enabled ?? true) : true;
  const preview = !isTauriRuntime();

  return `
    <header class="topbar">
      <div class="brand">
        <img class="brand-icon" src="/wrenkey-icon.png" alt="WrenKey" width="24" height="24" />
        <span class="brand-name">${esc(tr("brand"))}</span>
        ${preview ? `<span class="status-pill status-neutral">${esc(tr("previewMode"))}</span>` : ""}
      </div>
      <div class="topbar-controls">
        ${
          status?.setup_completed
            ? `
          <nav class="segmented" aria-label="Main navigation">
            <button type="button" class="seg-btn ${state.view === "lexicon" ? "active" : ""}" data-nav="lexicon">${esc(tr("navLexicon"))}</button>
            <button type="button" class="seg-btn ${state.view === "settings" ? "active" : ""}" data-nav="settings">${esc(tr("navSettings"))}</button>
          </nav>
          <label class="switch-wrap">
            <button type="button" class="switch" role="switch" aria-checked="${enabled}" data-action="toggle-enabled" aria-label="${esc(tr("dictationOn"))}"></button>
            <span>${esc(enabled ? tr("dictationOn") : tr("dictationPaused"))}</span>
          </label>
        `
            : ""
        }
        <div class="segmented" aria-label="Language">
          <button type="button" class="seg-btn ${state.locale === "en" ? "active" : ""}" data-locale="en">EN</button>
          <button type="button" class="seg-btn ${state.locale === "zh" ? "active" : ""}" data-locale="zh">中文</button>
        </div>
      </div>
    </header>
  `;
}

function renderSetupView(status: AppStatus): string {
  const hwLine = formatHardwareSummary(status.hardware_profile);
  const models = modelsForSelectedTier(status);
  const ready = allRequiredModelsInstalled(status);
  const isMac = status.platform.toLowerCase() === "macos";

  const tierButtons: Array<{ id: HardwareTier; label: string }> = [
    { id: "full", label: "Full" },
    { id: "balanced", label: "Balanced" },
    { id: "lite", label: "Lite" },
  ];

  const modelsHtml = models
    .map((m) => {
      const prog = state.downloads[m.id];
      const phase = (prog?.status || prog?.phase || "").toLowerCase();
      const total = prog?.total_bytes || m.size_bytes || 1;
      const doneBytes = m.installed ? total : prog?.downloaded_bytes || 0;
      const pct = m.installed
        ? 100
        : prog?.percent !== undefined
          ? Math.min(100, Math.max(0, prog.percent))
          : Math.min(100, Math.round((doneBytes / total) * 100));

      let badge = `<span class="status-pill status-neutral">${esc(tr("setupNotInstalled"))}</span>`;
      if (m.installed || phase === "completed") {
        badge = `<span class="status-pill status-green">${esc(tr("setupInstalled"))}</span>`;
      } else if (phase === "failed") {
        badge = `<span class="status-pill status-red">${esc(tr("setupFailed"))}</span>`;
      } else if (phase === "verifying") {
        badge = `<span class="status-pill status-amber">${esc(tr("setupVerifying"))}</span>`;
      } else if (phase === "downloading") {
        badge = `<span class="status-pill status-amber tabular">${esc(tr("setupDownloading"))} ${pct}%</span>`;
      }

      const roleLabel =
        m.role.toLowerCase() === "asr"
          ? state.locale === "zh"
            ? "语音识别 · 30 种语言"
            : "Speech Recognition · 30 languages"
          : state.locale === "zh"
            ? "口语整理模型"
            : "Spoken Text Refiner";

      const showBar = state.downloading || pct > 0;
      const fillCls =
        m.installed || phase === "completed"
          ? "done"
          : phase === "failed"
            ? "error"
            : "";

      return `
        <div class="model-row">
          <div class="model-top">
            <div class="row-info">
              <div class="row-title">${esc(m.name)}</div>
              <div class="row-desc">${esc(roleLabel)}</div>
            </div>
            <div class="model-meta">
              <span class="tabular">${esc(formatBytes(m.size_bytes))}</span>
              ${badge}
            </div>
          </div>
          ${
            showBar
              ? `
            <div class="progress-track">
              <div class="progress-fill ${fillCls}" style="width: ${pct}%"></div>
            </div>
          `
              : ""
          }
          ${prog?.error ? `<div class="row-desc" style="color: var(--red)">${esc(prog.error)}</div>` : ""}
        </div>
      `;
    })
    .join("");

  const permHtml = isMac
    ? `
      <div class="row">
        <div class="row-info">
          <div class="row-title">${esc(tr("setupPermMic"))}</div>
          <div class="row-desc">${esc(tr("setupPermMicDesc"))}</div>
        </div>
        ${
          status.permissions.microphone
            ? `<span class="status-pill status-green">${esc(tr("setupPermGranted"))}</span>`
            : `<button type="button" class="btn" data-perm="microphone">${esc(tr("setupPermOpen"))}</button>`
        }
      </div>
      <div class="row">
        <div class="row-info">
          <div class="row-title">${esc(tr("setupPermAx"))}</div>
          <div class="row-desc">${esc(tr("setupPermAxDesc"))}</div>
        </div>
        ${
          status.permissions.accessibility
            ? `<span class="status-pill status-green">${esc(tr("setupPermGranted"))}</span>`
            : `<button type="button" class="btn" data-perm="accessibility">${esc(tr("setupPermOpen"))}</button>`
        }
      </div>
      <div class="row">
        <div class="row-info">
          <div class="row-title">${esc(tr("setupPermInput"))}</div>
          <div class="row-desc">${esc(tr("setupPermInputDesc"))}</div>
        </div>
        ${
          status.permissions.input_monitoring
            ? `<span class="status-pill status-green">${esc(tr("setupPermGranted"))}</span>`
            : `<button type="button" class="btn" data-perm="input_monitoring">${esc(tr("setupPermOpen"))}</button>`
        }
      </div>
      ${
        !status.permissions.fn_usage_optimal
          ? `<p class="hint-banner">${esc(tr("setupFnHint"))}</p>`
          : ""
      }
    `
    : `
      <div class="win-ready-row">
        <svg width="16" height="16" viewBox="0 0 16 16" fill="none" aria-hidden="true">
          <circle cx="8" cy="8" r="7" stroke="currentColor" stroke-width="1.5"/>
          <path d="M5 8.2L7 10.2L11.2 6" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round"/>
        </svg>
        <span>${esc(tr("setupWinReady"))}</span>
      </div>
    `;

  const ctaLabel = state.downloading
    ? tr("setupCtaDownloading")
    : ready
      ? tr("setupCtaFinish")
      : tr("setupCtaDownload");

  return `
    <main class="page setup-page">
      <section class="setup-hero">
        <img class="setup-hero-icon" src="/wrenkey-icon.png" alt="WrenKey" width="60" height="60" />
        <div>
          <h1 style="margin:0;font-size:20px;font-weight:650;letter-spacing:-0.02em;">${esc(tr("setupTitle"))}</h1>
          <div class="setup-hw-line tabular">${esc(hwLine)} · ${esc(tr("setupRecommended"))}: ${esc(status.recommended_tier.toUpperCase())}</div>
        </div>
      </section>

      <section class="panel">
        <div class="panel-header">
          <h2 class="panel-title">${esc(tr("setupModelsTitle"))}</h2>
          <div class="segmented" aria-label="${esc(tr("setupTierLabel"))}">
            ${tierButtons
              .map(
                (tb) => `
              <button type="button" class="seg-btn ${state.selectedTier === tb.id ? "active" : ""}" data-setup-tier="${tb.id}" ${state.downloading ? "disabled" : ""}>${esc(tb.label)}</button>
            `,
              )
              .join("")}
          </div>
        </div>
        ${modelsHtml}
      </section>

      <section class="panel">
        <div class="panel-header">
          <h2 class="panel-title">${esc(tr("setupPermissionsTitle"))}</h2>
        </div>
        ${permHtml}
      </section>

      <div class="setup-footer">
        <button type="button" class="btn btn-primary btn-full" data-action="setup-cta" ${state.downloading ? "disabled" : ""}>
          ${esc(ctaLabel)}
        </button>
        <div class="setup-note">${esc(tr("setupOfflineNote"))}</div>
      </div>
    </main>
  `;
}

function renderModePill(mode: string): string {
  const m = mode.toLowerCase();
  if (m === "deterministic") {
    return `<span class="status-pill status-green">${esc(tr("modeDeterministic"))}</span>`;
  }
  if (m === "llm_hint") {
    return `<span class="status-pill status-amber">${esc(tr("modeLlmHint"))}</span>`;
  }
  if (m === "candidate") {
    return `<span class="status-pill status-amber">${esc(tr("modeCandidate"))}</span>`;
  }
  return `<span class="status-pill status-neutral">${esc(tr("modeDisabled"))}</span>`;
}

function renderLexiconView(evo: EvolutionData): string {
  const q = state.pairSearch.trim().toLowerCase();
  const filteredPairs = evo.pairs.filter((p) => {
    const mode = p.apply_mode.toLowerCase();
    if (state.pairFilter === "active" && mode !== "deterministic" && mode !== "llm_hint") {
      return false;
    }
    if (state.pairFilter === "candidate" && mode !== "candidate") return false;
    if (state.pairFilter === "disabled" && mode !== "disabled") return false;
    if (
      q &&
      !p.wrong_surface.toLowerCase().includes(q) &&
      !p.correct_surface.toLowerCase().includes(q)
    ) {
      return false;
    }
    return true;
  });

  const pairsRows =
    filteredPairs.length === 0
      ? `<tr><td colspan="5" class="empty-state">${esc(tr("emptyPairs"))}</td></tr>`
      : filteredPairs
          .map((p) => {
            const mode = p.apply_mode.toLowerCase();
            return `
              <tr>
                <td>
                  <span class="pair-wrong">${esc(p.wrong_surface)}</span>
                  <span class="pair-arrow">→</span>
                  <span class="pair-right">${esc(p.correct_surface)}</span>
                </td>
                <td class="tabular" style="color: var(--text-secondary); font-size: var(--fs-sm);">
                  ${esc(formatMatchKind(state.locale, p.match_kind))} · ${p.phonetic_score.toFixed(2)}
                </td>
                <td>${renderModePill(p.apply_mode)}</td>
                <td class="tabular" style="font-size: var(--fs-sm); color: var(--text-secondary);">
                  ${p.applied_count} / ${p.revert_count}
                </td>
                <td>
                  <div class="actions-cell">
                    ${
                      mode !== "deterministic"
                        ? `<button type="button" class="btn btn-xs" data-pair-mode="deterministic" data-pair-id="${p.id}">${esc(tr("actPin"))}</button>`
                        : ""
                    }
                    ${
                      mode !== "llm_hint"
                        ? `<button type="button" class="btn btn-xs" data-pair-mode="llm_hint" data-pair-id="${p.id}">${esc(tr("actHint"))}</button>`
                        : ""
                    }
                    ${
                      mode !== "disabled"
                        ? `<button type="button" class="btn btn-xs" data-pair-mode="disabled" data-pair-id="${p.id}">${esc(tr("actDisable"))}</button>`
                        : ""
                    }
                    <button type="button" class="btn btn-xs btn-danger" data-pair-delete="${p.id}">${esc(tr("actDelete"))}</button>
                  </div>
                </td>
              </tr>
            `;
          })
          .join("");

  const activityBody =
    state.activityTab === "utterances"
      ? evo.utterances.length === 0
        ? `<div class="empty-state">${esc(tr("emptyUtterances"))}</div>`
        : evo.utterances
            .slice(0, 20)
            .map(
              (u) => `
            <div class="activity-item">
              <div class="activity-meta tabular">
                <span>${esc(u.app_bundle_id || "-")} · ${esc(formatTime(u.created_at_ms))}</span>
                <span>ASR ${u.asr_latency_ms}ms · LLM ${u.llm_latency_ms}ms${u.applied_rule_ids.length ? ` · ${u.applied_rule_ids.length} ${esc(tr("rulesApplied"))}` : ""}</span>
              </div>
              <div class="activity-text">${esc(u.inserted_text)}</div>
              ${
                u.raw_asr_text && u.raw_asr_text !== u.inserted_text
                  ? `<div class="activity-raw">${esc(u.raw_asr_text)}</div>`
                  : ""
              }
            </div>
          `,
            )
            .join("")
      : evo.edit_events.length === 0
        ? `<div class="empty-state">${esc(tr("emptyAudit"))}</div>`
        : evo.edit_events
            .slice(0, 20)
            .map((ev) => {
              const dec = ev.decision.toLowerCase();
              const pill =
                dec === "learned"
                  ? `<span class="status-pill status-green">${esc(tr("decisionLearned"))}</span>`
                  : dec === "reverted"
                    ? `<span class="status-pill status-amber">${esc(tr("decisionReverted"))}</span>`
                    : `<span class="status-pill status-neutral">${esc(tr("decisionRejected"))}${ev.reject_reason ? ` (${esc(ev.reject_reason)})` : ""}</span>`;
              return `
                <div class="activity-item">
                  <div class="activity-meta tabular">
                    <span>${esc(formatEndReason(state.locale, ev.end_reason))} · LCS ${Math.round(ev.lcs_ratio * 100)}% · ${esc(formatTime(ev.observed_at_ms))}</span>
                    ${pill}
                  </div>
                  <div class="activity-text">${esc(ev.observed_span || "-")}</div>
                </div>
              `;
            })
            .join("");

  return `
    <main class="page">
      <div class="page-head">
        <h1>${esc(tr("lexiconTitle"))}</h1>
        <p>${esc(tr("lexiconSub"))}</p>
      </div>

      <div class="toolbar">
        <div class="segmented" aria-label="Filter pairs">
          <button type="button" class="seg-btn ${state.pairFilter === "all" ? "active" : ""}" data-pair-filter="all">${esc(tr("filterAll"))}</button>
          <button type="button" class="seg-btn ${state.pairFilter === "active" ? "active" : ""}" data-pair-filter="active">${esc(tr("filterActive"))}</button>
          <button type="button" class="seg-btn ${state.pairFilter === "candidate" ? "active" : ""}" data-pair-filter="candidate">${esc(tr("filterCandidate"))}</button>
          <button type="button" class="seg-btn ${state.pairFilter === "disabled" ? "active" : ""}" data-pair-filter="disabled">${esc(tr("filterDisabled"))}</button>
        </div>
        <input id="pair-search" class="input search-input" type="search" placeholder="${esc(tr("searchPlaceholder"))}" value="${esc(state.pairSearch)}" />
      </div>

      <section class="panel">
        <form id="add-rule-form" class="add-rule-form">
          <input id="add-wrong" class="input" type="text" required placeholder="${esc(tr("addWrongPlaceholder"))}" />
          <span class="add-arrow">→</span>
          <input id="add-correct" class="input" type="text" required placeholder="${esc(tr("addCorrectPlaceholder"))}" />
          <label class="check-label">
            <input id="add-pinned" type="checkbox" checked />
            <span>${esc(tr("addPinnedLabel"))}</span>
          </label>
          <button type="submit" class="btn">${esc(tr("addRuleBtn"))}</button>
        </form>
        <div class="table-wrap">
          <table class="data-table">
            <thead>
              <tr>
                <th>${esc(tr("colCorrection"))}</th>
                <th>${esc(tr("colMatch"))}</th>
                <th>${esc(tr("colMode"))}</th>
                <th>${esc(tr("colStats"))}</th>
                <th>${esc(tr("colActions"))}</th>
              </tr>
            </thead>
            <tbody>${pairsRows}</tbody>
          </table>
        </div>
      </section>

      <section class="panel section-spacer">
        <div class="panel-header">
          <h2 class="panel-title">${esc(tr("activityTitle"))}</h2>
          <div class="segmented">
            <button type="button" class="seg-btn ${state.activityTab === "utterances" ? "active" : ""}" data-activity-tab="utterances">${esc(tr("tabUtterances"))}</button>
            <button type="button" class="seg-btn ${state.activityTab === "audit" ? "active" : ""}" data-activity-tab="audit">${esc(tr("tabAudit"))}</button>
          </div>
        </div>
        ${activityBody}
      </section>
    </main>
  `;
}

function renderWorkerStateBadge(rawState: string): string {
  const s = rawState.toLowerCase();
  if (s === "ready") return `<span class="status-pill status-green">${esc(tr("stateReady"))}</span>`;
  if (s === "starting") return `<span class="status-pill status-amber">${esc(tr("stateStarting"))}</span>`;
  if (s === "error") return `<span class="status-pill status-red">${esc(tr("stateError"))}</span>`;
  return `<span class="status-pill status-neutral">${esc(tr("stateUnloaded"))}</span>`;
}

function renderSettingsView(status: AppStatus): string {
  const cfg = status.config;
  const diag = status.diagnostics;
  const isMac = status.platform.toLowerCase() === "macos";
  const currentHotkey = normalizeHotkeyKind(cfg.hotkey);

  const hotkeyOptions: Array<{ value: HotkeyKind; label: string }> = isMac
    ? [
        { value: "fn", label: "Fn (Globe) · Recommended" },
        { value: "right_alt", label: "Right Option (⌥)" },
        { value: "right_command", label: "Right Command (⌘)" },
        { value: "caps_lock", label: "Caps Lock" },
        { value: "f13", label: "F13" },
      ]
    : [
        { value: "right_alt", label: "Right Alt · Recommended" },
        { value: "right_ctrl", label: "Right Ctrl" },
        { value: "caps_lock", label: "Caps Lock" },
        { value: "f13", label: "F13" },
      ];

  const langValue = cfg.language === "auto" ? "auto" : cfg.language || cfg.primary_language || "auto";
  const langOptions = QWEN3_ASR_LANGUAGES.map((l) => {
    const label =
      l.code === "auto"
        ? state.locale === "zh"
          ? l.zh
          : l.en
        : `${state.locale === "zh" ? l.zh : l.en} (${l.native})`;
    return `<option value="${esc(l.code)}" ${langValue === l.code ? "selected" : ""}>${esc(label)}</option>`;
  }).join("");

  const asrState = normalizeWorkerState(diag.asr_state);
  const llmState = normalizeWorkerState(diag.llm_state);

  return `
    <main class="page">
      <div class="page-head">
        <h1>${esc(tr("settingsTitle"))}</h1>
        <p>${esc(tr("settingsSub"))}</p>
      </div>

      <section class="panel">
        <div class="panel-header"><h2 class="panel-title">${esc(tr("secInput"))}</h2></div>
        <div class="row">
          <div class="row-info">
            <div class="row-title">${esc(tr("lblHotkey"))}</div>
            <div class="row-desc">${esc(tr("lblHotkeyDesc"))}</div>
          </div>
          <select id="cfg-hotkey" class="select">
            ${hotkeyOptions
              .map(
                (o) =>
                  `<option value="${o.value}" ${currentHotkey === o.value ? "selected" : ""}>${esc(o.label)}</option>`,
              )
              .join("")}
          </select>
        </div>
      </section>

      <section class="panel">
        <div class="panel-header"><h2 class="panel-title">${esc(tr("secLanguage"))}</h2></div>
        <div class="row">
          <div class="row-info">
            <div class="row-title">${esc(tr("lblLanguage"))}</div>
            <div class="row-desc">${esc(tr("lblLanguageDesc"))}</div>
          </div>
          <select id="cfg-language" class="select">${langOptions}</select>
        </div>
        <div class="row">
          <div class="row-info">
            <div class="row-title">${esc(tr("lblCodeSwitch"))}</div>
            <div class="row-desc">${esc(tr("lblCodeSwitchDesc"))}</div>
          </div>
          <button type="button" class="switch" role="switch" aria-checked="${cfg.code_switch_lock}" data-cfg-toggle="code_switch_lock" aria-label="${esc(tr("lblCodeSwitch"))}"></button>
        </div>
      </section>

      <section class="panel">
        <div class="panel-header">
          <h2 class="panel-title">${esc(tr("secCompute"))}</h2>
          <span class="tabular" style="font-size: var(--fs-sm); color: var(--text-muted);">${esc(formatHardwareSummary(status.hardware_profile))}</span>
        </div>
        <div class="row">
          <div class="row-info">
            <div class="row-title">${esc(tr("lblTier"))}</div>
            <div class="row-desc">${esc(tr("lblTierDesc"))}</div>
          </div>
          <select id="cfg-tier" class="select">
            <option value="auto" ${cfg.hardware_tier === "auto" ? "selected" : ""}>${esc(tr("tierAuto"))}</option>
            <option value="full" ${cfg.hardware_tier === "full" ? "selected" : ""}>${esc(tr("tierFull"))}</option>
            <option value="balanced" ${cfg.hardware_tier === "balanced" ? "selected" : ""}>${esc(tr("tierBalanced"))}</option>
            <option value="lite" ${cfg.hardware_tier === "lite" ? "selected" : ""}>${esc(tr("tierLite"))}</option>
          </select>
        </div>
        <div class="row">
          <div class="row-info">
            <div class="row-title">${esc(tr("lblRefiner"))}</div>
            <div class="row-desc">${esc(tr("lblRefinerDesc"))}</div>
          </div>
          <button type="button" class="switch" role="switch" aria-checked="${cfg.enable_llm_refiner}" data-cfg-toggle="enable_llm_refiner" aria-label="${esc(tr("lblRefiner"))}"></button>
        </div>
        <div class="row">
          <div class="row-info">
            <div class="row-title">${esc(tr("lblAsrUnload"))}</div>
            <div class="row-desc">${esc(tr("lblAsrUnloadDesc"))}</div>
          </div>
          <input id="cfg-asr-idle" class="input input-num tabular" type="number" min="5" max="3600" value="${cfg.asr_idle_unload_secs}" />
        </div>
        <div class="row">
          <div class="row-info">
            <div class="row-title">${esc(tr("lblLlmUnload"))}</div>
            <div class="row-desc">${esc(tr("lblLlmUnloadDesc"))}</div>
          </div>
          <input id="cfg-llm-idle" class="input input-num tabular" type="number" min="5" max="3600" value="${cfg.llm_idle_unload_secs}" />
        </div>
      </section>

      <section class="panel">
        <div class="panel-header">
          <h2 class="panel-title">${esc(tr("secMemory"))}</h2>
          <div style="display:flex;gap:8px;">
            <button type="button" class="btn btn-xs" data-nav="setup">${esc(tr("btnManageModels"))}</button>
            <button type="button" class="btn btn-xs" data-action="unload-models">${esc(tr("btnUnloadNow"))}</button>
          </div>
        </div>
        <div class="mem-grid">
          <div class="mem-cell">
            <div class="mem-label">${esc(tr("memHost"))}</div>
            <div class="mem-value tabular">${diag.host_memory_mb.toFixed(1)} MB</div>
            <div class="mem-state"><span class="status-pill status-green">${esc(tr("dictationOn"))}</span></div>
          </div>
          <div class="mem-cell">
            <div class="mem-label">${esc(tr("memAsr"))}</div>
            <div class="mem-value tabular">${diag.asr_memory_mb.toFixed(1)} MB</div>
            <div class="mem-state">${renderWorkerStateBadge(asrState)}</div>
          </div>
          <div class="mem-cell">
            <div class="mem-label">${esc(tr("memLlm"))}</div>
            <div class="mem-value tabular">${diag.llm_memory_mb.toFixed(1)} MB</div>
            <div class="mem-state">${renderWorkerStateBadge(llmState)}</div>
          </div>
        </div>
      </section>

      <div class="privacy-strip">
        <div class="privacy-main">
          <svg width="16" height="16" viewBox="0 0 16 16" fill="none" aria-hidden="true">
            <path d="M8 1.5L13.5 3.6V7.7C13.5 11.1 11.2 13.7 8 14.7C4.8 13.7 2.5 11.1 2.5 7.7V3.6L8 1.5Z" stroke="currentColor" stroke-width="1.4" stroke-linejoin="round"/>
            <path d="M5.7 8.1L7.3 9.7L10.5 6.4" stroke="currentColor" stroke-width="1.4" stroke-linecap="round" stroke-linejoin="round"/>
          </svg>
          <span>${esc(tr("privacyBadge"))}</span>
        </div>
        <div class="privacy-counts tabular">
          ${diag.active_rules_count} / ${diag.utterances_count} (${esc(tr("privacyStats"))})
        </div>
      </div>
    </main>
  `;
}

function render(): void {
  const root = document.querySelector<HTMLElement>("#app");
  if (!root) return;

  const activeEl = document.activeElement;
  const preserveSearchFocus = activeEl instanceof HTMLInputElement && activeEl.id === "pair-search";
  const selectionStart = preserveSearchFocus ? activeEl.selectionStart : null;

  let bodyHtml = "";
  if (!state.status) {
    bodyHtml = `<main class="page"><div class="empty-state">${esc(state.errorText || "Loading…")}</div></main>`;
  } else if (state.view === "setup") {
    bodyHtml = renderSetupView(state.status);
  } else if (state.view === "lexicon") {
    bodyHtml = renderLexiconView(
      state.evolution ?? { rules: [], pairs: [], utterances: [], edit_events: [] },
    );
  } else {
    bodyHtml = renderSettingsView(state.status);
  }

  root.innerHTML = `
    ${renderHeader()}
    ${state.errorText ? `<div class="hint-banner" style="color:var(--red);background:var(--red-soft);">${esc(state.errorText)}</div>` : ""}
    ${bodyHtml}
    <div id="wk-toast" class="toast ${state.toastText ? "visible" : ""}">${esc(state.toastText)}</div>
  `;

  bindEvents();

  if (preserveSearchFocus) {
    const input = document.querySelector<HTMLInputElement>("#pair-search");
    if (input) {
      input.focus();
      if (selectionStart !== null) {
        input.setSelectionRange(selectionStart, selectionStart);
      }
    }
  }
}

async function persistUpdatedConfig(patch: Partial<AppStatus["config"]>): Promise<void> {
  if (!state.status) return;
  const next = { ...state.status.config, ...patch };
  state.status = { ...state.status, config: next };
  try {
    await saveConfig(next);
    showToast(tr("savedToast"));
  } catch (err) {
    state.errorText = err instanceof Error ? err.message : String(err);
    render();
  }
}

function bindEvents(): void {
  document.querySelectorAll<HTMLButtonElement>("[data-locale]").forEach((btn) => {
    btn.addEventListener("click", () => {
      const next = btn.dataset.locale === "zh" ? "zh" : "en";
      state.locale = next;
      persistLocale(next);
      document.documentElement.lang = next === "zh" ? "zh-CN" : "en";
      render();
    });
  });

  document.querySelectorAll<HTMLButtonElement>("[data-nav]").forEach((btn) => {
    btn.addEventListener("click", async () => {
      const target = btn.dataset.nav as AppView;
      state.view = target;
      if (target === "lexicon") {
        state.evolution = await getEvolutionData();
      } else if (target === "settings") {
        state.status = await getStatus();
      }
      render();
    });
  });

  document
    .querySelector<HTMLButtonElement>('[data-action="toggle-enabled"]')
    ?.addEventListener("click", async () => {
      if (!state.status) return;
      const next = !(state.status.enabled ?? true);
      state.status = { ...state.status, enabled: next };
      render();
      try {
        await toggleEnabled(next);
      } catch (err) {
        state.errorText = err instanceof Error ? err.message : String(err);
        render();
      }
    });

  // Setup Wizard interactions
  document.querySelectorAll<HTMLButtonElement>("[data-setup-tier]").forEach((btn) => {
    btn.addEventListener("click", () => {
      const tier = btn.dataset.setupTier as HardwareTier;
      state.selectedTier = tier;
      render();
    });
  });

  document.querySelectorAll<HTMLButtonElement>("[data-perm]").forEach((btn) => {
    btn.addEventListener("click", async () => {
      const kind = btn.dataset.perm as PermissionKind;
      await openPermissionSettings(kind);
      if (!isTauriRuntime()) {
        await refreshAll(false);
      }
    });
  });

  document
    .querySelector<HTMLButtonElement>('[data-action="setup-cta"]')
    ?.addEventListener("click", async () => {
      if (!state.status || state.downloading) return;
      if (allRequiredModelsInstalled(state.status)) {
        await completeSetup();
        state.status = await getStatus();
        state.evolution = await getEvolutionData();
        state.view = "lexicon";
        render();
        return;
      }
      state.downloading = true;
      state.errorText = "";
      render();
      try {
        await startModelDownload(state.selectedTier);
        state.status = await getStatus();
        if (allRequiredModelsInstalled(state.status)) {
          await completeSetup();
          state.status = await getStatus();
          state.evolution = await getEvolutionData();
          state.view = "lexicon";
        }
      } catch (err) {
        state.errorText = err instanceof Error ? err.message : String(err);
      } finally {
        state.downloading = false;
        render();
      }
    });

  // Lexicon interactions
  document.querySelectorAll<HTMLButtonElement>("[data-pair-filter]").forEach((btn) => {
    btn.addEventListener("click", () => {
      state.pairFilter = btn.dataset.pairFilter as AppState["pairFilter"];
      render();
    });
  });

  document.querySelector<HTMLInputElement>("#pair-search")?.addEventListener("input", (e) => {
    state.pairSearch = (e.target as HTMLInputElement).value;
    render();
  });

  document.querySelector<HTMLFormElement>("#add-rule-form")?.addEventListener("submit", async (e) => {
    e.preventDefault();
    const wrong = document.querySelector<HTMLInputElement>("#add-wrong")?.value.trim() || "";
    const correct = document.querySelector<HTMLInputElement>("#add-correct")?.value.trim() || "";
    const pinned = document.querySelector<HTMLInputElement>("#add-pinned")?.checked ?? true;
    if (!wrong || !correct || wrong === correct) return;
    try {
      await addManualRule(wrong, correct, pinned);
      state.evolution = await getEvolutionData();
      showToast(tr("savedToast"));
      render();
    } catch (err) {
      state.errorText = err instanceof Error ? err.message : String(err);
      render();
    }
  });

  document.querySelectorAll<HTMLButtonElement>("[data-pair-mode]").forEach((btn) => {
    btn.addEventListener("click", async () => {
      const id = Number(btn.dataset.pairId);
      const mode = btn.dataset.pairMode as EditablePairMode;
      await setPairMode(id, mode);
      state.evolution = await getEvolutionData();
      render();
    });
  });

  document.querySelectorAll<HTMLButtonElement>("[data-pair-delete]").forEach((btn) => {
    btn.addEventListener("click", async () => {
      const id = Number(btn.dataset.pairDelete);
      await deletePair(id);
      state.evolution = await getEvolutionData();
      render();
    });
  });

  document.querySelectorAll<HTMLButtonElement>("[data-activity-tab]").forEach((btn) => {
    btn.addEventListener("click", () => {
      state.activityTab = btn.dataset.activityTab as AppState["activityTab"];
      render();
    });
  });

  // Settings interactions
  document.querySelector<HTMLSelectElement>("#cfg-hotkey")?.addEventListener("change", (e) => {
    const kind = (e.target as HTMLSelectElement).value as HotkeyKind;
    void persistUpdatedConfig({ hotkey: serializeHotkey(kind) });
  });

  document.querySelector<HTMLSelectElement>("#cfg-language")?.addEventListener("change", (e) => {
    const val = (e.target as HTMLSelectElement).value;
    const patch =
      val === "auto"
        ? { language: "auto" }
        : { language: val, primary_language: val };
    void persistUpdatedConfig(patch);
  });

  document.querySelector<HTMLSelectElement>("#cfg-tier")?.addEventListener("change", (e) => {
    const tier = (e.target as HTMLSelectElement).value as HardwareTier;
    const enableRefiner = tier === "lite" ? false : state.status?.config.enable_llm_refiner ?? true;
    void persistUpdatedConfig({ hardware_tier: tier, enable_llm_refiner: enableRefiner }).then(render);
  });

  document.querySelectorAll<HTMLButtonElement>("[data-cfg-toggle]").forEach((btn) => {
    btn.addEventListener("click", () => {
      if (!state.status) return;
      const key = btn.dataset.cfgToggle as "code_switch_lock" | "enable_llm_refiner";
      const nextVal = !state.status.config[key];
      void persistUpdatedConfig({ [key]: nextVal }).then(render);
    });
  });

  document.querySelector<HTMLInputElement>("#cfg-asr-idle")?.addEventListener("change", (e) => {
    const secs = Math.max(5, Number((e.target as HTMLInputElement).value) || 60);
    void persistUpdatedConfig({ asr_idle_unload_secs: secs });
  });

  document.querySelector<HTMLInputElement>("#cfg-llm-idle")?.addEventListener("change", (e) => {
    const secs = Math.max(5, Number((e.target as HTMLInputElement).value) || 90);
    void persistUpdatedConfig({ llm_idle_unload_secs: secs });
  });

  document
    .querySelector<HTMLButtonElement>('[data-action="unload-models"]')
    ?.addEventListener("click", async () => {
      await unloadModelsNow();
      state.status = await getStatus();
      showToast(tr("unloadedToast"));
      render();
    });
}

async function bootstrap(): Promise<void> {
  document.documentElement.lang = state.locale === "zh" ? "zh-CN" : "en";
  await listenDownloadProgress((ev) => {
    state.downloads[ev.model_id] = ev;
    const phase = (ev.status || ev.phase || "").toLowerCase();
    if (phase === "completed" && state.status) {
      const m = state.status.models.find((x) => x.id === ev.model_id);
      if (m) m.installed = true;
    }
    render();
  });

  await listenNavigate((target) => {
    if (target === "setup" || target === "lexicon" || target === "settings") {
      state.view = target;
      void refreshAll(false);
    }
  });

  window.addEventListener("hashchange", () => {
    const next = parseRouteView();
    if (next) {
      state.view = next;
      void refreshAll(false);
    }
  });

  window.addEventListener("focus", () => {
    if (state.view === "setup" || state.view === "settings") {
      void refreshAll(false);
    }
  });

  await refreshAll(true);
  diagTimer = window.setInterval(() => {
    void refreshDiagnosticsOnly();
  }, 4000);
}

window.addEventListener("beforeunload", () => {
  if (diagTimer !== null) window.clearInterval(diagTimer);
});

void bootstrap();
