# Proposed architecture and shared contracts

Use one Rust service with separate library crates. A local installation needs no separate web server, database service or queue. Keep the web client on the same origin. Use React, TypeScript and Vite for the interface. Embed the production assets in the service. Use the same runtime in the CLI, web app, jobs and SDK.

```mermaid
flowchart LR
  Browser[React web app] --> Server[Axum HTTP server]
  Apps[Native model clients] --> Server
  Server --> Engine[Rust runtime]
  CLI[CLI] --> Engine
  SDK[Embedded Rust SDK] --> Engine
  Jobs[Comparison workers] --> Engine
  Engine --> Policy[Policy and capability checks]
  Engine --> Stages[Context, decision and rendering]
  Engine --> Budget[Attempt coordinator and ledger]
  Budget --> Providers[Native, local and mock adapters]
  Engine --> Events[Scoped events and outcomes]
  Events --> Store[SQLite or request memory]
  Budget --> Store
  Events --> Export[Optional Pip export]
```

## Boundaries

| Layer | Owns | Must avoid |
|---|---|---|
| Rust core | IDs, policy, capability matching, types, traits and pure decisions | HTTP clients, database handles and browser code in the core |
| Runtime | Ordered stages, cancellation, accounting, retries and final delivery | Independent retry loops in providers, SDKs or jobs |
| Axum and Tokio | Authentication, routing, backpressure, local assets and shutdown | Buffering immediate streams or logging native bodies |
| Provider adapters | Exact native transport plus typed views, capability evidence, usage mapping | Flattening roles or translating opaque state into prose |
| Storage | SQLx migrations, project scopes, retention, processing leases and ledger transactions | Holding a SQL transaction during a model call |
| Browser | Setup, playground, sessions, comparison, review, policies, privacy and operations | Provider keys, independent price calculations or authorization by UI alone |

Use a local disk with a maintained SQLite build that includes the WAL reset fix. Enable foreign keys per connection. Test the linked SQLite version at startup. Use a bounded writer and short read transactions. A single host owns the database. For a future multi-host deployment, replace storage and leases behind the existing interfaces. Do not share a WAL database across hosts.

## Identity and lifecycle

- Resolve the authenticated principal and project before loading any user-selected ID. A session groups related turns. A task can span runs. One run represents one admitted client request. A dispatched provider call gets one attempt ID.
- Validate client session and task handles within project scope. For explicit idempotency keys, bind project, caller, endpoint and a private request fingerprint. Reuse the current result or status only when authorized and available. A conflicting request returns 409. Never replay a sent action to regenerate an expired answer.
- Keep provider call ID, action ID, attempt ID and trace ID separate. Model text is insufficient evidence of a completed action. Keep the native result visible to its authorized caller and classify unverified task outcomes as unknown.
- Use UTC for recorded timestamps and a monotonic clock for budgets. Record arrival, admission, first upstream event, first useful delivered content, final delivery and terminal state. A heartbeat is not useful content.
- Use an append-only event sequence per run. Suggested fields include `version, project_id, task_id, run_id, seq, stage, attempt_id?, at, kind, reason_code?, usage?, cost_status?`. Keep event labels bounded. Use protected references for separately captured content.
- For no-storage, use memory only. Disable durable jobs, history and cross-restart guarantees. Reject a combination that needs persistent hard limits or durable recovery unless an approved external owner provides those guarantees. Disclose upstream provider retention separately.

## Control surface

All control routes below use `/zipthink/v1`. The native HTTP endpoints keep the provider route. The Rust SDK uses the engine directly. Publish a shared versioned schema and contract tests for every route.

| Method and path | Main request and response | Owner |
|---|---|---|
| POST /session, DELETE /session | Exchange one local code for a short-lived HTTP-only session, or revoke it. Use SameSite protection and Secure over TLS. | B01 |
| GET /connections, /capabilities, /suites | List allowed aliases, readiness, capability evidence and approved suite digests. | H01, D01, D03 |
| POST /preview | Accept a native request plus restricted options. Return candidate reasons, protected counts, estimated costs and time ranges. Make zero external requests. | G04 |
| POST /playground/runs | Use the same authenticated runtime with a bounded text request. Return a run ID and response or stream. Abort on disconnect. | H07 |
| GET /sessions, /tasks, /traces, /traces/{id} | Scope, filter and page results. Return an opaque next cursor. Include safe decisions and the attempt ledger. | C05 |
| POST /tasks/{id}/outcomes | Record a typed outcome and its source with an idempotency key. | C05 |
| GET or DELETE /traces/{id}/content | Check content rights and expiry again. Prevent caching. Delete derived copies under service control. | C04, H04 |
| POST /compare, GET /compare/{id}, GET /compare/{id}/events, POST /compare/{id}/cancel | Create a job with 202, poll or resume ordered events, and cancel idempotently. | D03 |
| GET /reports/{id}, GET /reviews, POST /reviews/{id} | Use aggregate results and blind assignment IDs. Exclude strategy and price from reviewer data. | D05, D06 |
| POST /allowances, GET /allowances | Accept authorized observation windows. Return the source and units. | C06 |
| GET or POST /policies, POST /policies/{id}/revisions | List or create drafts. Validate and import the same schema. Keep revisions immutable. | H05 |
| POST /policies/{id}/activate or /rollback, GET /policies/{id}/export | Require a revision precondition. Return conflict on a stale edit. Export secret-free settings. | H05, J05 |
| GET or PUT /bypass | Return current effective state and audited revision. Apply to all new optional dispatches. | G04 |
| POST /v1/messages, /v1/chat/completions, /v1/responses **without control prefix** | Preserve the supported native contract and set X-ZipThink-Trace-Id. | B04, I01, I02 |

