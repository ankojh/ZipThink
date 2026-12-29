// Blind review. It imports nothing about experiments or reports and links to
// none. Task and answer are untrusted text, rendered only as text.

import { BypassLine } from "../app/bypass";
import { useEffect, useRef, useState, type FormEvent } from "react";

import { ZipThinkError, type Schemas } from "@zipthink/client";
import "../app/desk.css";
import { Page } from "../app/Page";
import { Mark } from "../home/Mark";
import "../home/home.css";
import { QueryStatus } from "../app/QueryStatus";
import { useSession } from "../app/SessionProvider";
import { useQuery } from "../app/query";
import { Link } from "../app/router";
import type { Item, Part, Queue } from "./types";

const LABELS = [
  ["pass", "Yes"],
  ["fail", "No"],
  ["inconclusive", "Cannot tell"],
] as const;

export function ReviewPage() {
  return (
    <div className="zt-desk">
      <header>
        <span className="brand">
          <Mark />
          ZipThink review
        </span>
        <Link href="/setup">Leave review</Link>
      </header>
      <BypassLine />
      <main>
        <Page title="Blind review">
          <Assignments />
        </Page>
      </main>
    </div>
  );
}

function Assignments() {
  const { api } = useSession();
  const queue = useQuery<Queue>(
    "blind-reviews",
    (signal) => api.listReviews({ signal }),
    { fresh: true },
  );
  if (!queue.data) return <QueryStatus error={queue.error} retry={queue.reload} />;
  const { items, open } = queue.data;
  return (
    <>
      <p>
        {open === 0
          ? "Nothing is waiting for your review."
          : `${open} assignments waiting; ${items.length} shown.`}
      </p>
      <button type="button" onClick={queue.reload}>
        Reload assignments
      </button>
      {items.map((item, index) => (
        <Assignment key={`${item.id} ${item.version}`} item={item} number={index + 1} />
      ))}
    </>
  );
}

function partText(part: Part): [string, string] {
  switch (part.kind) {
    case "attachment":
      return [`Attachment ${part.name}`, part.text ?? ""];
    case "tool_call":
      return [`Tool call ${part.name}`, part.arguments ?? ""];
    case "tool_result":
      return [part.is_error ? "Tool error" : "Tool result", part.content ?? ""];
    default:
      return ["", part.text ?? ""];
  }
}

function Assignment({ item, number }: { item: Item; number: number }) {
  const { api } = useSession();
  const [labels, setLabels] = useState<Schemas["ReviewSubmission"]["labels"]>({});
  const [state, setState] = useState<"open" | "sending" | "recorded">("open");
  const [problem, setProblem] = useState<string>();
  const sending = useRef(false);
  const done = useRef<HTMLParagraphElement>(null);
  useEffect(() => {
    if (state === "recorded") done.current?.focus();
  }, [state]);

  const submit = async (event: FormEvent) => {
    event.preventDefault();
    if (sending.current) return;
    sending.current = true;
    setState("sending");
    setProblem(undefined);
    try {
      await api.submitReview(item.id, { version: item.version, labels });
      setState("recorded");
    } catch (error) {
      setState("open");
      setProblem(
        error instanceof ZipThinkError && error.code === "conflict"
          ? "This assignment changed meanwhile. Reload the assignments."
          : "The review was not confirmed. Check the gateway and submit again.",
      );
    } finally {
      sending.current = false;
    }
  };

  const title = `Assignment ${number}`;
  if (state === "recorded") {
    return (
      <section aria-label={title}>
        <h2>{title}</h2>
        <p ref={done} tabIndex={-1} role="status" className="notice">
          Your review was recorded.
        </p>
      </section>
    );
  }
  const answered = item.rubric.every((check) => labels[check.id]);
  return (
    <section aria-label={title}>
      <h2>{title}</h2>
      {item.role === "adjudicator" && <p>Two reviewers differ. You decide these checks.</p>}
      <h3>Task</h3>
      {item.task.messages.map((message, i) =>
        message.parts.map((part, j) => {
          const [label, text] = partText(part);
          return (
            <div key={`${i} ${j}`}>
              <p className="hint">
                {message.role}
                {label && `: ${label}`}
              </p>
              <pre className="wrap">{text}</pre>
            </div>
          );
        }),
      )}
      <h3>Answer</h3>
      {item.answer === null ? (
        <p className="notice">
          The answer text is not stored, so it cannot be reviewed. It is kept only when content
          capture is on, and only until it expires.
        </p>
      ) : (
        <form onSubmit={submit}>
          <pre className="wrap">{item.answer}</pre>
          {item.rubric.map((check) => (
            <fieldset key={check.id}>
              <legend>
                {check.question} ({check.severity})
              </legend>
              {LABELS.map(([value, label]) => (
                <label key={value} className="choice">
                  <input
                    type="radio"
                    name={`${item.id} ${check.id}`}
                    checked={labels[check.id] === value}
                    onChange={() => setLabels({ ...labels, [check.id]: value })}
                  />
                  {label}
                </label>
              ))}
            </fieldset>
          ))}
          {problem && (
            <p role="alert" className="notice error">
              {problem}
            </p>
          )}
          <button type="submit" disabled={!answered || state === "sending"}>
            Submit review
          </button>
        </form>
      )}
    </section>
  );
}
