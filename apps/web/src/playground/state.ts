// The playground as a pure reducer. Everything here is held in memory only.

import type { Trace } from "../traces/types";
import { sampleLog, SAMPLE_TEXT, type Attachment } from "./input";

export type TargetId = "example" | "selected";

export interface Turn {
  role: "user" | "assistant";
  text: string;
}

export interface Draft {
  target: TargetId;
  /** Empty means the target's first model. */
  model: string;
  policy: string;
  audience: "" | "human" | "agent";
  cap: string;
  text: string;
  attachments: Attachment[];
}

/** The body of a preview, and with the preview's revision of a run. */
export interface Submission {
  target: TargetId;
  messages: Turn[];
  attachments: { name: string; text: string }[];
  model: string;
  policy: string | null;
  audience: string | null;
  stream: true;
  cap: string | null;
  session: string;
}

export interface Preview {
  revision: string;
  destination: { connection: string; origin: string };
  model: string;
  max_tokens: number;
  max_cost_usd: string | null;
  cap: string | null;
  blocked: "cost_unknown" | "above_cap" | null;
  audience: string;
  plan: { revision: { policy: string; bypass: number }; bypass: boolean };
}

export type Ending = "final" | "partial" | "cut" | "refused" | "cancelled" | "failed";

export interface Result {
  /** The submission's idempotency key, which also tells runs apart. */
  key: string;
  asked: string;
  answer: string;
  traceId?: string;
  ending?: Ending;
  message?: string;
  trace?: Trace;
}

export type Phase = "editing" | "previewing" | "ready" | "running" | "cancelling" | "finished";

export interface State {
  phase: Phase;
  draft: Draft;
  /** Turns with a final answer. */
  history: Turn[];
  session: string;
  /** Counts edits, so that an answer for an older draft is ignored. */
  version: number;
  preview?: { answer: Preview; sent: Submission };
  result?: Result;
  notice?: string;
}

export type Action =
  | { type: "edit"; change: Partial<Draft> }
  | { type: "attach"; session: string; files: Attachment[] }
  | { type: "reset"; sample?: boolean }
  | { type: "preview" }
  | { type: "previewed"; version: number; answer: Preview; sent: Submission }
  | { type: "refused"; version: number; message: string }
  | { type: "run"; key: string }
  | { type: "headers"; key: string; traceId: string }
  | { type: "text"; key: string; text: string }
  | { type: "cancel" }
  | { type: "ended"; key: string; ending: Ending; message: string }
  | { type: "traced"; key: string; trace: Trace };

export function blank(sample = false): State {
  return {
    phase: "editing",
    draft: {
      target: "example",
      model: "",
      policy: "",
      audience: "",
      cap: "",
      text: sample ? SAMPLE_TEXT : "",
      attachments: sample ? [sampleLog()] : [],
    },
    history: [],
    session: `playground-${crypto.randomUUID()}`,
    version: 0,
  };
}

export const busy = (phase: Phase) => phase === "running" || phase === "cancelling";

/** Any edit drops the preview, so a run cannot use it. */
function edited(state: State, draft: Draft): State {
  const { preview: _, notice: __, ...rest } = state;
  return { ...rest, phase: "editing", draft, version: state.version + 1 };
}

export function submission({ draft, history, session }: State, model: string): Submission {
  return {
    target: draft.target,
    messages: [...history, { role: "user", text: draft.text }],
    attachments: draft.attachments.map(({ name, text }) => ({ name, text })),
    model,
    policy: draft.policy || null,
    audience: draft.audience || null,
    stream: true,
    cap: draft.target === "selected" ? draft.cap.trim() || null : null,
    session,
  };
}

function ofRun(state: State, key: string, change: (result: Result) => State): State {
  return state.result?.key === key ? change(state.result) : state;
}

export function reduce(state: State, action: Action): State {
  switch (action.type) {
    case "reset":
      // The version goes on, so that nothing in flight can match it again.
      return { ...blank(action.sample), version: state.version + 1 };
    case "edit":
      return busy(state.phase) ? state : edited(state, { ...state.draft, ...action.change });
    case "attach":
      if (busy(state.phase) || action.session !== state.session) return state;
      return edited(state, {
        ...state.draft,
        attachments: [...state.draft.attachments, ...action.files],
      });
    case "preview": {
      if (busy(state.phase)) return state;
      const { preview: _, notice: __, ...rest } = state;
      return { ...rest, phase: "previewing" };
    }
    case "previewed":
      if (state.phase !== "previewing" || action.version !== state.version) return state;
      return { ...state, phase: "ready", preview: { answer: action.answer, sent: action.sent } };
    case "refused":
      if (state.phase !== "previewing" || action.version !== state.version) return state;
      return { ...state, phase: "editing", notice: action.message };
    case "run": {
      if (state.phase !== "ready" || !state.preview || state.preview.answer.blocked) return state;
      const asked = state.draft.text;
      return { ...state, phase: "running", result: { key: action.key, asked, answer: "" } };
    }
    case "headers":
      return ofRun(state, action.key, (result) => ({
        ...state,
        result: { ...result, traceId: action.traceId },
      }));
    case "text":
      return ofRun(state, action.key, (result) => ({
        ...state,
        result: { ...result, answer: result.answer + action.text },
      }));
    case "cancel":
      return state.phase === "running" ? { ...state, phase: "cancelling" } : state;
    case "ended":
      return ofRun(state, action.key, (result) => {
        const { preview: _, ...rest } = state;
        const next: State = {
          ...rest,
          phase: "finished",
          result: { ...result, ending: action.ending, message: action.message },
        };
        // Only a final answer is carried into a follow-up.
        if (action.ending !== "final") return next;
        next.history = [
          ...state.history,
          { role: "user", text: result.asked },
          { role: "assistant", text: result.answer },
        ];
        next.draft = { ...state.draft, text: "" };
        next.version = state.version + 1;
        return next;
      });
    case "traced":
      return ofRun(state, action.key, (result) => ({
        ...state,
        result: { ...result, trace: action.trace },
      }));
  }
}
