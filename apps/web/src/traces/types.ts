// The shapes of the trace routes, named for these pages. They are generated from
// the contract. Amounts are whole nanodollars, and `null` means not known, never zero.

import type { ContentStage, Schemas } from "@zipthink/client";

export type Delivery = Schemas["Delivery"];
export type TaskOutcome = Schemas["TaskOutcome"];
export type Costs = Schemas["Costs"];
export type Run = Schemas["TraceSummary"];
export type RunPage = Schemas["TracePage"];
export type Measure = Schemas["Measure"];
export type Usage = Schemas["Usage"];
export type Attempt = Schemas["Attempt"];
export type Step = Schemas["Step"];
/** What was done to the run: positions and codes, never content. */
export type ChangeRecord = Schemas["ChangeRecord"];
export type Change = ChangeRecord["changes"][number];
/** One range of one block of the original request. */
export type SourceRange = Change["sources"][number];
export type Trace = Schemas["TraceDetail"];
export type CaptureState = Trace["capture"]["request"];
export type Stage = ContentStage;
/** A page of `GET /traces/{id}/content`. Ranges are UTF-8 bytes of `text`. */
export type ContentPage = Schemas["ContentPage"];
