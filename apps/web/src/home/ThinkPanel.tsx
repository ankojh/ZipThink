import {
  useCallback,
  useEffect,
  useId,
  useLayoutEffect,
  useMemo,
  useReducer,
  useRef,
  useState,
  type RefObject,
} from "react";

import { useSession } from "../app/SessionProvider";
import { PROVIDER_META, type AccountStatus, type ProviderId } from "./accounts";
import {
  buildModelOptions,
  createInitialRunState,
  describeThinkError,
  formatDurationMs,
  formatStepMeta,
  hasStepStarted,
  loadStoredModels,
  resolveModelSelection,
  saveStoredModels,
  stepVerb,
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
  onIdleChange?: (idle: boolean) => void;
}

const BOTTOM_THRESHOLD_PX = 80;
const PROMPT_FOLD_THRESHOLD_LINES = 9;
const STEP_FOLD_THRESHOLD_LINES = 18;

function isNearBottom(): boolean {
  const doc = document.documentElement;
  return doc.scrollHeight - (window.scrollY + window.innerHeight) <= BOTTOM_THRESHOLD_PX;
}

function isOutsideRect(rect: DOMRect, x: number, y: number): boolean {
  return x < rect.left || x > rect.right || y < rect.top || y > rect.bottom;
}

function prefersReducedMotion(): boolean {
  return (
    typeof window !== "undefined" &&
    typeof window.matchMedia === "function" &&
    window.matchMedia("(prefers-reduced-motion: reduce)").matches
  );
}

/** Measures whether an element's content exceeds `maxLines` rendered lines. */
function useLineOverflow(
  ref: RefObject<HTMLElement | null>,
  maxLines: number,
  active: boolean,
  contentKey: string,
): boolean {
  const [overflowing, setOverflowing] = useState(false);

  useLayoutEffect(() => {
    const el = ref.current;
    if (!active || !el) {
      setOverflowing(false);
      return;
    }

    const measure = () => {
      const style = window.getComputedStyle(el);
      const parsedLineHeight = parseFloat(style.lineHeight);
      const fontSize = parseFloat(style.fontSize) || 17;
      const lineHeight = Number.isFinite(parsedLineHeight) ? parsedLineHeight : fontSize * 1.5;
      const threshold = Math.ceil(lineHeight * maxLines) + 2;
      setOverflowing(el.scrollHeight > threshold);
    };

    measure();

    if (typeof ResizeObserver === "undefined") return;
    const observer = new ResizeObserver(measure);
    observer.observe(el);
    return () => observer.disconnect();
  }, [ref, maxLines, active, contentKey]);

  return overflowing;
}

function modelName(step: ThinkStepState): string {
  return step.modelLabel ?? step.model ?? "Model";
}

function ArrowSvg() {
  return (
    <svg viewBox="0 0 16 16" aria-hidden="true">
      <path d="M2 8h12M9.500 3.500 14 8l-4.500 4.500" />
    </svg>
  );
}

/** Exact SVG taper geometry and gradient stops ported from the flow boards. */
function TaperSvg({ direction }: { direction: "in" | "out" }) {
  const idBase = useId();
  const desktopGradId = `${idBase}-d`;
  const mobileGradId = `${idBase}-m`;

  const stops =
    direction === "in" ? (
      <>
        <stop className="a" offset="0.00" />
        <stop className="a" offset="0.10" />
        <stop className="m1" offset="0.36" />
        <stop className="m2" offset="0.68" />
        <stop className="b" offset="0.97" />
      </>
    ) : (
      <>
        <stop className="b" offset="0.03" />
        <stop className="m2" offset="0.32" />
        <stop className="m1" offset="0.64" />
        <stop className="a" offset="0.90" />
        <stop className="a" offset="1.00" />
      </>
    );

  const desktopPath =
    direction === "in"
      ? "M0 0H760C760 82 630 50 630 132H130C130 50 0 82 0 0Z"
      : "M130 0H630C630 82 760 50 760 132H0C0 50 130 82 130 0Z";

  const mobilePath =
    direction === "in"
      ? "M0 0H362C362 87 329 53 329 140H33C33 53 0 87 0 0Z"
      : "M33 0H329C329 87 362 53 362 140H0C0 53 33 87 33 0Z";

  return (
    <>
      <svg
        className="taper-svg taper-desktop"
        viewBox="0 0 760 132"
        preserveAspectRatio="none"
        aria-hidden="true"
      >
        <defs>
          <linearGradient id={desktopGradId} x1="0" y1="0" x2="0" y2="1">
            {stops}
          </linearGradient>
        </defs>
        <path d={desktopPath} fill={`url(#${desktopGradId})`} />
      </svg>
      <svg
        className="taper-svg taper-mobile"
        viewBox="0 0 362 140"
        preserveAspectRatio="none"
        aria-hidden="true"
      >
        <defs>
          <linearGradient id={mobileGradId} x1="0" y1="0" x2="0" y2="1">
            {stops}
          </linearGradient>
        </defs>
        <path d={mobilePath} fill={`url(#${mobileGradId})`} />
      </svg>
    </>
  );
}

