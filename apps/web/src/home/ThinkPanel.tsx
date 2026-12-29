import { useCallback, useEffect, useMemo, useReducer, useRef, useState } from "react";

import { useSession } from "../app/SessionProvider";
import { PROVIDER_META, type AccountStatus, type ProviderId } from "./accounts";
import {
  buildModelOptions,
  createInitialRunState,
  describeThinkError,
  formatStepFacts,
  loadStoredModels,
  resolveModelSelection,
  saveStoredModels,
  stepHeading,
  thinkReducer,
  type StoredModels,
  type ThinkStepKey,
  type ThinkStepState,
} from "./think";

interface ThinkPanelProps {
  accounts: AccountStatus[];
  accountError: string | null;
  visible: boolean;
  onConnect: (provider: ProviderId) => void;
}

const BOTTOM_THRESHOLD_PX = 80;

function isNearBottom(): boolean {
  const doc = document.documentElement;
  return doc.scrollHeight - (window.scrollY + window.innerHeight) <= BOTTOM_THRESHOLD_PX;
}

function stepClassName(step: ThinkStepState): string {
  const classes = ["step"];
  if (step.status === "live") {
    classes.push("live");
    if (step.key === "expand") classes.push("answer");
  } else if (step.status === "failed") {
    classes.push("failed");
  } else if (step.status === "waiting" || step.status === "not_run") {
    classes.push("wait");
  } else if (step.status === "stopped") {
    classes.push("stopped", step.key === "expand" ? "answer" : "minor");
  } else {
    classes.push(step.key === "expand" ? "answer" : "minor");
  }
  return classes.join(" ");
}

/**
 * Prompt box, model pickers, and live 3-step run list on `/`.
 * Renders model output strictly as plain text and keeps prompt/answers in memory only.
 */