Use gateway credentials on the client side. For a native client that expects a provider key, accept a scoped ZipThink token in its supported authentication location. Replace that header before forwarding. Keep internal options in `X-ZipThink-Policy`, `X-ZipThink-Bypass`, `X-ZipThink-Session`, `X-ZipThink-Task` and `X-ZipThink-Delivery` or the SDK options. Never trust a project header as authorization.

Local control errors contain `error.origin, code, stage, retryable, trace_id` and optional safe field errors. Use 400 for malformed input, 401 for missing identity, 403 for denied operations, 404 for absent or inaccessible objects, 409 for stale or duplicate conflicts, 413 for size, 422 for unsupported contracts or an impossible budget, 429 for temporary capacity and 504 for a deadline. Keep approved upstream errors in native shape on native routes. After commitment, use only supported stream errors or close with a recorded incomplete state.

## Example policy for a mock project

```yaml
version: 1
mode: observe
strategy: adaptive
models:
  main: requested
  compressor: mock-small
  renderer: mock-small
allow_main_model_substitution: false
protect_current_user_message: true
preserve_cached_prefix: true
output:
  audience: human
  format: auto
  streaming: preserve
limits:
  max_extra_calls: 3
  max_recovery_rounds: 1
  max_repairs: 1
  deadline_ms: 30000
  max_spend_usd: "0.00"
  min_estimated_savings_fraction: 0.15
privacy:
  capture_content: false
  source_retention: request
  storage: metadata
  allowed_connections: [mock]
```

Zero permits free mock work only. Unknown price is not zero. Set live caps and connections explicitly. The example deadline and savings threshold are tunable. A project can restrict the installation, and a request can restrict the project. No lower layer can extend a permission, change a protected source or enable a prohibited model.

## Execution rules

| Situation | Required behavior |
|---|---|
| Preview | Plan locally. Do not send the prompt to a count endpoint. |
| Observe | Run local checks and one permitted main request with the original body. No silent extra calls. |
| Compare | Run only approved frozen cases. Separate the job from live application traffic. |
| Active | Require a current gate for each optimized workload, model and policy combination. Recheck privacy and budget on every call. |
| Direct or bypass | Preserve native bytes and enforce authentication, capability, cost and destination limits. |
| Input | Transform eligible evidence. Preserve main answer and immediate stream semantics. |
| Output | Preserve caller evidence. Ask for a compact decision under a compatible contract. Validate, render and validate again. |
| Both | Validate input before the main call. Permit scoped recovery. Apply the same output checks. |
| Handoff | Require negotiated version and recipient rights. Deliver validated fields without extra prose. |
| Adaptive | Evaluate authorized choices. Use conservative estimates. Return direct when benefit is uncertain and direct is permitted. |

A buffered answer can replace text only on a tested stateless path with explicit opt-in. A derived answer must identify its source in the trace. Do not invent a provider response ID or usage count. Never imply that a buffered event is live. Use native delivery for continuation state, unsupported combinations, exact formats and immediate streaming when an output change would violate the client contract.

Keep one counter for all extra calls, including a compressor that runs before the initial main call. Reserve capacity for the main answer. With three extra calls, a compressor, one recovery and a renderer consume all three. A fourth helper, repair or fallback cannot start. If a verified template remains available, use it. Otherwise report a typed failure. A refusal must not trigger a route around that refusal.

## Cost and outcome calculations

1. Before each dispatch, reserve a safe upper bound against every applicable cap in one transaction. Consider the worst valid price tier, input bound, output limit, cache write and tool fees. Fail closed when a bound is unavailable. Estimates guide selection only.
2. Persist the sent state before the network operation. If a crash leaves the actual send uncertain, hold the reservation until reconciled. Record each retry separately. Never add a cumulative stream total more than once.
3. Preserve native provider counters. For the synthetic Claude example, 100 ordinary input, 40 read, 20 written and 10 output units at 2, 1, 3 and 5 microdollars per unit cost **350 microdollars**. Total input is 160.
4. For an inclusive example, 160 total input contains 40 reads and 20 writes. Ten total output tokens contain four reasoning tokens. Use 100 ordinary input and ten output. The same artificial rates give **350 microdollars**. Never add the four again. Use the specific documented mapping for each real snapshot.
5. Sum all charged work, including verification, repairs, failed attempts and fallback. Separate evaluation-only judges and warm-up overhead from production-policy totals. Show both the policy comparison and the entire job bill. Keep estimated prices, provider-confirmed amounts and unresolved exposure distinct.
6. For a matched arm, divide total task spend by the count of successful task trials. Count a resumed task once. An independent repeat is a separate trial. No successes means no finite result. Missing outcomes or costs block a definitive savings claim.
7. Compute savings as `1 - candidate_cost_per_success / direct_cost_per_success` only for matched tasks with a finite positive direct value. Show quality change in percentage points. Show visible main output, total provider tokens, cache usage and reported reasoning separately. Never infer private reasoning from generated prose.
