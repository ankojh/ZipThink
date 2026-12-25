// The provider's server-sent events, read across any chunk borders.

export interface Heard {
  /** Answer text to append. */
  text: string;
  stopReason?: string;
  /** The terminal event arrived. */
  stopped: boolean;
  /** The provider sent an error event. */
  failed: boolean;
}

interface Event {
  type?: string;
  delta?: { type?: string; text?: unknown; stop_reason?: unknown };
}

/** Returns a reader that takes decoded text in pieces and says what each one added. */
export function answerReader(): (piece: string) => Heard {
  let buffer = "";
  let data: string[] = [];
  return (piece) => {
    const heard: Heard = { text: "", stopped: false, failed: false };
    buffer += piece;
    // The last part is an unfinished line.
    const lines = buffer.split("\n");
    buffer = lines.pop() ?? "";
    for (let line of lines) {
      if (line.endsWith("\r")) line = line.slice(0, -1);
      if (line.startsWith("data:")) data.push(line.slice(line[5] === " " ? 6 : 5));
      if (line !== "" || data.length === 0) continue;
      let event: Event = {};
      try {
        event = (JSON.parse(data.join("\n")) as Event | null) ?? {};
      } catch {
        // Not an event of the answer.
      }
      data = [];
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
  };
}
