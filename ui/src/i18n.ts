import type { UiLocale } from "./types";

export interface LanguageOption {
  code: string;
  en: string;
  zh: string;
  native: string;
}

// Qwen3-ASR Auto + all 30 supported languages
export const QWEN3_ASR_LANGUAGES: readonly LanguageOption[] = [
  { code: "auto", en: "Auto-detect", zh: "自动检测", native: "Auto" },
  { code: "zh", en: "Chinese (Mandarin)", zh: "中文（普通话）", native: "中文" },
  { code: "en", en: "English", zh: "英语", native: "English" },
  { code: "yue", en: "Cantonese", zh: "粤语", native: "粵語" },
  { code: "ja", en: "Japanese", zh: "日语", native: "日本語" },
  { code: "ko", en: "Korean", zh: "韩语", native: "한국어" },
  { code: "de", en: "German", zh: "德语", native: "Deutsch" },
  { code: "fr", en: "French", zh: "法语", native: "Français" },
  { code: "es", en: "Spanish", zh: "西班牙语", native: "Español" },
  { code: "pt", en: "Portuguese", zh: "葡萄牙语", native: "Português" },
  { code: "it", en: "Italian", zh: "意大利语", native: "Italiano" },
  { code: "ru", en: "Russian", zh: "俄语", native: "Русский" },
  { code: "ar", en: "Arabic", zh: "阿拉伯语", native: "العربية" },
  { code: "hi", en: "Hindi", zh: "印地语", native: "हिन्दी" },
  { code: "id", en: "Indonesian", zh: "印度尼西亚语", native: "Bahasa Indonesia" },
  { code: "ms", en: "Malay", zh: "马来语", native: "Bahasa Melayu" },
  { code: "th", en: "Thai", zh: "泰语", native: "ไทย" },
  { code: "vi", en: "Vietnamese", zh: "越南语", native: "Tiếng Việt" },
  { code: "tr", en: "Turkish", zh: "土耳其语", native: "Türkçe" },
  { code: "nl", en: "Dutch", zh: "荷兰语", native: "Nederlands" },
  { code: "sv", en: "Swedish", zh: "瑞典语", native: "Svenska" },
  { code: "da", en: "Danish", zh: "丹麦语", native: "Dansk" },
  { code: "fi", en: "Finnish", zh: "芬兰语", native: "Suomi" },
  { code: "pl", en: "Polish", zh: "波兰语", native: "Polski" },
  { code: "cs", en: "Czech", zh: "捷克语", native: "Čeština" },
  { code: "fil", en: "Filipino", zh: "菲律宾语", native: "Filipino" },
  { code: "fa", en: "Persian", zh: "波斯语", native: "فارسی" },
  { code: "el", en: "Greek", zh: "希腊语", native: "Ελληνικά" },
  { code: "ro", en: "Romanian", zh: "罗马尼亚语", native: "Română" },
  { code: "hu", en: "Hungarian", zh: "匈牙利语", native: "Magyar" },
  { code: "mk", en: "Macedonian", zh: "马其顿语", native: "Македонски" },
] as const;

const LOCALE_KEY = "wrenkey.ui.locale";

export function detectInitialLocale(): UiLocale {
  try {
    const saved = localStorage.getItem(LOCALE_KEY);
    if (saved === "en" || saved === "zh") return saved;
  } catch {
    // Ignore storage access restrictions
  }
  const nav = (navigator.language || "en").toLowerCase();
  return nav.startsWith("zh") ? "zh" : "en";
}

export function persistLocale(locale: UiLocale): void {
  try {
    localStorage.setItem(LOCALE_KEY, locale);
  } catch {
    // Ignore storage access restrictions
  }
}

