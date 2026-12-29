import { ZipThinkError, type Schemas } from "@zipthink/client";
import type { ThinkStreamEvent } from "@zipthink/client/browser";

import { PROVIDER_META, type AccountStatus, type ProviderId } from "./accounts";

export type ThinkStepKey = "shorten" | "think" | "expand";
export type StepStatus = "waiting" | "live" | "done" | "stopped" | "failed" | "not_run";
export type RunPhase = "idle" | "running" | "done" | "stopped" | "failed";

export interface ModelOption {
  /** Stable picker value: `<account>:<model>`. */
  value: string;
  account: ProviderId;
  model: string;
  label: string;
}

export interface StoredModels {
  cheap?: string;
  smart?: string;
}

export interface ResolvedModels {
  cheap: string;
  smart: string;
  /** True when a previously saved model was no longer available and should be rewritten/dropped. */
  droppedStored: boolean;
}

export interface StepSent {
  instructions: string;
  input: string;
}

export interface StepUsage {
  input_tokens: number;
  cached_input_tokens: number;
  output_tokens: number;
}

export interface ThinkStepState {
  key: ThinkStepKey;
  status: StepStatus;
  account: ProviderId | null;
  model: string | null;
  modelLabel: string | null;
  sent: StepSent | null;
  text: string;
  usage: StepUsage | null;
  ms: number | null;
  note: "kept_original" | null;
  errorReason: Schemas["ThinkFailureReason"] | null;
  errorMessage: string | null;
  startedAtMs: number | null;
}

export interface ThinkRunState {
  phase: RunPhase;
  steps: [ThinkStepState, ThinkStepState, ThinkStepState];
  /** Error before any step started (e.g. 400, 413, 429, offline). */
  formError: string | null;
  /** Polite screen-reader announcement for step transitions. */
  announcement: string;
  /** Step index to move focus to on failure. */
  focusErrorStep: number | null;
  /** Bumped each time a failure should move focus. */
  focusErrorSeq: number;
}

export const MODELS_STORAGE_KEY = "zipthink.models.v1";

export const STEP_KEYS: readonly ThinkStepKey[] = ["shorten", "think", "expand"] as const;

type StepIdx = 0 | 1 | 2;

export function stepIndex(key: ThinkStepKey): StepIdx {
  return key === "shorten" ? 0 : key === "think" ? 1 : 2;
}

function mapSteps(
  steps: [ThinkStepState, ThinkStepState, ThinkStepState],
  fn: (step: ThinkStepState, idx: StepIdx) => ThinkStepState,
): [ThinkStepState, ThinkStepState, ThinkStepState] {
  return [fn(steps[0], 0), fn(steps[1], 1), fn(steps[2], 2)];
}

export function buildModelOptions(accounts: AccountStatus[]): ModelOption[] {
  const connected = accounts.filter((a) => a.state === "signed_in" && a.models.length > 0);
  const nameCounts = new Map<string, number>();
  for (const account of connected) {
    for (const model of account.models) {
      nameCounts.set(model.name, (nameCounts.get(model.name) ?? 0) + 1);
    }
  }
  const options: ModelOption[] = [];
  for (const account of connected) {
    const providerName = PROVIDER_META[account.id].name;
    for (const model of account.models) {
      const duplicate = (nameCounts.get(model.name) ?? 0) > 1;
      options.push({
        value: `${account.id}:${model.id}`,
        account: account.id,
        model: model.id,
        label: duplicate ? `${model.name} (${providerName})` : model.name,
      });
    }
  }
  return options;
}

export function parseModelValue(value: string): { account: ProviderId; model: string } | null {
  const sep = value.indexOf(":");
  if (sep <= 0) return null;
  const account = value.slice(0, sep);
  const model = value.slice(sep + 1);
  if ((account !== "claude" && account !== "codex") || !model) return null;
  return { account, model };
}

