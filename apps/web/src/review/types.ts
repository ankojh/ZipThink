// What a blind reviewer is sent (`GET /reviews`). Kept apart from the report
// types: it has no field that names a variant, model, price or job.

import type { Schemas } from "@zipthink/client";

export type Part = Schemas["ReviewPart"];
export type Item = Schemas["ReviewItem"];
export type Queue = Schemas["ReviewList"];