const DICT = {
  en: {
    brand: "WrenKey",
    navLexicon: "Lexicon",
    navSettings: "Settings",
    navSetup: "Setup",
    dictationOn: "Active",
    dictationPaused: "Paused",
    previewMode: "Preview",
    setupTitle: "Set up WrenKey",
    setupSub: "Download local models once. Every dictation runs 100% offline afterward.",
    setupTierLabel: "Compute tier",
    setupRecommended: "Recommended",
    setupModelsTitle: "Local models",
    setupInstalled: "Installed",
    setupNotInstalled: "Pending download",
    setupDownloading: "Downloading",
    setupVerifying: "Verifying SHA-256",
    setupFailed: "Failed",
    setupPermissionsTitle: "System permissions",
    setupPermMic: "Microphone",
    setupPermMicDesc: "Captures voice only while push-to-talk is held",
    setupPermAx: "Accessibility",
    setupPermAxDesc: "Inserts text and reads post-edit corrections locally",
    setupPermInput: "Input Monitoring",
    setupPermInputDesc: "Passive listen-only hotkey detection (never blocks input)",
    setupPermGranted: "Granted",
    setupPermOpen: "Open Settings",
    setupFnHint: "Tip: In macOS Keyboard Settings, set \"Press 🌐 key to\" -> \"Do Nothing\" for instant Fn push-to-talk.",
    setupWinReady: "Ready out of the box. Windows requires no extra system permissions.",
    setupCtaDownload: "Download Models & Start",
    setupCtaDownloading: "Downloading Models…",
    setupCtaFinish: "Start Using WrenKey",
    setupOfflineNote: "Zero telemetry. Runtime executes with 0 bytes outbound network.",

    lexiconTitle: "Self-Evolution Lexicon",
    lexiconSub: "Learned automatically whenever you manually fix a misrecognized term.",
    filterAll: "All",
    filterActive: "Active",
    filterCandidate: "Candidate",
    filterDisabled: "Disabled",
    searchPlaceholder: "Filter terms…",
    addWrongPlaceholder: "Misrecognized (e.g. 酷伯内提斯)",
    addCorrectPlaceholder: "Correct term (e.g. Kubernetes)",
    addPinnedLabel: "Pin deterministic",
    addRuleBtn: "Add Rule",
    colCorrection: "Correction",
    colMatch: "Phonetic Match",
    colMode: "Mode",
    colStats: "Hits / Reverts",
    colActions: "Actions",
    modeDeterministic: "Deterministic",
    modeLlmHint: "LLM Hint",
    modeCandidate: "Candidate",
    modeDisabled: "Disabled",
    actPin: "Pin",
    actHint: "Hint",
    actDisable: "Disable",
    actDelete: "Delete",
    emptyPairs: "No learned pairs yet. Dictate normally and fix a word manually to train WrenKey automatically.",
    activityTitle: "Recent Activity",
    tabUtterances: "Utterances",
    tabAudit: "Edit Audit Log",
    emptyUtterances: "No recent utterances recorded yet.",
    emptyAudit: "No edit observation events recorded yet.",
    decisionLearned: "Learned",
    decisionReverted: "Reverted",
    decisionRejected: "Rejected",
    rulesApplied: "rules",

    settingsTitle: "Settings",
    settingsSub: "Push-to-talk trigger, recognition language, and on-demand memory lifecycle.",
    secInput: "Input & Trigger",
    lblHotkey: "Push-to-talk key",
    lblHotkeyDesc: "Hold for 180 ms to stream speech into the focused app",
    secLanguage: "Language & Recognition",
    lblLanguage: "Primary language",
    lblLanguageDesc: "Supports all 30 Qwen3-ASR languages plus auto-detect",
    lblCodeSwitch: "Code-switch lock",
    lblCodeSwitchDesc: "Locks primary language for ZH/EN mixed speech so short English phrases do not trigger translation",
    secCompute: "Models & Unload Lifecycle",
    lblTier: "Hardware tier",
    lblTierDesc: "Auto selects Full (Metal/CUDA/Vulkan >=16 GB), Balanced, or Lite (CPU)",
    tierAuto: "Auto",
    tierFull: "Full (1.7B ASR + 4B Refiner)",
    tierBalanced: "Balanced",
    tierLite: "Lite (0.6B ASR · Rule Refiner)",
    lblRefiner: "Local LLM text refiner",
    lblRefinerDesc: "Removes hesitation fillers, resolves mid-sentence self-corrections, keeps natural tone",
    lblAsrUnload: "ASR idle unload (sec)",
    lblAsrUnloadDesc: "Terminates ASR worker after idle timeout to reclaim 100% RAM",
    lblLlmUnload: "LLM idle unload (sec)",
    lblLlmUnloadDesc: "Terminates llama-server after idle timeout to reclaim 100% GPU/RAM",
    secMemory: "Live Memory & Runtime",
    memHost: "Host Shell",
    memAsr: "ASR Worker",
    memLlm: "LLM Refiner",
    btnUnloadNow: "Unload Models Now",
    btnManageModels: "Model Setup",
    stateUnloaded: "Unloaded",
    stateStarting: "Starting",
    stateReady: "Ready",
    stateError: "Error",
    privacyBadge: "Runtime Network: 0 bytes · 0 TCP ports",
    privacyStats: "active rules · utterances",
    savedToast: "Saved",
    unloadedToast: "Workers unloaded to 0 MB",
    hudListening: "Listening…",
    hudRefining: "Refining…",
  },
  zh: {
    brand: "WrenKey",
    navLexicon: "自进化词库",
    navSettings: "设置",
    navSetup: "模型引导",
    dictationOn: "运行中",
    dictationPaused: "已暂停",
    previewMode: "预览模式",
    setupTitle: "初始化 WrenKey",
    setupSub: "首次下载离线模型后，日常语音识别与自进化全程 100% 离线运行。",
    setupTierLabel: "算力档位",
    setupRecommended: "推荐",
    setupModelsTitle: "本地模型清单",
    setupInstalled: "已就绪",
    setupNotInstalled: "待下载",
    setupDownloading: "下载中",
    setupVerifying: "校验 SHA-256",
    setupFailed: "下载失败",
    setupPermissionsTitle: "系统权限检查",
    setupPermMic: "麦克风",
    setupPermMicDesc: "仅在按住快捷键说话期间临时打开采集，松手即释放",
    setupPermAx: "辅助功能",
    setupPermAxDesc: "用于向焦点输入框写入文本，并监听手动纠正以自学习",
    setupPermInput: "输入监控",
    setupPermInputDesc: "纯被动只读监听快捷键（不拦截、不阻塞任何键鼠输入）",
    setupPermGranted: "已授权",
    setupPermOpen: "前往设置",
    setupFnHint: "提示：在 macOS「键盘」设置中将「按下 🌐 键时」设为「无操作」，按住 Fn 说话最顺手。",
    setupWinReady: "开箱即用。Windows 平台无需额外授予系统权限。",
    setupCtaDownload: "下载模型并开始",
    setupCtaDownloading: "正在下载模型…",
    setupCtaFinish: "完成设置并开始使用",
    setupOfflineNote: "零遥测、零云端上传。完成设置后运行期网络流量严格为 0 字节。",

    lexiconTitle: "自进化词库与活动",
    lexiconSub: "每次手动改对识别错误，WrenKey 会自动提炼纠错规则并用于下一次识别。",
    filterAll: "全部",
    filterActive: "已生效",
    filterCandidate: "候选中",
    filterDisabled: "已停用",
    searchPlaceholder: "搜索词条…",
    addWrongPlaceholder: "误识别词（如：酷伯内提斯）",
    addCorrectPlaceholder: "正确词（如：Kubernetes）",
    addPinnedLabel: "固定为确定性替换",
    addRuleBtn: "添加规则",
    colCorrection: "纠错映射",
    colMatch: "音近匹配",
    colMode: "生效模式",
    colStats: "命中 / 回退",
    colActions: "操作",
    modeDeterministic: "直接替换",
    modeLlmHint: "LLM 提示",
    modeCandidate: "候选观察",
    modeDisabled: "已停用",
    actPin: "固定",
    actHint: "提示",
    actDisable: "停用",
    actDelete: "删除",
    emptyPairs: "暂无学习词条。正常语音输入后若手动修改错字，系统会自动捕捉并学习。",
    activityTitle: "近期记录与审计",
    tabUtterances: "识别历史",
    tabAudit: "编辑审计日志",
    emptyUtterances: "暂无语音识别记录。",
    emptyAudit: "暂无手动编辑审计记录。",
    decisionLearned: "已学习",
    decisionReverted: "已回退",
    decisionRejected: "已过滤",
    rulesApplied: "条规则",

    settingsTitle: "设置",
    settingsSub: "配置按住说话快捷键、识别语种与按需释放内存策略。",
    secInput: "输入与快捷键",
    lblHotkey: "按住说话快捷键",
    lblHotkeyDesc: "按住超过 180 ms 触发流式语音输入，松开自动整理并落盘",
    secLanguage: "语种与识别",
    lblLanguage: "主识别语种",
    lblLanguageDesc: "支持 Qwen3-ASR 全部 30 种语言及自动检测",
    lblCodeSwitch: "中英混说主语锁定",
    lblCodeSwitchDesc: "锁定主语种，防止短英文术语触发 Qwen3-ASR 误翻译",
    secCompute: "模型与空闲卸载",
    lblTier: "硬件性能档位",
    lblTierDesc: "自动模式依据显存与内存选择全量（Metal/CUDA/Vulkan）、均衡或轻量档",
    tierAuto: "自动检测",
    tierFull: "全量（1.7B ASR + 4B 整理）",
    tierBalanced: "均衡模式",
    tierLite: "轻量（0.6B ASR · 纯规则整理）",
    lblRefiner: "本地 LLM 口语整理",
    lblRefinerDesc: "去除「嗯、那个」等犹豫废词、处理中途改口，保留自然语气词",
    lblAsrUnload: "ASR 空闲卸载（秒）",
    lblAsrUnloadDesc: "空闲超时自动退出子进程，100% 归还系统内存",
    lblLlmUnload: "LLM 空闲卸载（秒）",
    lblLlmUnloadDesc: "空闲超时自动退出 llama-server，100% 释放显存与内存",
    secMemory: "实时内存与运行状态",
    memHost: "常驻主进程",
    memAsr: "ASR 语音子进程",
    memLlm: "LLM 整理子进程",
    btnUnloadNow: "立即卸载全部模型",
    btnManageModels: "管理模型",
    stateUnloaded: "已卸载",
    stateStarting: "启动中",
    stateReady: "已加载",
    stateError: "异常",
    privacyBadge: "运行期网络流量：0 字节 · 0 个 TCP 端口",
    privacyStats: "条活跃规则 · 条识别记录",
    savedToast: "已保存",
    unloadedToast: "模型子进程已卸载（0 MB）",
    hudListening: "聆听中…",
    hudRefining: "整理中…",
  },
} as const;

