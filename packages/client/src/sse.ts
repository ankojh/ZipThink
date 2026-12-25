// Server-sent events, read across any chunk borders.

import { ZipThinkError } from "./errors.js";

export interface SseEvent {
  /** `message` unless the server named it. */
  event: string;
  data: string;
  id?: string;
}

/** The most characters one unfinished event may hold. */
const MAX_EVENT = 4 * 1024 * 1024;

export class SseDecoder {
  #buffer = "";
  #data: string[] = [];
  #event = "";
  #id: string | undefined;
  #size = 0;

  constructor(private readonly maxEventSize = MAX_EVENT) {}

  /** Takes decoded text in pieces and returns the events that it completed. */
  push(text: string): SseEvent[] {
    this.#buffer += text;
    // A final CR may be half of a CRLF.
    const held = this.#buffer.endsWith("\r") ? "\r" : "";
    const lines = this.#buffer.slice(0, this.#buffer.length - held.length).split(/\r\n|\r|\n/);
    this.#buffer = lines.pop()! + held;
    const events: SseEvent[] = [];
    for (const line of lines) this.#line(line, events);
    if (this.#size + this.#buffer.length > this.maxEventSize) {
      throw new ZipThinkError("failed", { code: "too_large" });
    }
    return events;
  }

  #line(line: string, events: SseEvent[]): void {
    if (line === "") {
      if (this.#data.length > 0) {
        const id = this.#id;
        events.push({ event: this.#event || "message", data: this.#data.join("\n"), ...(id !== undefined && { id }) });
      }
      this.#data = [];
      this.#event = "";
      this.#id = undefined;
      this.#size = 0;
      return;
    }
    const colon = line.indexOf(":");
    // A line that starts with a colon is a comment.
    if (colon === 0) return;
    const name = colon < 0 ? line : line.slice(0, colon);
    const value = colon < 0 ? "" : line.slice(line[colon + 1] === " " ? colon + 2 : colon + 1);
    if (name === "data") {
      this.#data.push(value);
      this.#size += value.length + 1;
      if (this.#size > this.maxEventSize) throw new ZipThinkError("failed", { code: "too_large" });
    } else if (name === "event") this.#event = value;
    else if (name === "id") this.#id = value;
  }
}

/** Whether an event ends a provider's answer, in any of the three native protocols. */
export function endsAnswer({ data }: SseEvent): boolean {
  if (data === "[DONE]") return true;
  try {
    const { type } = JSON.parse(data) as { type?: unknown };
    return (
      type === "message_stop" ||
      type === "error" ||
      type === "response.completed" ||
      type === "response.incomplete" ||
      type === "response.failed"
    );
  } catch {
    return false;
  }
}

export interface SseOptions {
  /** If given, a stream that ends before such an event throws `truncated`. */
  isTerminal?: (event: SseEvent) => boolean;
  maxEventSize?: number;
}

/**
 * The events of one stream, in the batches that arrived together. Stops after a
 * terminal event. Leaving the loop early cancels the stream. A read that fails
 * throws what the stream threw.
 */
export async function* sseBatches(
  body: ReadableStream<Uint8Array>,
  { isTerminal, maxEventSize }: SseOptions = {},
): AsyncGenerator<SseEvent[], void, undefined> {
  const reader = body.getReader();
  const text = new TextDecoder();
  const events = new SseDecoder(maxEventSize);
  try {
    for (;;) {
      const { done, value } = await reader.read();
      // The last decode flushes what a split character left.
      const batch = events.push(done ? text.decode() : text.decode(value, { stream: true }));
      const end = isTerminal ? batch.findIndex(isTerminal) : -1;
      if (end >= 0) return yield batch.slice(0, end + 1);
      if (batch.length > 0) yield batch;
      if (done) break;
    }
    if (isTerminal) throw new ZipThinkError("truncated");
  } finally {
    void reader.cancel().catch(() => {});
  }
}

/** `sseBatches`, one event at a time. Use it on `response.body` of a native run. */
export async function* decodeSse(
  body: ReadableStream<Uint8Array>,
  options?: SseOptions,
): AsyncGenerator<SseEvent, void, undefined> {
  for await (const batch of sseBatches(body, options)) yield* batch;
}
