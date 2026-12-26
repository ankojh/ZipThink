import { useState } from "react";

import type { Trace } from "../traces/types";
import { ChangeList } from "./ChangeList";
import { ANSWERS, Explanation } from "./Explanation";
import { StagePanel } from "./StagePanel";

const DECISIONS = {
  not_made: "Not made: nothing here judged the answer.",
  accepted: "Accepted.",
  rejected: "Rejected. A candidate that was not captured or was discarded cannot be shown.",
};

/** The four stages of one run, and why each edit was made. */
export function TraceDetail({ trace }: { trace: Trace }) {
  const record = trace.changes;
  const [selected, setSelected] = useState<string | null>(null);
  const change = record?.changes.find((item) => item.id === selected);
  // Evidence is marked with whichever edit is selected, and without one.
  const evidence = (record?.changes ?? [])
    .flatMap((item) => item.sources)
    .filter((source) => source.role === "evidence");
  const wanted = [
    ...(change?.sources.filter((source) => source.role !== "evidence") ?? []),
    ...evidence,
  ];
  const stage = { traceId: trace.trace_id };
  return (
    <>
      <h2>What happened</h2>
      <Explanation trace={trace} />
      {record && <ChangeList record={record} selected={selected} select={setSelected} />}
      <div className="stages">
        <StagePanel
          {...stage}
          stage="request"
          title="Original request"
          status="What the client asked."
          capture={trace.capture.request}
          wanted={wanted}
        />
        <StagePanel
          {...stage}
          stage="sent"
          title="Sent context"
          status={
            !record
              ? "Not recorded."
              : record.sent === "original"
                ? "Sent as it came: the same as the original request."
                : "Shortened before sending."
          }
          capture={trace.capture.sent}
        />
        <StagePanel
          {...stage}
          stage="decision"
          title="Validated decision"
          status={record ? DECISIONS[record.decision] : "Not recorded."}
          capture={trace.capture.decision}
        />
        <StagePanel
          {...stage}
          stage="response"
          title="Delivered answer"
          status={record ? `${ANSWERS[record.answer]}.` : "Not recorded."}
          capture={trace.capture.response}
        />
      </div>
    </>
  );
}
