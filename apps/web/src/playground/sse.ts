// What the events of a Responses answer add to the page.

import type { SseEvent } from "@zipthink/client";

export interface Heard {
  /** Answer text to append. */
  text: string;
  /** Why the provider ended the answer early. */
  stopReason?: string;
  /** The model wrote a refusal in place of an answer. */
  refused: boolean;
  /** The terminal event arrived. */
  stopped: boolean;
  /** The provider sent an error event. */
  failed: boolean;
}

interface Data {
  type?: string;
  delta?: unknown;
  response?: { incomplete_details?: { reason?: unknown } | null };
}

/** What one batch of events added. */
export function read(events: SseEvent[]): Heard {
  const heard: Heard = { text: "", refused: false, stopped: false, failed: false };
  for (const { data } of events) {
    let event: Data = {};
    try {
      event = (JSON.parse(data) as Data | null) ?? {};
    } catch {
      // Not an event of the answer.
    }
    switch (event.type) {
      case "response.output_text.delta":
        if (typeof event.delta === "string") heard.text += event.delta;
        break;
      case "response.refusal.delta":
        heard.refused = true;
        break;
      case "response.incomplete": {
        const reason = event.response?.incomplete_details?.reason;
        heard.stopReason = typeof reason === "string" ? reason : "unknown";
        heard.stopped = true;
        break;
      }
      case "response.completed":
        heard.stopped = true;
        break;
      case "response.failed":
      case "error":
        heard.failed = true;
        break;
    }
  }
  return heard;
}
