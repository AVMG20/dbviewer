// AI helpers shared by every AI feature:
// - An agent CLI (Claude Code `claude`, Codex `codex` or Antigravity `agy`): writing/changing SQL
//   (Cmd+\), fixing errors, dialect conversion, explaining queries & EXPLAIN plans, plain-language
//   table filters, and console tab / saved query naming (its own provider and model, e.g. haiku).
// - Local Ollama: only inline ghost-text suggestions while typing (off by default).
import type { CancellablePromise } from "@wailsio/runtime";
import {
  aiApi, apiError, newId, onAiChunk,
  type AIChunk, type AICompleteResult, type AIFilterResult, type AIModel, type AISettings, type AISQLRequest, type AISQLResult, type AITaskRequest, type AITextResult,
} from "@/api";
import { AI_PROVIDERS, DEFAULT_AI_MODELS, DEFAULT_NAME_MODELS, settings, type AIProvider } from "@/lib/settings";
import { kbd } from "@/lib/kbd";

/** Display name of a provider ("Claude Code"). */
export function providerLabel(p: AIProvider): string {
  return AI_PROVIDERS.find((x) => x.v === p)?.l ?? p;
}

/** The model of the main AI features ("" = the CLI's default). */
export function aiModel(): string {
  return settings.aiModels[settings.aiProvider] ?? DEFAULT_AI_MODELS[settings.aiProvider];
}

/** Short description of the main AI for tooltips ("Claude Code (sonnet)"). */
export function aiLabel(): string {
  const m = aiModel();
  return m ? `${providerLabel(settings.aiProvider)} (${m})` : providerLabel(settings.aiProvider);
}

/** AI is enabled (main AI features: generate, fix, explain, convert, filter). */
export function aiReady(): boolean {
  return settings.aiEnabled;
}

/** The provider used for naming, or null when naming with AI is off. */
export function nameProvider(): AIProvider | null {
  if (settings.nameProvider === "off") return null;
  return settings.nameProvider || settings.aiProvider;
}

/** Tab / query naming with AI is available. */
export function aiNameReady(): boolean {
  return aiReady() && nameProvider() !== null;
}

/** Inline suggestions (ghost text) in the SQL console are on and an Ollama model is chosen. */
export function aiInlineReady(): boolean {
  return settings.aiInline && !!settings.ollamaModel;
}

/** Shown when an AI shortcut is used while AI is off. */
export function aiOffMessage(): string {
  return kbd("AI is off. Turn it on in Settings (⌘,) → AI.");
}

/** Keep-alive used while an interactive Ollama session is open: never shorter than 2 minutes. */
const SESSION_KEEP_ALIVE = "2m";

/** Settings sent with the main AI calls (the chosen agent CLI and model). */
export function cliSettings(): AISettings {
  return { provider: settings.aiProvider, baseUrl: "", model: aiModel(), keepAlive: "" };
}

/** Settings for NameQuery: the naming provider and model (fast default when none is chosen). */
function nameSettings(): AISettings {
  const p = nameProvider() ?? settings.aiProvider;
  // a model only belongs to an explicitly chosen provider ("" follows the main provider)
  const m = settings.nameProvider ? settings.nameModel : "";
  return { provider: p, baseUrl: "", model: m || DEFAULT_NAME_MODELS[p], keepAlive: "" };
}

/** Local Ollama settings for inline suggestions. */
function inlineSettings(): AISettings {
  const keep = settings.ollamaKeepAlive;
  return { provider: "ollama", baseUrl: settings.ollamaUrl, model: settings.ollamaModel, keepAlive: keep === "0" ? SESSION_KEEP_ALIVE : keep };
}

/** Models offered by an agent CLI. Rejects (not_connected) when the CLI is missing or fails. */
export async function listCliModels(provider: AIProvider): Promise<AIModel[]> {
  return await aiApi.CLIModels(provider);
}

/** Models installed in local Ollama. Rejects (not_connected) when Ollama is not running. */
export async function listOllamaModels(baseUrl = settings.ollamaUrl): Promise<AIModel[]> {
  return await aiApi.Models(baseUrl);
}

/** Picks a sensible Ollama model for suggestions: prefers small coder models (fill in the middle). */
export function pickDefaultOllamaModel(models: AIModel[]): string {
  const names = models.map((m) => m.name);
  return names.find((n) => /coder/i.test(n)) ?? names.find((n) => /instruct/i.test(n)) ?? names[0] ?? "";
}

// ---- inline suggestions (local Ollama) -------------------------------------------------
/** The Ollama model for inline suggestions. */
export function inlineModel(): string {
  return settings.ollamaModel;
}

let inlineWarmAt = 0;
let inlineWarmModel = "";

/** Loads the Ollama suggestion model in the background (at most once a minute per model). */
export function warmInline(): void {
  if (!aiInlineReady()) return;
  const m = inlineModel();
  if (m === inlineWarmModel && Date.now() - inlineWarmAt < 60_000) return;
  inlineWarmAt = Date.now();
  inlineWarmModel = m;
  aiApi.Warm(inlineSettings()).catch(() => (inlineWarmAt = 0));
}