/**
 * Prompt sheet and continuous wide-narrow-wide 3-step run flow on `/`.
 * Renders model output strictly as plain text and keeps prompt/answers in memory only.
 */
export function ThinkPanel({
  accounts,
  accountError,
  visible,
  onConnect,
  onIdleChange,
}: ThinkPanelProps) {
  const { api } = useSession();
  const [prompt, setPrompt] = useState("");
  const [storedModels, setStoredModels] = useState<StoredModels>(() => loadStoredModels());
  const [state, dispatch] = useReducer(thinkReducer, undefined, createInitialRunState);
  const [nowMs, setNowMs] = useState(() => Date.now());
  const [copied, setCopied] = useState(false);
  const [sentStepIdx, setSentStepIdx] = useState<0 | 1 | 2 | null>(null);
  const [promptExpanded, setPromptExpanded] = useState(false);
  const [step0Expanded, setStep0Expanded] = useState(false);
  const [step1Expanded, setStep1Expanded] = useState(false);

  const dialogTitleId = useId();
  const flowRef = useRef<HTMLDivElement>(null);
  const headingRef = useRef<HTMLHeadingElement>(null);
  const textareaRef = useRef<HTMLTextAreaElement>(null);
  const step0TextRef = useRef<HTMLParagraphElement>(null);
  const step1TextRef = useRef<HTMLParagraphElement>(null);
  const dialogRef = useRef<HTMLDialogElement>(null);
  const sentTriggerRef = useRef<HTMLButtonElement | null>(null);
  const backdropPressRef = useRef(false);
  const runStartTopRef = useRef<number | null>(null);
  const prevVisibleRef = useRef(visible);
  const errorRefs = useRef<(HTMLDivElement | null)[]>([null, null, null]);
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
  const isIdle = state.phase === "idle";

  const step0 = state.steps[0];
  const step1 = state.steps[1];
  const step2 = state.steps[2];
  const showStep0 = hasStepStarted(step0);
  const showStep1 = hasStepStarted(step1);
  const showStep2 = hasStepStarted(step2);

  // Measure folding only after a run starts (prompt) or once a step stops streaming.
  const promptOverflow = useLineOverflow(textareaRef, PROMPT_FOLD_THRESHOLD_LINES, !isIdle, prompt);
  const step0Overflow = useLineOverflow(
    step0TextRef,
    STEP_FOLD_THRESHOLD_LINES,
    showStep0 && step0.status !== "live" && step0.text.length > 0,
    step0.text,
  );
  const step1Overflow = useLineOverflow(
    step1TextRef,
    STEP_FOLD_THRESHOLD_LINES,
    showStep1 && step1.status !== "live" && step1.text.length > 0,
    step1.text,
  );

  const promptFolded = !isIdle && promptOverflow && !promptExpanded;
  const step0Folded = showStep0 && step0.status !== "live" && step0Overflow && !step0Expanded;
  const step1Folded = showStep1 && step1.status !== "live" && step1Overflow && !step1Expanded;

  useLayoutEffect(() => {
    onIdleChange?.(isIdle);
  }, [isIdle, onIdleChange]);

  // Show the start of a folded prompt rather than leaving it scrolled to the caret.
  useLayoutEffect(() => {
    if (promptFolded && textareaRef.current) {
      textareaRef.current.scrollTop = 0;
    }
  }, [promptFolded]);

  // FLIP glide when the centered idle sheet moves up on Run (transform only).
  useLayoutEffect(() => {
    if (isIdle || runStartTopRef.current === null) return;
    const firstTop = runStartTopRef.current;
    runStartTopRef.current = null;
    const flowEl = flowRef.current;
    if (!flowEl || prefersReducedMotion() || typeof flowEl.animate !== "function") return;
    const lastTop = flowEl.getBoundingClientRect().top;
    const deltaY = firstTop - lastTop;
    if (Math.abs(deltaY) <= 1) return;
    flowEl.animate(
      [{ transform: `translateY(${deltaY}px)` }, { transform: "translateY(0)" }],
      { duration: 360, easing: "ease-out" },
    );
  }, [isIdle]);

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

  // Open/close native <dialog> for "What was sent".
  useEffect(() => {
    const dialog = dialogRef.current;
    if (!dialog) return;
    if (sentStepIdx !== null && !dialog.open) {
      dialog.showModal();
    } else if (sentStepIdx === null && dialog.open) {
      dialog.close();
    }
  }, [sentStepIdx]);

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

  const handleReset = useCallback(() => {
    abortRef.current?.abort();
    abortRef.current = null;
    cancelScheduledFlush();
    pendingDeltasRef.current = {};
    if (copiedTimerRef.current !== null) {
      clearTimeout(copiedTimerRef.current);
      copiedTimerRef.current = null;
    }
    runStartTopRef.current = null;
    setCopied(false);
    setSentStepIdx(null);
    setPromptExpanded(false);
    setStep0Expanded(false);
    setStep1Expanded(false);
    setPrompt("");
    dispatch({ type: "reset" });
    window.requestAnimationFrame(() => {
      textareaRef.current?.focus();
    });
  }, [cancelScheduledFlush]);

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

    if (phaseRef.current === "idle" && flowRef.current && !prefersReducedMotion()) {
      runStartTopRef.current = flowRef.current.getBoundingClientRect().top;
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
    setSentStepIdx(null);
    setPromptExpanded(false);
    setStep0Expanded(false);
    setStep1Expanded(false);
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
  }, [
    api,
    cancelScheduledFlush,
    cheapOption,
    flushDeltas,
    options,
    prompt,
    scheduleDeltaFlush,
    smartOption,
  ]);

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

  const openSentDialog = useCallback((idx: 0 | 1 | 2, trigger: HTMLButtonElement) => {
    sentTriggerRef.current = trigger;
    setSentStepIdx(idx);
  }, []);

  const handleDialogClose = useCallback(() => {
    backdropPressRef.current = false;
    setSentStepIdx(null);
    sentTriggerRef.current?.focus();
    sentTriggerRef.current = null;
  }, []);

  const handleDialogPointerDown = useCallback((event: React.PointerEvent<HTMLDialogElement>) => {
    const dialog = dialogRef.current;
    if (!dialog || event.target !== dialog) {
      backdropPressRef.current = false;
      return;
    }
    backdropPressRef.current = isOutsideRect(
      dialog.getBoundingClientRect(),
      event.clientX,
      event.clientY,
    );
  }, []);

  const handleDialogClick = useCallback((event: React.MouseEvent<HTMLDialogElement>) => {
    const dialog = dialogRef.current;
    const startedOnBackdrop = backdropPressRef.current;
    backdropPressRef.current = false;
    if (!dialog || !startedOnBackdrop || event.detail === 0 || event.target !== dialog) {
      return;
    }
    if (isOutsideRect(dialog.getBoundingClientRect(), event.clientX, event.clientY)) {
      dialog.close();
    }
  }, []);

  const meta0 = formatStepMeta(step0, nowMs);
  const meta1 = formatStepMeta(step1, nowMs);
  const meta2 = formatStepMeta(step2, nowMs);
  const sentStep = sentStepIdx !== null ? state.steps[sentStepIdx] : null;
  const endedAtStep0 = !showStep1 && (step0.status === "failed" || step0.status === "stopped");
  const endedAtStep1 = !showStep2 && (step1.status === "failed" || step1.status === "stopped");

  const promptTextareaClass = isIdle
    ? undefined
    : promptFolded
      ? "prompt-folded"
      : promptExpanded
        ? "prompt-expanded"
        : undefined;

  return (
    <>
      <h1
        ref={headingRef}
        tabIndex={-1}
        className={isIdle ? "title" : "sr-only"}
      >
        {isIdle ? "What do you want to know?" : "ZipThink"}
      </h1>

      {isIdle && (
        <p className="lede">
          A cheap model shortens your prompt, a smart one answers it, and the answer is written back
          out in full.
        </p>
      )}

      <div className="sr-only" aria-live="polite" aria-atomic="true">
        {state.announcement}
      </div>

      {accountError && (
        <p role="alert" className="trouble top-trouble">
          {accountError}
        </p>
      )}

      <div className="flow" ref={flowRef}>
        <form
          className={showStep0 ? "sheet open-below" : "sheet"}
          onSubmit={handleSubmit}
        >
          <label className="sr-only" htmlFor="zt-prompt">
            Your prompt
          </label>
          <div className={promptFolded ? "fold-area fold-sheet is-folded" : "fold-area fold-sheet"}>
            <textarea
              ref={textareaRef}
              id="zt-prompt"
              className={promptTextareaClass}
              rows={4}
              placeholder="Ask anything"
              value={prompt}
              readOnly={running}
              aria-describedby={state.formError ? "zt-form-error" : undefined}
              onChange={(e) => setPrompt(e.target.value)}
              onFocus={() => {
                if (!isIdle && !running && promptFolded) {
                  setPromptExpanded(true);
                }
              }}
              onKeyDown={handleTextareaKeyDown}
            />
          </div>
          {!isIdle && promptOverflow && (
            <button
              type="button"
              className="plain fold-toggle"
              aria-expanded={promptExpanded}
              onClick={() => setPromptExpanded((v) => !v)}
            >
              {promptExpanded ? "Show less" : "Show all"}
            </button>
          )}
          {state.formError && (
            <p id="zt-form-error" role="alert" className="trouble form-trouble">
              {state.formError}
            </p>
          )}
          <div className="row">
            <div className="path">
              <select
                className="chip"
                aria-label="Cheap model"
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
              <ArrowSvg />
              <select
                className="chip"
                aria-label="Smart model"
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
              {cheapOption && (
                <span className="back-to">
                  <ArrowSvg />
                  {cheapOption.label}
                </span>
              )}
            </div>
            <button
              type={running ? "button" : "submit"}
              className={running || !isIdle ? "go quiet end" : "go end"}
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
              {running ? "Stop" : isIdle ? "Run" : "Run again"}
            </button>
          </div>
        </form>

        {showStep0 && (
          <ol className="flow-steps">
            <li className="flow-step">
              <div className="taper">
                <TaperSvg direction="in" />
                <div className="did">
                  <h2>
                    <b>{modelName(step0)}</b> {stepVerb(step0)}
                  </h2>
                  {step0.status === "done" && step0.note === "kept_original" ? (
                    <span className="num">
                      {step0.ms !== null
                        ? `already short · ${formatDurationMs(step0.ms)}`
                        : "already short"}
                    </span>
                  ) : (
                    meta0 && <span className="num">{meta0}</span>
                  )}
                  {step0.sent && (
                    <button
                      type="button"
                      className="plain"
                      onClick={(e) => openSentDialog(0, e.currentTarget)}
                    >
                      What was sent
                    </button>
                  )}
                </div>
              </div>
              <section className={showStep1 ? "core core-top" : "core core-top ends"}>
                {step0.status === "failed" ? (
                  <>
                    {step0.text && (
                      <div className="fold-block">
                        <div className={step0Folded ? "fold-area fold-core is-folded" : "fold-area fold-core"}>
                          <p ref={step0TextRef} className={step0Folded ? "in step-folded" : "in"}>
                            {step0.text}
                          </p>
                        </div>
                        {step0Overflow && (
                          <button
                            type="button"
                            className="plain fold-toggle core-fold-toggle"
                            aria-expanded={step0Expanded}
                            onClick={() => setStep0Expanded((v) => !v)}
                          >
                            {step0Expanded ? "Show less" : "Show all"}
                          </button>
                        )}
                      </div>
                    )}
                    <div
                      className="trouble"
                      role="alert"
                      tabIndex={-1}
                      ref={(el) => {
                        errorRefs.current[0] = el;
                      }}
                    >
                      <p>
                        <b>{modelName(step0)} did not shorten.</b> {step0.errorMessage} The run
                        ended here.
                      </p>
                      {step0.errorReason === "not_connected" && step0.account && (
                        <div>
                          <button
                            type="button"
                            className="go"
                            onClick={() => onConnect(step0.account!)}
                          >
                            {PROVIDER_META[step0.account].connectLabel}
                          </button>
                        </div>
                      )}
                    </div>
                  </>
                ) : (
                  <div className="fold-block">
                    <div className={step0Folded ? "fold-area fold-core is-folded" : "fold-area fold-core"}>
                      <p
                        ref={step0TextRef}
                        className={
                          step0.status === "live"
                            ? "in live-text"
                            : step0Folded
                              ? "in step-folded"
                              : "in"
                        }
                      >
                        {step0.text}
                        {step0.status === "live" && <span className="caret" aria-hidden="true" />}
                      </p>
                    </div>
                    {step0.status !== "live" && step0Overflow && (
                      <button
                        type="button"
                        className="plain fold-toggle core-fold-toggle"
                        aria-expanded={step0Expanded}
                        onClick={() => setStep0Expanded((v) => !v)}
                      >
                        {step0Expanded ? "Show less" : "Show all"}
                      </button>
                    )}
                  </div>
                )}
                {endedAtStep0 && (
                  <div className="core-actions">
                    <button type="button" className="go quiet" onClick={handleReset}>
                      Ask something else
                    </button>
                  </div>
                )}
              </section>
            </li>

            {showStep1 && (
              <li className="flow-step">
                <section className={showStep2 ? "core core-bottom" : "core core-bottom ends"}>
                  {step1.status === "failed" ? (
                    <>
                      <h2 className="sr-only">
                        {modelName(step1)} {stepVerb(step1)}
                      </h2>
                      {step1.text && (
                        <div className="fold-block">
                          <div className={step1Folded ? "fold-area fold-core is-folded" : "fold-area fold-core"}>
                            <p ref={step1TextRef} className={step1Folded ? "back step-folded" : "back"}>
                              {step1.text}
                            </p>
                          </div>
                          {step1Overflow && (
                            <button
                              type="button"
                              className="plain fold-toggle core-fold-toggle"
                              aria-expanded={step1Expanded}
                              onClick={() => setStep1Expanded((v) => !v)}
                            >
                              {step1Expanded ? "Show less" : "Show all"}
                            </button>
                          )}
                        </div>
                      )}
                      <div
                        className="trouble"
                        role="alert"
                        tabIndex={-1}
                        ref={(el) => {
                          errorRefs.current[1] = el;
                        }}
                      >
                        <p>
                          <b>{modelName(step1)} did not answer.</b> {step1.errorMessage} The run
                          ended here.
                        </p>
                        {step1.errorReason === "not_connected" && step1.account && (
                          <div>
                            <button
                              type="button"
                              className="go"
                              onClick={() => onConnect(step1.account!)}
                            >
                              {PROVIDER_META[step1.account].connectLabel}
                            </button>
                          </div>
                        )}
                        {step1.sent && (
                          <div>
                            <button
                              type="button"
                              className="plain trouble-plain"
                              onClick={(e) => openSentDialog(1, e.currentTarget)}
                            >
                              What was sent
                            </button>
                          </div>
                        )}
                      </div>
                    </>
                  ) : step1.status === "live" && step1.text.length === 0 ? (
                    <div className="mind big">
                      <i className="orb live orb-big" aria-hidden="true" />
                      <h2>
                        <b>{modelName(step1)}</b> {stepVerb(step1)}
                        {meta1 ? ` · ${meta1}` : ""}
                      </h2>
                    </div>
                  ) : (
                    <>
                      <div className="mind">
                        <i
                          className={step1.status === "live" ? "orb live" : "orb"}
                          aria-hidden="true"
                        />
                        <div>
                          <h2>
                            <b>{modelName(step1)}</b> {stepVerb(step1)}
                          </h2>
                          {(meta1 || step1.sent) && (
                            <div className="meta">
                              {meta1 && <span>{meta1}</span>}
                              {step1.sent && (
                                <button
                                  type="button"
                                  className="plain"
                                  onClick={(e) => openSentDialog(1, e.currentTarget)}
                                >
                                  What was sent
                                </button>
                              )}
                            </div>
                          )}
                        </div>
                      </div>
                      {step1.text && (
                        <div className="fold-block">
                          <div className={step1Folded ? "fold-area fold-core is-folded" : "fold-area fold-core"}>
                            <p
                              ref={step1TextRef}
                              className={step1Folded ? "back step-folded" : "back"}
                            >
                              {step1.text}
                              {step1.status === "live" && (
                                <span className="caret" aria-hidden="true" />
                              )}
                            </p>
                          </div>
                          {step1.status !== "live" && step1Overflow && (
                            <button
                              type="button"
                              className="plain fold-toggle core-fold-toggle"
                              aria-expanded={step1Expanded}
                              onClick={() => setStep1Expanded((v) => !v)}
                            >
                              {step1Expanded ? "Show less" : "Show all"}
                            </button>
                          )}
                        </div>
                      )}
                    </>
                  )}
                  {endedAtStep1 && (
                    <div className="core-actions">
                      <button type="button" className="go quiet" onClick={handleReset}>
                        Ask something else
                      </button>
                    </div>
                  )}
                </section>
              </li>
            )}

            {showStep2 && (
              <li className="flow-step">
                <div className="taper">
                  <TaperSvg direction="out" />
                  <div className="did">
                    <h2>
                      <b>{modelName(step2)}</b> {stepVerb(step2)}
                    </h2>
                    {meta2 && <span className="num">{meta2}</span>}
                    {step2.sent && (
                      <button
                        type="button"
                        className="plain"
                        onClick={(e) => openSentDialog(2, e.currentTarget)}
                      >
                        What was sent
                      </button>
                    )}
                  </div>
                </div>
                <section className="sheet open-above">
                  {step2.status === "failed" ? (
                    <>
                      {step2.text && <p className="answer">{step2.text}</p>}
                      <div
                        className={step2.text ? "trouble answer-trouble" : "trouble"}
                        role="alert"
                        tabIndex={-1}
                        ref={(el) => {
                          errorRefs.current[2] = el;
                        }}
                      >
                        <p>
                          <b>{modelName(step2)} did not write it out.</b> {step2.errorMessage}
                        </p>
                        {step2.errorReason === "not_connected" && step2.account && (
                          <div>
                            <button
                              type="button"
                              className="go"
                              onClick={() => onConnect(step2.account!)}
                            >
                              {PROVIDER_META[step2.account].connectLabel}
                            </button>
                          </div>
                        )}
                      </div>
                      <div className="row after">
                        <button type="button" className="go quiet" onClick={handleReset}>
                          Ask something else
                        </button>
                      </div>
                    </>
                  ) : (
                    <>
                      {(step2.status === "live" || step2.text.length > 0) && (
                        <p className="answer">
                          {step2.text}
                          {step2.status === "live" && (
                            <span className="caret" aria-hidden="true" />
                          )}
                        </p>
                      )}
                      {step2.status !== "live" && (
                        <div className="row after">
                          {step2.text && step2.status === "done" && (
                            <button
                              type="button"
                              className="go"
                              onClick={() => void handleCopyAnswer(step2.text)}
                            >
                              {copied ? "Copied" : "Copy answer"}
                            </button>
                          )}
                          <button type="button" className="go quiet" onClick={handleReset}>
                            Ask something else
                          </button>
                        </div>
                      )}
                    </>
                  )}
                </section>
              </li>
            )}
          </ol>
        )}
      </div>

      <dialog
        ref={dialogRef}
        className="dialog"
        aria-labelledby={dialogTitleId}
        onClose={handleDialogClose}
        onPointerDown={handleDialogPointerDown}
        onClick={handleDialogClick}
      >
        {sentStep && sentStep.sent && (
          <>
            <h2 id={dialogTitleId}>Sent to {modelName(sentStep)}</h2>
            <div className="dialog-body">
              {sentStep.sent.instructions && (
                <div>
                  <h3>Instructions</h3>
                  <pre>{sentStep.sent.instructions}</pre>
                </div>
              )}
              <div>
                <h3>Input</h3>
                <pre>{sentStep.sent.input}</pre>
              </div>
              {sentStep.account === "codex" && (
                <p className="muted small">
                  Codex adds its own instructions, which ZipThink cannot show. They are included in
                  the token count.
                </p>
              )}
            </div>
            <div className="row dialog-actions">
              <button
                type="button"
                className="go"
                onClick={() => dialogRef.current?.close()}
              >
                Close
              </button>
            </div>
          </>
        )}
      </dialog>
    </>
  );
}
