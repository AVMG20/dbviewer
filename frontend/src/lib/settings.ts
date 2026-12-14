// User settings (shell). A plain reactive object so pure helpers (renderCell, grids) can read
// it and still re-render when it changes. Loaded and persisted by the ui store (ui:prefs).
import { reactive } from "vue";

export type Density = "compact" | "comfortable";
export type NullStyle = "NULL" | "null" | "∅" | "empty";
export type DateStyle = "iso" | "local";
/** How long Ollama keeps the model loaded after a request ("0" = unload right away). */
export type AIKeepAlive = "0" | "1m" | "5m" | "30m";
export const AI_KEEP_ALIVES: AIKeepAlive[] = ["0", "1m", "5m", "30m"];
/** Agent CLIs that run the AI features. */
export type AIProvider = "claude" | "codex" | "agy";
export const AI_PROVIDERS: { v: AIProvider; l: string; cli: string }[] = [
  { v: "claude", l: "Claude Code", cli: "claude" },
  { v: "codex", l: "Codex", cli: "codex" },
  { v: "agy", l: "Antigravity", cli: "agy" },
];
/** Default model per provider ("" = the CLI's own default). */
export const DEFAULT_AI_MODELS: Record<AIProvider, string> = {
  claude: "sonnet",
  codex: "",
  agy: "gemini-4-hydrogen-medium",
};
/** Default model per provider when tab naming uses its own provider ("" = the CLI's own default). */
export const DEFAULT_NAME_MODELS: Record<AIProvider, string> = {
  claude: "haiku",
  codex: "",
  agy: "gemini-4-hydrogen-medium",
};
export const DEFAULT_OLLAMA_URL = "http://localhost:11434";

const isProvider = (v: unknown): v is AIProvider => v === "claude" || v === "codex" || v === "agy";

export interface Settings {
  /** UI zoom factor (Ctrl+= / Ctrl+- / Ctrl+0). */
  zoom: number;
  /** Grid row height: compact 22px, comfortable 28px. */
  density: Density;
  /** Rows per page for newly opened tables. */
  pageSize: number;
  /** How NULL cells are shown. */
  nullStyle: NullStyle;
  /** Dates as stored (ISO) or in the local format of the OS. */
  dateStyle: DateStyle;
  /** AI features through an agent CLI (write/fix/explain/convert SQL, table filters, tab naming). Off by default. */
  aiEnabled: boolean;
  /** Which agent CLI runs the AI features. */
  aiProvider: AIProvider;
  /** Chosen model per provider ("" = the provider's default). */
  aiModels: Record<AIProvider, string>;
  /** Provider for console tab / saved query naming; "" = same as aiProvider, "off" = no AI naming. */
  nameProvider: AIProvider | "" | "off";
  /** Model for naming with its own provider; "" = that provider's default (e.g. haiku). */
  nameModel: string;
  /** Inline suggestions (ghost text) in the SQL console through local Ollama. Off by default. */
  aiInline: boolean;
  /** Ollama server URL. */
  ollamaUrl: string;
  /** Ollama model for inline suggestions, "" = none chosen. */
  ollamaModel: string;
  ollamaKeepAlive: AIKeepAlive;
}

export const DEFAULT_SETTINGS: Settings = {
  zoom: 1,
  density: "compact",
  pageSize: 500,
  nullStyle: "NULL",
  dateStyle: "iso",
  aiEnabled: false,
  aiProvider: "claude",
  aiModels: { ...DEFAULT_AI_MODELS },
  nameProvider: "",
  nameModel: "",
  aiInline: false,
  ollamaUrl: DEFAULT_OLLAMA_URL,
  ollamaModel: "",
  ollamaKeepAlive: "5m",
};

export const PAGE_SIZES = [100, 250, 500, 1000, 5000];
export const ZOOM_MIN = 0.7;
export const ZOOM_MAX = 1.6;

export const settings = reactive<Settings>({ ...DEFAULT_SETTINGS, aiModels: { ...DEFAULT_AI_MODELS } });

/** A fresh copy of the defaults (nested objects not shared). */
export function defaultSettings(): Settings {
  return { ...DEFAULT_SETTINGS, aiModels: { ...DEFAULT_AI_MODELS } };
}

