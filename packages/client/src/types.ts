// Names for the answer types of the contract.

import type { components, operations } from "./generated/control.js";

export type Schemas = components["schemas"];
export type TraceQuery = NonNullable<operations["listTraces"]["parameters"]["query"]>;
export type ContentStage = operations["getTraceContent"]["parameters"]["query"]["stage"];
export type NativePath = "/v1/responses" | "/v1/chat/completions";
export type { components, operations, paths } from "./generated/control.js";