function defaultChoice(
  accounts: AccountStatus[],
  role: "cheap" | "smart",
  options: ModelOption[],
): string {
  const claude = accounts.find((a) => a.id === "claude" && a.state === "signed_in");
  const codex = accounts.find((a) => a.id === "codex" && a.state === "signed_in");

  const preferredOrder: (AccountStatus | undefined)[] =
    claude && codex
      ? role === "cheap"
        ? [claude, codex]
        : [codex, claude]
      : [claude ?? codex];

  for (const acct of preferredOrder) {
    if (!acct) continue;
    const preferredId = role === "cheap" ? acct.cheap : acct.smart;
    if (preferredId) {
      const candidate = `${acct.id}:${preferredId}`;
      if (options.some((o) => o.value === candidate)) return candidate;
    }
    const fallback = role === "cheap" ? acct.models[0] : acct.models[acct.models.length - 1];
    if (fallback) {
      const candidate = `${acct.id}:${fallback.id}`;
      if (options.some((o) => o.value === candidate)) return candidate;
    }
  }
  return options[0]?.value ?? "";
}

export function resolveModelSelection(
  accounts: AccountStatus[],
  stored: StoredModels,
): ResolvedModels {
  const options = buildModelOptions(accounts);
  const valid = new Set(options.map((o) => o.value));

  let droppedStored = false;
  let cheap = stored.cheap ?? "";
  if (cheap && !valid.has(cheap)) {
    cheap = "";
    droppedStored = true;
  }
  if (!cheap) {
    cheap = defaultChoice(accounts, "cheap", options);
  }

  let smart = stored.smart ?? "";
  if (smart && !valid.has(smart)) {
    smart = "";
    droppedStored = true;
  }
  if (!smart) {
    smart = defaultChoice(accounts, "smart", options);
  }

  return { cheap, smart, droppedStored };
}

export function loadStoredModels(): StoredModels {
  try {
    const raw = window.localStorage.getItem(MODELS_STORAGE_KEY);
    if (!raw) return {};
    const parsed = JSON.parse(raw) as unknown;
    if (!parsed || typeof parsed !== "object") return {};
    const obj = parsed as Record<string, unknown>;
    return {
      cheap: typeof obj.cheap === "string" ? obj.cheap : undefined,
      smart: typeof obj.smart === "string" ? obj.smart : undefined,
    };
  } catch {
    return {};
  }
}

export function saveStoredModels(selection: StoredModels): void {
  try {
    const payload: StoredModels = {};
    if (selection.cheap) payload.cheap = selection.cheap;
    if (selection.smart) payload.smart = selection.smart;
    if (!payload.cheap && !payload.smart) {
      window.localStorage.removeItem(MODELS_STORAGE_KEY);
      return;
    }
    window.localStorage.setItem(MODELS_STORAGE_KEY, JSON.stringify(payload));
  } catch {
    // Ignore storage quota or privacy-mode failures.
  }
}

export function resolveModelLabel(
  options: ModelOption[],
  account: ProviderId,
  model: string,
): string {
  const exact = options.find((o) => o.account === account && o.model === model);
  return exact ? exact.label : model;
}

function emptyStep(key: ThinkStepKey): ThinkStepState {
  return {
    key,
    status: "waiting",
    account: null,
    model: null,
    modelLabel: null,
    sent: null,
    text: "",
    usage: null,
    ms: null,
    note: null,
    errorReason: null,
    errorMessage: null,
    startedAtMs: null,
  };
}

export function createInitialRunState(): ThinkRunState {
  return {
    phase: "idle",
    steps: [emptyStep("shorten"), emptyStep("think"), emptyStep("expand")],
    formError: null,
    announcement: "",
    focusErrorStep: null,
    focusErrorSeq: 0,
  };
}

