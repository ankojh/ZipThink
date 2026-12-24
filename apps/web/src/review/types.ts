// What a blind reviewer is sent (`GET /reviews`). Kept apart from the report
// types: it has no field that names a variant, model, price or job.

export interface Part {
  kind: "text" | "attachment" | "tool_call" | "tool_result";
  text?: string;
  name?: string;
  arguments?: string;
  content?: string;
  is_error?: boolean;
}

export interface Item {
  id: string;
  role: "reviewer" | "adjudicator";
  version: number;
  task: { messages: { role: string; parts: Part[] }[] };
  answer: string | null;
  answer_status: "available" | "no_stored_text";
  rubric: { id: string; severity: string; question: string }[];
}

export interface Queue {
  items: Item[];
  open: number;
}
