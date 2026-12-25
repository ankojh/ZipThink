// What the events of an Anthropic answer add to the page.

import type { SseEvent } from "@zipthink/client";

export interface Heard {
  /** Answer text to append. */
  text: string;
  stopReason?: string;
  /** The terminal event arrived. */
  stopped: boolean;
  /** The provider sent an error event. */
  failed: boolean;
}

interface Data {
  type?: string;
  delta?: { type?: string; text?: unknown; stop_reason?: unknown };
}

/** What one batch of events added. */
export function read(events: SseEvent[]): Heard {
  const heard: Heard = { text: "", stopped: false, failed: false };
  for (const { data } of events) {
    let event: Data = {};
    try {
      event = (JSON.parse(data) as Data | null) ?? {};
    } catch {
      // Not an event of the answer.
    }
    if (event.type === "content_block_delta" && event.delta?.type === "text_delta") {
      if (typeof event.delta.text === "string") heard.text += event.delta.text;
    }
    if (event.type === "message_delta" && typeof event.delta?.stop_reason === "string") {
      heard.stopReason = event.delta.stop_reason;
    }
    if (event.type === "message_stop") heard.stopped = true;
    if (event.type === "error") heard.failed = true;
  }
  return heard;
}