export function ThinkPanel({ accounts, accountError, visible, onConnect }: ThinkPanelProps) {
  const { api } = useSession();
  const [prompt, setPrompt] = useState("");
  const [storedModels, setStoredModels] = useState<StoredModels>(() => loadStoredModels());
  const [state, dispatch] = useReducer(thinkReducer, undefined, createInitialRunState);
  const [nowMs, setNowMs] = useState(() => Date.now());
  const [copied, setCopied] = useState(false);

  const headingRef = useRef<HTMLHeadingElement>(null);
  const textareaRef = useRef<HTMLTextAreaElement>(null);
  const prevVisibleRef = useRef(visible);
  const errorRefs = useRef<(HTMLParagraphElement | null)[]>([null, null, null]);
  const abortRef = useRef<AbortController | null>(null);
  const runSeqRef = useRef(0);
  const phaseRef = useRef(state.phase);
  const mountedRef = useRef(true);
  const stickToBottomRef = useRef(true);
  const pendingDeltasRef = useRef<Partial<Record<ThinkStepKey, string>>>({});
  const flushFrameRef = useRef<number | null>(null);
  const copiedTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);

  phaseRef.current = state.phase;
  const running = state.phase === "running";

  const options = useMemo(() => buildModelOptions(accounts), [accounts]);
  const resolved = useMemo(
    () => resolveModelSelection(accounts, storedModels),
    [accounts, storedModels],
  );

  const cheapOption = useMemo(
    () => options.find((o) => o.value === resolved.cheap) ?? null,
    [options, resolved.cheap],
  );
  const smartOption = useMemo(
    () => options.find((o) => o.value === resolved.smart) ?? null,
    [options, resolved.smart],
  );

  // Drop saved models that are no longer available in the connected accounts.
  useEffect(() => {
    if (!resolved.droppedStored) return;
    const next: StoredModels = {};
    if (resolved.cheap) next.cheap = resolved.cheap;
    if (resolved.smart) next.smart = resolved.smart;
    saveStoredModels(next);
    setStoredModels(next);
  }, [resolved.cheap, resolved.droppedStored, resolved.smart]);

  // Set page title and focus heading once when the screen first appears.
  // Never re-focus on phase changes so focus stays where it is when a run starts.
  useEffect(() => {
    if (visible) {
      document.title = "ZipThink";
      headingRef.current?.focus();
    }
  }, []);

  // When returning to the panel from sign-in or connect, restore focus to the prompt.
  useEffect(() => {
    const wasVisible = prevVisibleRef.current;
    prevVisibleRef.current = visible;
    if (!wasVisible && visible) {
      document.title = "ZipThink";
      textareaRef.current?.focus();
    }
  }, [visible]);

  // Move focus to the failed step message when a step fails.
  useEffect(() => {
    if (state.focusErrorSeq === 0 || state.focusErrorStep === null) return;
    errorRefs.current[state.focusErrorStep]?.focus();
  }, [state.focusErrorSeq, state.focusErrorStep]);

  const cancelScheduledFlush = useCallback(() => {
    if (flushFrameRef.current !== null) {
      window.cancelAnimationFrame(flushFrameRef.current);
      flushFrameRef.current = null;
    }
  }, []);

  const flushDeltas = useCallback(() => {
    cancelScheduledFlush();
    const pending = pendingDeltasRef.current;
    pendingDeltasRef.current = {};
    if (pending.shorten || pending.think || pending.expand) {
      dispatch({ type: "deltas", chunks: pending });
    }
  }, [cancelScheduledFlush]);

  const scheduleDeltaFlush = useCallback(() => {
    if (flushFrameRef.current !== null) return;
    flushFrameRef.current = window.requestAnimationFrame(() => {
      flushFrameRef.current = null;
      const pending = pendingDeltasRef.current;
      pendingDeltasRef.current = {};
      if (!mountedRef.current) return;
      if (pending.shorten || pending.think || pending.expand) {
        dispatch({ type: "deltas", chunks: pending });
      }
    });
  }, []);

  // Track whether the reader is near the bottom so auto-scroll only follows then.
  useEffect(() => {
    const onScroll = () => {
      stickToBottomRef.current = isNearBottom();
    };
    window.addEventListener("scroll", onScroll, { passive: true });
    return () => window.removeEventListener("scroll", onScroll);
  }, []);

  // Follow streaming output only while the reader is already at the bottom.
  useEffect(() => {
    if (!running || !visible || !stickToBottomRef.current) return;
    window.scrollTo({ top: document.documentElement.scrollHeight, behavior: "auto" });
  }, [running, visible, state.steps]);

  // Tick the elapsed clock while a step is actively running.
  useEffect(() => {
    if (!running) return;
    setNowMs(Date.now());
    const timer = window.setInterval(() => {
      setNowMs(Date.now());
    }, 250);
    return () => window.clearInterval(timer);
  }, [running]);

  // Abort any active stream on page reload/unload, navigation, or sign-out (unmount).
  useEffect(() => {
    mountedRef.current = true;
    const abortActive = () => {
      abortRef.current?.abort();
      abortRef.current = null;
    };
    window.addEventListener("beforeunload", abortActive);
    window.addEventListener("pagehide", abortActive);
    return () => {
      mountedRef.current = false;
      window.removeEventListener("beforeunload", abortActive);
      window.removeEventListener("pagehide", abortActive);
      cancelScheduledFlush();
      if (copiedTimerRef.current !== null) {
        clearTimeout(copiedTimerRef.current);
        copiedTimerRef.current = null;
      }
      abortActive();
    };
  }, [cancelScheduledFlush]);

  const handleModelChange = useCallback(
    (role: "cheap" | "smart", value: string) => {
      const next: StoredModels = {
        cheap: role === "cheap" ? value : resolved.cheap,
        smart: role === "smart" ? value : resolved.smart,
      };
      setStoredModels(next);
      saveStoredModels(next);
    },
    [resolved.cheap, resolved.smart],
  );

  const handleStop = useCallback(() => {
    runSeqRef.current += 1;
    const controller = abortRef.current;
    abortRef.current = null;
    if (controller) {
      controller.abort();
    }
    flushDeltas();
    dispatch({ type: "stop", nowMs: Date.now() });
  }, [flushDeltas]);

  const handleRun = useCallback(async () => {
    if (phaseRef.current === "running") return;
    const trimmed = prompt.trim();
    if (!trimmed) {
      dispatch({ type: "form_error", message: "Enter a prompt before running." });
      return;
    }
    if (!cheapOption || !smartOption) {
      dispatch({ type: "form_error", message: "Connect a model before running." });
      return;
    }

    // Cancel any stale controller before starting a new run.
    abortRef.current?.abort();
    cancelScheduledFlush();
    pendingDeltasRef.current = {};
    if (copiedTimerRef.current !== null) {
      clearTimeout(copiedTimerRef.current);
      copiedTimerRef.current = null;
    }
    setCopied(false);
    stickToBottomRef.current = isNearBottom();

    const controller = new AbortController();
    abortRef.current = controller;
    const runSeq = runSeqRef.current + 1;
    runSeqRef.current = runSeq;
    phaseRef.current = "running";

    dispatch({ type: "start", cheap: cheapOption, smart: smartOption });

    try {
      const events = api.think(
        {
          prompt,
          cheap: { account: cheapOption.account, model: cheapOption.model },
          smart: { account: smartOption.account, model: smartOption.model },
        },
        { signal: controller.signal },
      );

      for await (const ev of events) {
        if (!mountedRef.current || controller.signal.aborted || runSeqRef.current !== runSeq) {
          break;
        }
        if (ev.event === "delta") {
          const prev = pendingDeltasRef.current[ev.data.step] ?? "";
          pendingDeltasRef.current[ev.data.step] = prev + ev.data.text;
          scheduleDeltaFlush();
        } else {
          flushDeltas();
          dispatch({ type: "event", event: ev, options, nowMs: Date.now() });
        }
      }
      if (mountedRef.current && !controller.signal.aborted && runSeqRef.current === runSeq) {
        flushDeltas();
      }
    } catch (error) {
      if (!mountedRef.current || controller.signal.aborted || runSeqRef.current !== runSeq) {
        return;
      }
      flushDeltas();
      dispatch({
        type: "request_error",
        message: describeThinkError(error),
        nowMs: Date.now(),
      });
    } finally {
      if (abortRef.current === controller) {
        abortRef.current = null;
      }
    }
  }, [api, cancelScheduledFlush, cheapOption, flushDeltas, options, prompt, scheduleDeltaFlush, smartOption]);

  const handleSubmit = useCallback(
    (event: React.FormEvent) => {
      event.preventDefault();
      if (phaseRef.current === "running") {
        handleStop();
        return;
      }
      void handleRun();
    },
    [handleRun, handleStop],
  );

  const handleTextareaKeyDown = useCallback(
    (event: React.KeyboardEvent<HTMLTextAreaElement>) => {
      if ((event.ctrlKey || event.metaKey) && event.key === "Enter") {
        event.preventDefault();
        if (phaseRef.current !== "running") {
          void handleRun();
        }
      }
    },
    [handleRun],
  );

  const handleCopyAnswer = useCallback(async (text: string) => {
    try {
      await navigator.clipboard.writeText(text);
      if (!mountedRef.current) return;
      setCopied(true);
      if (copiedTimerRef.current !== null) clearTimeout(copiedTimerRef.current);
      copiedTimerRef.current = setTimeout(() => {
        if (mountedRef.current) setCopied(false);
      }, 2000);
    } catch {
      if (mountedRef.current) setCopied(false);
    }
  }, []);

  const smartUsage = state.steps[1].usage;

  return (
    <>
      <h1
        ref={headingRef}
        tabIndex={-1}
        className={state.phase === "idle" ? undefined : "sr-only"}
      >
        {state.phase === "idle" ? "What do you want to know?" : "ZipThink"}
      </h1>

      <div className="sr-only" aria-live="polite" aria-atomic="true">
        {state.announcement}
      </div>

      {accountError && (
        <p role="alert" className="error small">
          {accountError}
        </p>
      )}

      <form className="box" onSubmit={handleSubmit}>
        <label className="small muted" htmlFor="zt-prompt">
          Your prompt
        </label>
        <textarea
          ref={textareaRef}
          id="zt-prompt"
          rows={5}
          placeholder="Ask anything"
          value={prompt}
          readOnly={running}
          aria-describedby={state.formError ? "zt-form-error" : undefined}
          onChange={(e) => setPrompt(e.target.value)}
          onKeyDown={handleTextareaKeyDown}
        />
        {state.formError && (
          <p id="zt-form-error" role="alert" className="error small">
            {state.formError}
          </p>
        )}
        <div className="bar">
          <label className="pick">
            Cheap{" "}
            <select
              value={resolved.cheap}
              disabled={running || options.length === 0}
              onChange={(e) => handleModelChange("cheap", e.target.value)}
            >
              {options.map((opt) => (
                <option key={opt.value} value={opt.value}>
                  {opt.label}
                </option>
              ))}
            </select>
          </label>
          <label className="pick">
            Smart{" "}
            <select
              value={resolved.smart}
              disabled={running || options.length === 0}
              onChange={(e) => handleModelChange("smart", e.target.value)}
            >
              {options.map((opt) => (
                <option key={opt.value} value={opt.value}>
                  {opt.label}
                </option>
              ))}
            </select>
          </label>
          <button
            type={running ? "button" : "submit"}
            className={running ? "btn push" : "btn primary push"}
            disabled={!running && (!cheapOption || !smartOption)}
            onClick={
              running
                ? (e) => {
                    e.preventDefault();
                    handleStop();
                  }
                : undefined
            }
          >
            {running ? "Stop" : state.phase === "idle" ? "Run" : "Run again"}
          </button>
        </div>
      </form>

      {state.phase === "idle" ? (
        <p className="small muted">
          The cheap model shortens your prompt, the smart model answers it briefly, and the cheap
          model writes the answer out in full. You see every step.
        </p>
      ) : (
        <>
          <ol className="steps">
            {state.steps.map((step, index) => {
              const facts = formatStepFacts(step, nowMs);
              const showOutput = step.status === "live" || step.text.length > 0;
              return (
                <li className={stepClassName(step)} key={step.key}>
                  <span className="n" aria-hidden="true">
                    {index + 1}
                  </span>
                  <div>
                    <div className="head">
                      <h2>{stepHeading(step)}</h2>
                      <span className="facts">{facts}</span>
                    </div>

                    {showOutput && (
                      <div className="out">
                        {step.text}
                        {step.status === "live" && <span className="caret" aria-hidden="true" />}
                      </div>
                    )}

                    {step.status === "done" && step.note === "kept_original" && (
                      <p className="small muted step-note">
                        Not shorter, so your original prompt was used.
                      </p>
                    )}

                    {step.status === "failed" && (
                      <>
                        <p
                          className="out error"
                          role="alert"
                          tabIndex={-1}
                          ref={(el) => {
                            errorRefs.current[index] = el;
                          }}
                        >
                          {step.errorMessage}
                        </p>
                        {step.errorReason === "not_connected" && step.account && (
                          <div className="bar small step-actions">
                            <button
                              type="button"
                              className="btn"
                              onClick={() => onConnect(step.account!)}
                            >
                              {PROVIDER_META[step.account].connectLabel}
                            </button>
                          </div>
                        )}
                      </>
                    )}

                    {step.key === "expand" && step.status === "done" && step.text && (
                      <div className="bar small step-actions">
                        <button
                          type="button"
                          className="link"
                          onClick={() => void handleCopyAnswer(step.text)}
                        >
                          {copied ? "Copied" : "Copy answer"}
                        </button>
                      </div>
                    )}

                    {step.sent && (
                      <details>
                        <summary>What was sent</summary>
                        {step.account === "codex" && (
                          <p className="small muted step-note">
                            Codex adds its own instructions, which ZipThink cannot show. They are
                            included in the token count.
                          </p>
                        )}
                        {step.sent.instructions && (
                          <>
                            <p className="small muted step-note">Instructions</p>
                            <pre>{step.sent.instructions}</pre>
                          </>
                        )}
                        <p className="small muted step-note">Input</p>
                        <pre>{step.sent.input}</pre>
                      </details>
                    )}
                  </div>
                </li>
              );
            })}
          </ol>

          {state.phase === "done" && smartUsage && (
            <p className="small muted">
              Smart model: {smartUsage.input_tokens.toLocaleString()} tokens read,{" "}
              {smartUsage.output_tokens.toLocaleString()} written.
            </p>
          )}
        </>
      )}
    </>
  );
}
