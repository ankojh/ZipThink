# Delivery and release checks

Use the [ticket index](INDEX.md) to assign work. The longest dependency chain has 30 tickets if each ticket has the same duration. The index shows one such chain and every parallel wave. The controlling path goes through the runtime, gateway, frozen comparisons, independent transformations, combined runtime, web app, compatibility checks, failure tests and promotion. Actual time estimates can change that path.

## Release demonstrations

| Release | Work that can run in parallel | Required demonstration | Safe return |
|---|---|---|---|
| 1 · Foundation | A03 policy, A04 capability data and A05 fixtures follow A02. | Start from a clean checkout. Build Rust and the web app. Initialize a mock project twice. Diagnose a missing key offline. Reject an invalid override. | Restore prior lockfiles and the last valid configuration. |
| 2 · Observable gateway | B02 transport, C01 storage and C02 prices can proceed together. H01 follows B01. | Start the app, sign in and use the mock Claude route. Check native text, an interrupted stream and a tool round trip. Compare CLI and web totals. Test missing usage, capture deletion and no-storage. | Disable the affected connection. Keep the mock and direct supported routes available. |
| 3 · Evaluation | Prepare review rules alongside replay fixtures. H03 uses D06 results. | Run direct, brevity and cheap-only against frozen cases. Cancel a job. Resume the web view. Confirm no real tool calls. Reject the cheaper example with worse quality. | Stop new jobs and retain permitted reports. |
| 4 · Independent stages | E01–E08 and F01–F07 can proceed separately after common prerequisites. F07 also needs E02. | Run both CI cases through input only, output only, deterministic rendering, assisted rendering and agent output. Demonstrate exact restoration, bounded repair and rejection of false completion. | Disable the failing stage. Keep direct delivery and offline tests. |
| 5 · Combined operation | H04 trace detail and H05 policy history follow G04. | From the browser, preview a mock request, run both stages, inspect four views, compare results, switch bypass on and restore a revision. Simulate an approval for the test only. | Keep live optimization locked until J05. Revoke a draft or use direct mode. |
| 6 · Integration | I01, I02 and I08 can start after G03 and their account dependencies. I05 and I06 follow I03. | Run three protocol conformance suites, local-only inference, embedded Rust, TypeScript and a repeated handoff. Replay events into a reference consumer. List every unverified live integration. | Downgrade failing rows. Disable the bridge without stopping requests. |
| 7 · Production | Start J02 after the combined runtime. J01 uses the access and continuation contracts. J03 and J04 converge at J05. | Install packaged assets, run two isolated projects under load, interrupt a charged call, restore data, revoke access and exercise promotion and automatic rollback. | Block new optional calls, preserve exposure, drain work and restore compatible service and data. |

## Coverage map

| Workstream | Tickets | Completion evidence |
|---|---|---|
| A · Contracts and runtime | A01–A06 | Reproducible workspace, typed contracts, policy examples, capability registry, mock and CLI |
| B · Native gateway | B01–B06 | Protected local access, exact Messages transport, native events, errors, tools and cancellation |
| C · Accounting and privacy | C01–C06 | Scoped records, dated prices, reservations, capture deletion, traces and allowance windows |
| D · Evaluation | D01–D06 | Frozen cases, replay, capped trials, independent baselines, scorecards and matched reports |
| E · Input | E01–E08 | Protected spans, recoverable sources, deterministic and model-assisted cleanup, independent verification |
| F · Output | F01–F07 | Task contracts, compact answers, templates, checked expansion, artifacts and agent delivery |
| G · Combined and adaptive | G01–G04 | Cache-aware projections, bounded execution, explanations, preview and bypass |
| H · Web app and controls | H01–H07 | Setup, sessions, comparisons, review, diffs, revision history, privacy, playground and rollback |
| I · Integrations | I01–I08 | Chat Completions, Responses, local model, SDKs, Pip bridge, transfer tests and compatibility evidence |
| J · Production | J01–J06 | Identity, load limits, telemetry, resilience, promotion and distribution |
| Optional studies | R01–R04 | Format, routing, memory and evidence studies with independent outcomes |

## Proposed promotion rules

Evaluate every workload, model pair, policy and protocol combination separately. A passing mock validates the gate implementation only. Do not promote a live policy on mock results. Use direct execution for authorized traffic when an optimization is ineligible.

| Check | Proposed acceptance rule | Evidence owners |
|---|---|---|
| Critical invariants | Zero observed changes to permissions or executable content, cross-scope disclosure or invented actions. One violation fails the candidate. | B06, C04, D05, E06, F06, J04 |
| Success | Candidate success minus direct success is at least −2 percentage points. Require adequate sample size and a lower confidence bound at or above the limit. | D04–D06, J05 |
| Metered economics | At least 20% less total cost per successful task. Require comparable positive baseline and sufficient evidence. Mark unknown charges inconclusive. | C02, C03, D06, J05 |
| Response time | Meet the configured absolute latency budget and the proposed p95 ratio of at most 1.2 to direct. Report first useful and total time. | B05, D06, J02, J05 |
| Operability | Pass overload, disconnect, bounded recovery, bypass, backup, deletion, isolation and rollback drills. | B03, E07, G04, J01–J05 |
| Compatibility | The endpoint, client, version and feature combination has current evidence for the proposed operation. | A04, I07, J05 |
| Subscription or local | Approve a distinct throughput or resource target before a study. Leave economics inconclusive without one. | C06, D06, I08, J05 |

### Study procedure

1. Freeze the task population, eligibility rules, primary endpoint, confidence level, sample target, exclusions and cost ceiling before opening the held-out set. Estimate sample size from independent pilot discordance and the two-point margin. Use a documented power calculation. A small test run cannot prove equivalence.
2. Pair by case, repeat and environment. Counterbalance order. Report warm-up costs. Retain failures. Keep model substitution and changed effort separate. Compare direct, brevity, cheap-only, local cleanup, assisted input, template output, expanded output, combined, adaptive and handoff arms as applicable.
3. Use matched success differences and a documented interval suitable for paired binary outcomes. Account for repeated cases by clustering related trials. For cost and p95, use paired cluster resampling with a fixed seed, for example 10,000 draws and a 95% interval. Report undefined draws. Do not treat a degenerate resample as proof of zero risk.
4. For a conservative decision, require the savings lower bound and latency upper bound to meet their limits. If data are sparse, incomplete, mismatched or uncertain, retain compare mode. Preselect comparisons or account for multiple selections. Never tune a policy on its release set.
5. Store the suite digest, code version, model snapshots, price data, cache condition, cell order, rubric, raw counts, intervals, approval and expiry. Invalidate the approval when material inputs change. Never pool a failing workload with a stronger one.
6. Start with a small deterministic cohort of approved tasks. Advance only after the recorded observation window and sample requirement. Stop new optimized work on a critical error. On cost or latency regression, pause expansion and return the affected cohort to direct when permitted. Check a safe rollback before resuming.

The research targets of 50% lower cost per success and 80% fewer visible main-model output tokens are separate hypotheses. Report a negative result when appropriate. Neither target is a measured benefit.