export type ThinkAction =
  | {
      type: "start";
      cheap: ModelOption;
      smart: ModelOption;
    }
  | {
      type: "event";
      event: ThinkStreamEvent;
      options: ModelOption[];
      nowMs: number;
    }
  | {
      type: "deltas";
      chunks: Partial<Record<ThinkStepKey, string>>;
    }
  | {
      type: "stop";
      nowMs: number;
    }
  | {
      type: "form_error";
      message: string;
    }
  | {
      type: "request_error";
      message: string;
      nowMs: number;
    }
  | {
      type: "reset";
    };

function stepStartAnnouncement(key: ThinkStepKey, modelLabel: string): string {
  if (key === "shorten") return `${modelLabel} is shortening it.`;
  if (key === "think") return `${modelLabel} is thinking.`;
  return `${modelLabel} is writing it out.`;
}

function stepDoneAnnouncement(key: ThinkStepKey, modelLabel: string): string {
  if (key === "shorten") return `${modelLabel} shortened it.`;
  if (key === "think") return `${modelLabel} answered.`;
  return `${modelLabel} wrote it out.`;
}

/** Predicate verb used inside the flow labels so headings stay consistent with the boards. */
export function stepVerb(step: ThinkStepState): string {
  switch (step.status) {
    case "live":
      if (step.key === "shorten") return "is shortening it";
      if (step.key === "think") return step.text.length > 0 ? "is answering" : "is thinking";
      return "is writing it out";
    case "done":
      if (step.key === "shorten") return "shortened it";
      if (step.key === "think") return "answered";
      return "wrote it out";
    case "stopped":
      return "stopped";
    case "failed":
      if (step.key === "shorten") return "did not shorten";
      if (step.key === "think") return "did not answer";
      return "did not write it out";
    case "waiting":
      if (step.key === "shorten") return "will shorten it";
      if (step.key === "think") return "will answer";
      return "will write it out";
    case "not_run":
      return "did not run";
  }
}

export function stepHeading(step: ThinkStepState): string {
  const model = step.modelLabel ?? step.model ?? "Model";
  if (step.status === "not_run") return "Not run";
  return `${model} ${stepVerb(step)}`;
}

