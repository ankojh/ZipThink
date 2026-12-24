// Server codes in plain words. A missing value always says why it is missing.

const WHY: Record<string, string> = {
  measures_no_savings: "offline and mock runs measure no savings",
  not_metered: "these runs are not billed per request",
  job_incomplete: "the job did not finish",
  no_baseline: "there is no direct arm to compare with",
  unmatched_trials: "some trials have no matched partner",
  unknown_charges: "some charges are unknown",
  missing_outcomes: "some results have no success or failure score yet",
  no_successes: "no task succeeded",
  zero_baseline: "the direct value is zero",
  unknown_latency: "some response times are unknown",
  too_large: "the number is too large to compute",
  too_few_families: "there are too few independent task families",
  too_many_invalid_draws: "too many resamples could not be computed",
  critical_failure: "a critical quality check failed",
  savings_below_target: "it saves less than the target",
  savings_uncertain: "the savings are not certain enough",
  quality_loss: "the quality check failed: success drops more than allowed",
  quality_uncertain: "the quality difference is not certain enough",
  degenerate_quality_interval: "the quality data varies too little to judge",
  latency_unknown: "the response time is unknown",
  latency_regression: "it is slower than allowed",
  latency_uncertain: "the response time difference is not certain enough",
  comparable: "comparable",
  model_change: "a different model",
  partial: "a trial of the pair did not finish",
  controls_differ: "the two requests differ in more than allowed",
  snapshot_differs: "the model snapshot differs",
  cache_differs: "the cache state differs",
  no_repeats: "cleanup found no exact repeats, so the original was sent",
  no_gain: "the shorter request would not have been smaller, so the original was sent",
  uncertain_measurement: "the size could not be measured for sure, so the original was sent",
  invariant_failed: "the change failed its own check, so the original was sent",
  unsupported_request: "the request cannot be read for this change, so the original was sent",
  no_query: "the request has no words to search for, so the original was sent",
  no_match: "no passage matched the request, so the original was sent",
  nothing_to_select: "nothing may be left out, so the original was sent",
  nothing_omitted: "every passage was needed, so the original was sent",
  missing_reference: "a reference has no target, so the original was sent",
  ambiguous_reference: "a reference has two targets, so the original was sent",
  uncertain_reference: "a reference is unclear, so the original was sent",
  over_limit: "the best evidence does not fit the maximum, so the original was sent",
  floor_unreachable: "too little could be kept under the maximum, so the original was sent",
  helper_not_configured: "no helper model is configured",
  helper_unpriced: "there is no current price for the helper",
  no_extra_calls: "the policy allows no extra calls",
  policy_observes: "the policy mode is observe, which makes no helper call",
  encoder_changed: "the encoder changed since the job was made, so the original was sent",
  main_not_reserved: "the cap cannot hold the main call, so no helper was called",
  helper_not_sent: "the helper request never left, so the original was sent",
  helper_failed: "the helper call failed, so the original was sent",
  helper_timeout: "the helper took too long, so the original was sent",
  destination_denied: "a source may not be sent to the helper, so the original was sent",
  local_only: "nothing may leave this machine, so the original was sent",
  request_too_short: "the request is too short for a helper to pay off",
  too_many_sources: "there are too many passages for one brief, so the original was sent",
  reply_too_large: "the helper's reply is too large, so the original was sent",
  reply_malformed: "the helper's reply cannot be read, so the original was sent",
  several_sources: "an item of the brief cites several passages, so the original was sent",
  unknown_source: "the brief cites a source that does not exist, so the original was sent",
  out_of_order: "the brief moves sources out of order, so the original was sent",
  duplicate_clause: "the brief repeats an item, so the original was sent",
  missing_source: "the brief leaves a passage out, so the original was sent",
};

export const why = (code: string | null) =>
  code ? (WHY[code] ?? code.replaceAll("_", " ")) : "no reason was given";

export const unavailable = (code: string | null) => `Not available: ${why(code)}`;

/** A server dollar string, padded to nanodollars. No arithmetic. */
export function usd(text: string): string {
  const [whole, part = ""] = text.split(".");
  return `$${whole}.${part.padEnd(9, "0")}`;
}

