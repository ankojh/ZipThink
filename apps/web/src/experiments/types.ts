// The comparison API, named for these pages. Generated from the contract, whose
// report schema is `contracts/v1/report.schema.json`.

import type { Schemas } from "@zipthink/client";

export type Mode = Schemas["JobMode"];
export type Suite = Schemas["Suite"];
export type VariantInfo = Schemas["Variant"];
export type Catalog = Schemas["SuiteCatalog"];
export type JobState = Schemas["JobState"];
export type CellState = Schemas["CellState"];
export type Cell = Schemas["Cell"];
/** Dollars as the server wrote them. */
export type Exposure = Schemas["Exposure"];
export type Status = Schemas["Comparison"];
export type JobEvent = Schemas["ComparisonEvent"];
export type Report = Schemas["Report"];
export type Spend = Report["policy_spend"];
export type Arm = Report["arms"][number];
export type Group = Report["groups"][number];
export type Trial = Report["trials"][number];
export type Quotient = Arm["cost_per_success_usd"];
export type Exact = NonNullable<Quotient["value"]>;
export type Latency = Arm["first_useful"];
export type Interval = Group["uncertainty"]["savings_percent"];