/** Merges persisted values, ignoring anything invalid. */
export function applySettings(p: Partial<Record<keyof Settings, unknown>> | undefined) {
  if (!p) return;
  if (typeof p.zoom === "number" && p.zoom >= ZOOM_MIN && p.zoom <= ZOOM_MAX) settings.zoom = Math.round(p.zoom * 10) / 10;
  if (p.density === "compact" || p.density === "comfortable") settings.density = p.density;
  if (typeof p.pageSize === "number" && PAGE_SIZES.includes(p.pageSize)) settings.pageSize = p.pageSize;
  if (p.nullStyle === "NULL" || p.nullStyle === "null" || p.nullStyle === "∅" || p.nullStyle === "empty") settings.nullStyle = p.nullStyle;
  if (p.dateStyle === "iso" || p.dateStyle === "local") settings.dateStyle = p.dateStyle;

  const legacy = p as Record<string, unknown>;
  const str = (v: unknown, max = 200): string | undefined => (typeof v === "string" && v.length <= max ? v.trim() : undefined);
  // Very old prefs: Ollama was the only provider (aiUrl / aiKeepAlive, aiModel = Ollama model).
  const legacyOllamaOnly = legacy.ollamaEnabled === undefined && legacy.ollamaUrl === undefined && (legacy.aiUrl !== undefined || legacy.aiKeepAlive !== undefined);
  if (legacyOllamaOnly) {
    const url = str(legacy.aiUrl, 500);
    if (url) settings.ollamaUrl = url;
    const m = str(legacy.aiModel);
    if (m !== undefined) settings.ollamaModel = m;
    if (typeof legacy.aiKeepAlive === "string" && (AI_KEEP_ALIVES as string[]).includes(legacy.aiKeepAlive)) settings.ollamaKeepAlive = legacy.aiKeepAlive as AIKeepAlive;
    settings.aiInline = legacy.aiEnabled === true && legacy.aiInline === true;
    return;
  }
  if (typeof p.aiEnabled === "boolean") settings.aiEnabled = p.aiEnabled;
  if (isProvider(p.aiProvider)) settings.aiProvider = p.aiProvider;
  // prefs from before providers (Antigravity only, aiModel was always saved): stay on agy
  // when it was switched on or a model was picked, else take the new default
  else if (str(legacy.aiModel) && (legacy.aiEnabled === true || str(legacy.aiModel) !== DEFAULT_AI_MODELS.agy)) settings.aiProvider = "agy";
  if (p.aiModels && typeof p.aiModels === "object") {
    const ms = p.aiModels as Record<string, unknown>;
    for (const k of Object.keys(DEFAULT_AI_MODELS) as AIProvider[]) {
      const v = str(ms[k]);
      if (v !== undefined) settings.aiModels[k] = v;
    }
  } else {
    const m = str(legacy.aiModel);
    if (m) settings.aiModels.agy = m;
  }
  if (p.nameProvider === "" || p.nameProvider === "off" || isProvider(p.nameProvider)) settings.nameProvider = p.nameProvider;
  const nm = str(p.nameModel);
  if (nm !== undefined) settings.nameModel = nm;
  const url = str(p.ollamaUrl, 500);
  if (url) settings.ollamaUrl = url;
  // the inline model used to be its own setting next to a general Ollama model
  const om = str(legacy.aiInlineModel) || str(p.ollamaModel);
  if (om !== undefined) settings.ollamaModel = om;
  if (typeof p.ollamaKeepAlive === "string" && (AI_KEEP_ALIVES as string[]).includes(p.ollamaKeepAlive)) settings.ollamaKeepAlive = p.ollamaKeepAlive as AIKeepAlive;
  // Ollama used to need its own switch on top of inline suggestions
  if (typeof p.aiInline === "boolean") settings.aiInline = p.aiInline && legacy.ollamaEnabled !== false;
}

/** Grid row height in px for the current density. */
export function rowHeight(): number {
  return settings.density === "comfortable" ? 28 : 22;
}

/** Text a NULL cell shows. */
export function nullText(): string {
  return settings.nullStyle === "empty" ? "" : settings.nullStyle;
}