/** One inline suggestion at the cursor ("" = none). cancel() stops the model. */
export function completeSql(input: { connId: string; schema: string; before: string; after: string }): AiJob<AICompleteResult> {
  const p = aiApi.CompleteSQL({ ...inlineSettings(), ...input });
  return { promise: p, cancel: () => p.cancel() };
}

export type SqlInput = Omit<AISQLRequest, "requestId" | "provider" | "baseUrl" | "model" | "keepAlive" | "retry" | "context" | "sql"> & {
  sql?: string;
  context?: string;
  retry?: boolean;
};

export interface AiJob<T = AISQLResult> {
  promise: Promise<T>;
  cancel(): void;
}

/** Runs a streaming call: chunks tagged with requestId go to onChunk until it settles or is cancelled. */
function streamJob<T>(call: (requestId: string) => CancellablePromise<T>, onChunk?: (c: AIChunk) => void): AiJob<T> {
  const requestId = newId();
  let done = false;
  const off = onChunk ? onAiChunk((c) => !done && c.requestId === requestId && onChunk(c)) : () => undefined;
  const p = call(requestId);
  const promise = (async () => {
    try {
      return await p;
    } finally {
      done = true;
      off();
    }
  })();
  return {
    promise,
    cancel: () => {
      done = true;
      off();
      p.cancel();
    },
  };
}

/**
 * Writes (input.sql empty) or changes (input.sql set) one SQL statement via the agent CLI.
 * onChunk gets the whole SQL so far while the model writes.
 */
export function generateSql(input: SqlInput, onChunk?: (c: AIChunk) => void): AiJob {
  return streamJob(
    (requestId) =>
      aiApi.GenerateSQL({
        ...cliSettings(),
        requestId,
        connId: input.connId,
        schema: input.schema,
        prompt: input.prompt,
        sql: input.sql ?? "",
        context: input.context ?? "",
        retry: !!input.retry,
      }),
    onChunk,
  );
}

export type TaskInput = Partial<Omit<AITaskRequest, "requestId" | "provider" | "baseUrl" | "model" | "keepAlive">> & { connId: string };

function taskRequest(input: TaskInput, requestId: string, cfg: AISettings): AITaskRequest {
  return {
    ...cfg,
    requestId,
    connId: input.connId,
    schema: input.schema ?? "",
    sql: input.sql ?? "",
    error: input.error ?? "",
    target: input.target ?? "",
    plan: input.plan ?? "",
    table: input.table ?? "",
    prompt: input.prompt ?? "",
    retry: !!input.retry,
  };
}

type SqlTask = "FixSQL" | "ConvertSQL";
type TextTask = "ExplainSQL" | "ExplainPlan" | "NameQuery";

/** FixSQL / ConvertSQL via the agent CLI: streams SQL like generateSql. */
export function sqlTask(task: SqlTask, input: TaskInput, onChunk?: (c: AIChunk) => void): AiJob {
  return streamJob((id) => aiApi[task](taskRequest(input, id, cliSettings())), onChunk);
}

/** ExplainSQL / ExplainPlan (agent CLI, streamed) and NameQuery (the naming provider and model). */
export function textTask(task: TextTask, input: TaskInput, onChunk?: (c: AIChunk) => void): AiJob<AITextResult> {
  const cfg = task === "NameQuery" ? nameSettings() : cliSettings();
  return streamJob((id) => aiApi[task](taskRequest(input, id, cfg)), onChunk);
}

/** WHERE (+ ORDER BY) for one table from a plain-language request via the agent CLI. */
export function filterTask(input: TaskInput): AiJob<AIFilterResult> {
  return streamJob((id) => aiApi.FilterRows(taskRequest(input, id, cliSettings())));
}

/** A failed AI call for display: the message and whether the fix is in Settings. */
export function aiError(e: unknown): { message: string; settings: boolean } | null {
  const err = apiError(e);
  if (err.code === "canceled") return null;
  const settingsFix =
    err.code === "not_connected" ||
    err.code === "not_found" ||
    (err.code === "invalid_argument" && /model|ollama url|antigravity|claude|codex/i.test(err.message));
  return { message: err.message || err.code, settings: settingsFix };
}

/** "0.9 s" / "340 ms". */
export function fmtDuration(ms: number): string {
  return ms < 1000 ? `${Math.round(ms)} ms` : `${(ms / 1000).toFixed(1)} s`;
}

// ---- prompt history (localStorage, newest last) -------------------------------------------
const HISTORY_KEY = "dbviewer:aiPrompts";
const HISTORY_MAX = 50;

export function promptHistory(): string[] {
  try {
    const v = JSON.parse(localStorage.getItem(HISTORY_KEY) ?? "[]");
    return Array.isArray(v) ? v.filter((x): x is string => typeof x === "string") : [];
  } catch {
    return [];
  }
}

export function rememberPrompt(prompt: string): void {
  const p = prompt.trim();
  if (!p) return;
  try {
    const list = promptHistory().filter((x) => x !== p);
    list.push(p);
    localStorage.setItem(HISTORY_KEY, JSON.stringify(list.slice(-HISTORY_MAX)));
  } catch {
    /* storage unavailable: no history */
  }
}