export function thinkReducer(state: ThinkRunState, action: ThinkAction): ThinkRunState {
  switch (action.type) {
    case "reset":
      return createInitialRunState();

    case "start": {
      const steps: [ThinkStepState, ThinkStepState, ThinkStepState] = [
        {
          ...emptyStep("shorten"),
          account: action.cheap.account,
          model: action.cheap.model,
          modelLabel: action.cheap.label,
        },
        {
          ...emptyStep("think"),
          account: action.smart.account,
          model: action.smart.model,
          modelLabel: action.smart.label,
        },
        {
          ...emptyStep("expand"),
          account: action.cheap.account,
          model: action.cheap.model,
          modelLabel: action.cheap.label,
        },
      ];
      return {
        phase: "running",
        steps,
        formError: null,
        announcement: "Starting run.",
        focusErrorStep: null,
        focusErrorSeq: state.focusErrorSeq,
      };
    }

    case "deltas": {
      if (state.phase !== "running") return state;
      let changed = false;
      const steps = mapSteps(state.steps, (step) => {
        const piece = action.chunks[step.key];
        if (!piece || step.status !== "live") return step;
        changed = true;
        return { ...step, text: step.text + piece };
      });
      return changed ? { ...state, steps } : state;
    }

    case "event": {
      const ev = action.event;
      if (ev.event === "step_started") {
        const targetIdx = stepIndex(ev.data.step);
        const label = resolveModelLabel(action.options, ev.data.account, ev.data.model);
        const steps = mapSteps(state.steps, (step, idx) =>
          idx === targetIdx
            ? {
                ...step,
                status: "live",
                account: ev.data.account,
                model: ev.data.model,
                modelLabel: label,
                sent: {
                  instructions: ev.data.instructions,
                  input: ev.data.input,
                },
                text: "",
                usage: null,
                ms: null,
                note: null,
                errorReason: null,
                errorMessage: null,
                startedAtMs: action.nowMs,
              }
            : step,
        );
        return {
          ...state,
          phase: "running",
          steps,
          announcement: stepStartAnnouncement(ev.data.step, label),
        };
      }

      if (ev.event === "delta") {
        const targetIdx = stepIndex(ev.data.step);
        if (state.steps[targetIdx].status !== "live") return state;
        const steps = mapSteps(state.steps, (step, idx) =>
          idx === targetIdx ? { ...step, text: step.text + ev.data.text } : step,
        );
        return { ...state, steps };
      }

      if (ev.event === "step_done") {
        const targetIdx = stepIndex(ev.data.step);
        const current = state.steps[targetIdx];
        const reportedModel = ev.data.model ?? current.model;
        const modelLabel = current.modelLabel ?? current.model ?? reportedModel ?? "Model";
        const steps = mapSteps(state.steps, (step, idx) =>
          idx === targetIdx
            ? {
                ...step,
                status: "done",
                text: ev.data.text,
                model: reportedModel,
                usage: ev.data.usage
                  ? {
                      input_tokens: ev.data.usage.input_tokens,
                      cached_input_tokens: ev.data.usage.cached_input_tokens,
                      output_tokens: ev.data.usage.output_tokens,
                    }
                  : null,
                ms: typeof ev.data.ms === "number" ? ev.data.ms : null,
                note: ev.data.note === "kept_original" ? "kept_original" : null,
                startedAtMs: null,
              }
            : step,
        );
        return {
          ...state,
          steps,
          announcement: stepDoneAnnouncement(ev.data.step, modelLabel),
        };
      }

      if (ev.event === "done") {
        return {
          ...state,
          phase: "done",
          announcement: "Finished.",
        };
      }

      if (ev.event === "failed") {
        const targetIdx = stepIndex(ev.data.step);
        const current = state.steps[targetIdx];
        const modelLabel = current.modelLabel ?? current.model ?? "Model";
        const steps = mapSteps(state.steps, (step, idx) => {
          if (idx === targetIdx) {
            return {
              ...step,
              status: "failed",
              errorReason: ev.data.reason,
              errorMessage: ev.data.message,
              startedAtMs: null,
            };
          }
          if (idx > targetIdx) {
            return { ...step, status: "not_run", startedAtMs: null };
          }
          return step;
        });
        return {
          ...state,
          phase: "failed",
          steps,
          announcement: `${modelLabel} failed: ${ev.data.message}`,
          focusErrorStep: targetIdx,
          focusErrorSeq: state.focusErrorSeq + 1,
        };
      }

      return state;
    }

    case "stop": {
      if (state.phase !== "running") return state;
      let stoppedLabel = "";
      let sawActive = false;
      const steps = mapSteps(state.steps, (step) => {
        if (!sawActive && step.status === "live") {
          sawActive = true;
          stoppedLabel = step.modelLabel ?? step.model ?? "Model";
          return {
            ...step,
            status: "stopped",
            ms: step.startedAtMs !== null ? Math.max(0, action.nowMs - step.startedAtMs) : null,
            startedAtMs: null,
          };
        }
        if (step.status === "waiting") {
          return { ...step, status: "not_run", startedAtMs: null };
        }
        return step;
      });
      return {
        ...state,
        phase: "stopped",
        steps,
        announcement: stoppedLabel ? `Stopped during ${stoppedLabel}.` : "Stopped.",
      };
    }

    case "form_error":
      return {
        ...state,
        formError: action.message,
        announcement: action.message,
      };

    case "request_error": {
      const activeIdx = state.steps.findIndex((s) => s.status === "live");
      if (activeIdx === -1) {
        const anyDone = state.steps.some((s) => s.status === "done");
        if (!anyDone) {
          return {
            ...createInitialRunState(),
            formError: action.message,
            announcement: action.message,
          };
        }
        const failIdx = state.steps.findIndex((s) => s.status === "waiting");
        const target = failIdx === -1 ? 2 : failIdx;
        const steps = mapSteps(state.steps, (step, idx) => {
          if (idx === target) {
            return {
              ...step,
              status: "failed",
              errorReason: "provider_error",
              errorMessage: action.message,
              startedAtMs: null,
            };
          }
          if (idx > target) {
            return { ...step, status: "not_run", startedAtMs: null };
          }
          return step;
        });
        return {
          ...state,
          phase: "failed",
          steps,
          announcement: action.message,
          focusErrorStep: target,
          focusErrorSeq: state.focusErrorSeq + 1,
        };
      }
      const steps = mapSteps(state.steps, (step, idx) => {
        if (idx === activeIdx) {
          return {
            ...step,
            status: "failed",
            errorReason: "provider_error",
            errorMessage: action.message,
            ms: step.startedAtMs !== null ? Math.max(0, action.nowMs - step.startedAtMs) : null,
            startedAtMs: null,
          };
        }
        if (idx > activeIdx) {
          return { ...step, status: "not_run", startedAtMs: null };
        }
        return step;
      });
      return {
        ...state,
        phase: "failed",
        steps,
        announcement: action.message,
        focusErrorStep: activeIdx,
        focusErrorSeq: state.focusErrorSeq + 1,
      };
    }
  }
}

