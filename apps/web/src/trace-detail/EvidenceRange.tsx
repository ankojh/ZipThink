// Captured text as inert text, with the selected places marked. Only a window of
// it is drawn, so a long log costs no more than a short one.

import { useState } from "react";

import type { ContentPage, SourceRange } from "../traces/types";

/** Rows drawn at once, and the most characters in one. */
const ROWS = 200;
const WIDTH = 200;

interface Mark {
  start: number;
  end: number;
  source: SourceRange;
}

/**
 * The string index of a UTF-8 byte offset, or `undefined` if the offset is
 * outside the text or inside a character.
 */
export function stringIndex(bytes: Uint8Array, offset: number): number | undefined {
  if (offset > bytes.length) return undefined;
  try {
    const decoder = new TextDecoder("utf-8", { fatal: true, ignoreBOM: true });
    return decoder.decode(bytes.subarray(0, offset)).length;
  } catch {
    return undefined;
  }
}

/** The pages as one text, with the places of the `wanted` sources in it. */
export function marked(pages: ContentPage[], wanted: SourceRange[]) {
  let text = "";
  const marks: Mark[] = [];
  for (const page of pages) {
    const bytes = new TextEncoder().encode(page.text);
    for (const range of page.ranges) {
      const source = wanted.find((item) => item.id === range.source);
      if (!source) continue;
      const start = stringIndex(bytes, range.start);
      const end = stringIndex(bytes, range.end);
      if (start === undefined || end === undefined) continue;
      marks.push({ start: text.length + start, end: text.length + end, source });
    }
    text += page.text;
  }
  marks.sort((a, b) => a.start - b.start);
  return { text, marks };
}

/** Where each row begins: after a newline, or when a line is too long for one. */
function rowStarts(text: string): number[] {
  const starts = [0];
  let from = 0;
  while (from < text.length) {
    const newline = text.indexOf("\n", from);
    let next = newline < 0 ? text.length : newline + 1;
    if (next - from > WIDTH) {
      next = from + WIDTH;
      // Not between the halves of one character.
      if ((text.charCodeAt(next) & 0xfc00) === 0xdc00) next -= 1;
    }
    if (next < text.length) starts.push(next);
    from = next;
  }
  return starts;
}

export function EvidenceRange({
  pages,
  wanted,
  label,
}: {
  pages: ContentPage[];
  wanted: SourceRange[];
  label: string;
}) {
  const { text, marks } = marked(pages, wanted);
  const starts = rowStarts(text);
  // The window follows the selection until the reader moves it.
  const selection = wanted.map((source) => source.id).join();
  const [moved, setMoved] = useState<{ selection: string; top: number }>();
  const first = marks[0]?.start;
  const found = first === undefined ? 0 : starts.findLastIndex((start) => start <= first);
  const top = moved?.selection === selection ? moved.top : Math.max(found - 3, 0);
  const move = (to: number) => setMoved({ selection, top: to });

  const from = starts[top] ?? 0;
  const to = starts[top + ROWS] ?? text.length;
  const pieces = [];
  let at = from;
  for (const mark of marks) {
    const start = Math.max(mark.start, at);
    const end = Math.min(mark.end, to);
    if (start >= end) continue;
    pieces.push(text.slice(at, start));
    pieces.push(
      <mark key={start} className={mark.source.role} data-source={mark.source.id}>
        {text.slice(start, end)}
      </mark>,
    );
    at = end;
  }
  pieces.push(text.slice(at, to));

  return (
    <>
      {starts.length > ROWS && (
        <p className="pages hint">
          <button type="button" disabled={top === 0} onClick={() => move(Math.max(top - ROWS, 0))}>
            Earlier lines
          </button>
          <button
            type="button"
            disabled={top + ROWS >= starts.length}
            onClick={() => move(top + ROWS)}
          >
            Later lines
          </button>
          <span>
            Rows {top + 1} to {Math.min(top + ROWS, starts.length)} of {starts.length}
          </span>
        </p>
      )}
      <pre className="raw" tabIndex={0} role="group" aria-label={label} key={`${selection}-${top}`}>
        {pieces}
      </pre>
    </>
  );
}