export type I18nKey = keyof (typeof DICT)["en"];

export function t(locale: UiLocale, key: I18nKey): string {
  return DICT[locale][key];
}

export function formatMatchKind(locale: UiLocale, kind: string): string {
  const k = kind.toLowerCase();
  const map: Record<string, [string, string]> = {
    homophone: ["Homophone", "同音"],
    fuzzy_phonetic: ["Fuzzy", "模糊音"],
    cross_script: ["Cross-Script", "跨语种音译"],
    casing_spacing: ["Casing", "大小写/空格"],
    orthographic: ["Spelling", "拼写相近"],
    manual: ["Manual", "手动添加"],
    contextual: ["Contextual", "上下文"],
  };
  const pair = map[k];
  return pair ? pair[locale === "zh" ? 1 : 0] : kind;
}

export function formatEndReason(locale: UiLocale, reason: string): string {
  const r = reason.toLowerCase();
  const map: Record<string, [string, string]> = {
    quiet_after_edit: ["Quiet 2.5s", "静默 2.5s"],
    focus_changed: ["Focus change", "焦点切换"],
    return_pressed: ["Return key", "回车发送"],
    next_hotkey_pressed: ["Next push", "下次按键"],
    timeout: ["Timeout", "超时结算"],
    manual_flush: ["Manual", "手动刷新"],
  };
  const pair = map[r];
  return pair ? pair[locale === "zh" ? 1 : 0] : reason;
}