export function formatDurationMs(ms: number): string {
  return `${(ms / 1000).toFixed(1)} s`;
}

export function formatStepFacts(step: ThinkStepState, nowMs: number): string {
  const parts: string[] = [];
  if (step.status === "done") {
    if (step.usage) {
      parts.push(
        `${step.usage.input_tokens.toLocaleString()} → ${step.usage.output_tokens.toLocaleString()} tokens`,
      );
    }
    if (step.ms !== null) {
      parts.push(formatDurationMs(step.ms));
    }
  } else if (step.status === "live") {
    if (step.startedAtMs !== null) {
      parts.push(formatDurationMs(Math.max(0, nowMs - step.startedAtMs)));
    }
  } else if (step.status === "stopped") {
    parts.push("Stopped");
    if (step.ms !== null) {
      parts.push(formatDurationMs(step.ms));
    }
  }
  return parts.join(" · ");
}

/** Compact metrics for flow pills, omitting "Stopped" since the heading already says it. */
export function formatStepMeta(step: ThinkStepState, nowMs: number): string {
  const parts: string[] = [];
  if (step.status === "done") {
    if (step.usage) {
      parts.push(
        `${step.usage.input_tokens.toLocaleString()} → ${step.usage.output_tokens.toLocaleString()} tokens`,
      );
    }
    if (step.ms !== null) {
      parts.push(formatDurationMs(step.ms));
    }
  } else if (step.status === "live") {
    if (step.startedAtMs !== null) {
      parts.push(formatDurationMs(Math.max(0, nowMs - step.startedAtMs)));
    }
  } else if (step.status === "stopped") {
    if (step.ms !== null) {
      parts.push(formatDurationMs(step.ms));
    }
  }
  return parts.join(" · ");
}

export function hasStepStarted(step: ThinkStepState): boolean {
  return step.status !== "waiting" && step.status !== "not_run";
}

export function describeThinkError(error: unknown): string {
  if (!(error instanceof ZipThinkError)) {
    return "Could not run that prompt. Try again.";
  }
  if (error.status === 400) {
    return "Enter a prompt before running.";
  }
  if (error.status === 413) {
    return "That prompt is too long. Shorten it to under 200,000 bytes and try again.";
  }
  if (error.status === 429) {
    return "Two runs are already going. Wait for one to finish and try again.";
  }
  if (error.status === 403) {
    return "Runs are blocked because privacy.local_only is enabled.";
  }
  if (error.kind === "truncated") {
    return "The connection closed before the run finished. Try again.";
  }
  if (error.kind === "offline") {
    return "Cannot reach zipthink serve. Check that it is running.";
  }
  return "Could not run that prompt. Try again.";
}
