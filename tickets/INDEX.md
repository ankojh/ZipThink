# Ticket index

[Start here](README.md) · [Release checks](RELEASES.md) · [Machine-readable index](index.json)

The order below satisfies every direct dependency. Use the wave number to find work that can run at the same time. A wave is the earliest possible start if each dependency takes one time unit. It is not a duration estimate. Use the actual prerequisites to start early. Research never blocks a release.

Each ticket contains three assignments. For example, run `python3 tickets/brief.py C03.2` to print the second accounting assignment in C03. Complete all three assignments before treating a ticket as complete. See the [agent guide](AGENTS-GUIDE.md).

## Release 1 · Foundation

| Ticket | Outcome | Requires | Wave |
|---|---|---|---:|
| [A01](01-foundation/A01.md) | Create the Rust workspace and the web build | None | 1 |
| [A02](01-foundation/A02.md) | Define the run contract and error types | [A01](01-foundation/A01.md) | 2 |
| [A03](01-foundation/A03.md) | Compile installation and request policies | [A02](01-foundation/A02.md) | 3 |
| [A04](01-foundation/A04.md) | Register models and protocol capabilities | [A02](01-foundation/A02.md) | 3 |
| [A05](01-foundation/A05.md) | Build the scripted provider and fake clock | [A02](01-foundation/A02.md) | 3 |
| [A06](01-foundation/A06.md) | Implement local setup and diagnostics | [A03](01-foundation/A03.md), [A04](01-foundation/A04.md), [A05](01-foundation/A05.md) | 4 |

## Release 2 · Local web app and Claude gateway

| Ticket | Outcome | Requires | Wave |
|---|---|---|---:|
| [B01](02-observe/B01.md) | Serve the local gateway and protect the control API | [A06](01-foundation/A06.md) | 5 |
| [B02](02-observe/B02.md) | Connect approved provider destinations | [A03](01-foundation/A03.md), [A04](01-foundation/A04.md), [A05](01-foundation/A05.md) | 4 |
| [C01](02-observe/C01.md) | Store projects, tasks, runs and attempts | [A02](01-foundation/A02.md), [A05](01-foundation/A05.md) | 4 |
| [C02](02-observe/C02.md) | Normalize usage and version the price catalog | [A04](01-foundation/A04.md), [A05](01-foundation/A05.md) | 4 |
| [C03](02-observe/C03.md) | Reserve spend and settle every dispatch | [C01](02-observe/C01.md), [C02](02-observe/C02.md), [A03](01-foundation/A03.md) | 5 |
| [B03](02-observe/B03.md) | Enforce request deadlines and replay limits | [B02](02-observe/B02.md), [C03](02-observe/C03.md) | 6 |
| [C04](02-observe/C04.md) | Control content capture and deletion | [C01](02-observe/C01.md), [A03](01-foundation/A03.md) | 5 |
| [B04](02-observe/B04.md) | Forward Claude Messages and provider errors | [B01](02-observe/B01.md), [B03](02-observe/B03.md), [C04](02-observe/C04.md) | 7 |
| [B05](02-observe/B05.md) | Relay Claude event streams without buffering the answer | [B04](02-observe/B04.md) | 8 |
| [B06](02-observe/B06.md) | Preserve caller tools, artifacts and opaque state | [B05](02-observe/B05.md), [A04](01-foundation/A04.md) | 9 |
| [C05](02-observe/C05.md) | Expose traces and task outcomes | [B04](02-observe/B04.md), [C04](02-observe/C04.md) | 8 |
| [H01](02-observe/H01.md) | Build the web app shell and connection setup | [B01](02-observe/B01.md), [A06](01-foundation/A06.md) | 6 |
| [H02](02-observe/H02.md) | Show sessions, tasks and the attempt timeline | [H01](02-observe/H01.md), [C05](02-observe/C05.md), [B06](02-observe/B06.md) | 10 |
| [C06](02-observe/C06.md) | Account for subscriptions and local inference | [C02](02-observe/C02.md), [C05](02-observe/C05.md) | 9 |

## Release 3 · Evaluation and replay

| Ticket | Outcome | Requires | Wave |
|---|---|---|---:|
| [D01](03-evaluation/D01.md) | Freeze evaluation cases and the build failure example | [A05](01-foundation/A05.md), [B06](02-observe/B06.md) | 10 |
| [D02](03-evaluation/D02.md) | Isolate read-only replay and simulate tools | [D01](03-evaluation/D01.md), [C03](02-observe/C03.md) | 11 |
| [D03](03-evaluation/D03.md) | Schedule capped comparison jobs | [D02](03-evaluation/D02.md), [B03](02-observe/B03.md), [C05](02-observe/C05.md) | 12 |
| [D04](03-evaluation/D04.md) | Implement matched baselines and trial controls | [D03](03-evaluation/D03.md) | 13 |
| [D05](03-evaluation/D05.md) | Score quality and collect blind reviews | [D01](03-evaluation/D01.md), [D04](03-evaluation/D04.md) | 14 |
| [D06](03-evaluation/D06.md) | Calculate task economics, latency and uncertainty | [D04](03-evaluation/D04.md), [D05](03-evaluation/D05.md), [C06](02-observe/C06.md) | 15 |
| [H03](03-evaluation/H03.md) | Run comparisons and review results in the browser | [H01](02-observe/H01.md), [D06](03-evaluation/D06.md), [H02](02-observe/H02.md) | 16 |

## Release 4 · Independent compression paths

| Ticket | Outcome | Requires | Wave |
|---|---|---|---:|
| [E01](04-compression/E01.md) | Segment native context and protect exact constraints | [D01](03-evaluation/D01.md), [B06](02-observe/B06.md), [A03](01-foundation/A03.md) | 11 |
| [E02](04-compression/E02.md) | Resolve source references within their allowed lifetime | [E01](04-compression/E01.md), [C04](02-observe/C04.md) | 12 |
| [E03](04-compression/E03.md) | Deduplicate logs and unchanged passages | [E01](04-compression/E01.md), [E02](04-compression/E02.md), [D04](03-evaluation/D04.md) | 14 |
| [E04](04-compression/E04.md) | Select relevant evidence from documents and history | [E02](04-compression/E02.md), [D04](03-evaluation/D04.md) | 14 |
| [E05](04-compression/E05.md) | Generate an approved compact input brief | [E03](04-compression/E03.md), [E04](04-compression/E04.md), [B03](02-observe/B03.md) | 15 |
| [E06](04-compression/E06.md) | Verify transformed input and restore unsafe changes | [E03](04-compression/E03.md), [E04](04-compression/E04.md), [E05](04-compression/E05.md), [D05](03-evaluation/D05.md) | 16 |
| [E07](04-compression/E07.md) | Recover missing evidence within one request budget | [E06](04-compression/E06.md), [B03](02-observe/B03.md) | 17 |
| [E08](04-compression/E08.md) | Deliver the input-only pipeline | [E07](04-compression/E07.md), [B05](02-observe/B05.md), [D06](03-evaluation/D06.md) | 18 |
| [F01](04-compression/F01.md) | Define complete decision and artifact contracts | [D01](03-evaluation/D01.md), [A04](01-foundation/A04.md), [B06](02-observe/B06.md) | 11 |
| [F02](04-compression/F02.md) | Request a compact answer from the selected main model | [F01](04-compression/F01.md), [B04](02-observe/B04.md), [D04](03-evaluation/D04.md) | 14 |
| [F03](04-compression/F03.md) | Validate claims and repair incomplete records | [F02](04-compression/F02.md), [D05](03-evaluation/D05.md) | 15 |
| [F04](04-compression/F04.md) | Render validated facts with deterministic templates | [F03](04-compression/F03.md) | 16 |
| [F05](04-compression/F05.md) | Add controlled explanation by a smaller model | [F03](04-compression/F03.md), [B03](02-observe/B03.md) | 16 |
| [F06](04-compression/F06.md) | Verify the final answer and block invented actions | [F04](04-compression/F04.md), [F05](04-compression/F05.md), [D05](03-evaluation/D05.md) | 17 |
| [F07](04-compression/F07.md) | Deliver output-only results and opt-in agent records | [F06](04-compression/F06.md), [E02](04-compression/E02.md), [B05](02-observe/B05.md), [D06](03-evaluation/D06.md) | 18 |

## Release 5 · Combined operation and web controls

| Ticket | Outcome | Requires | Wave |
|---|---|---|---:|
| [G01](05-control/G01.md) | Estimate serialized cost, cache effects and delay | [C02](02-observe/C02.md), [D06](03-evaluation/D06.md), [E08](04-compression/E08.md), [F07](04-compression/F07.md) | 19 |
| [G02](05-control/G02.md) | Choose and explain an eligible strategy | [G01](05-control/G01.md), [A03](01-foundation/A03.md), [A04](01-foundation/A04.md) | 20 |
| [G03](05-control/G03.md) | Orchestrate the combined pipeline and fallback | [G02](05-control/G02.md), [E07](04-compression/E07.md), [F07](04-compression/F07.md) | 21 |
| [G04](05-control/G04.md) | Expose preview, request overrides and emergency bypass | [G03](05-control/G03.md), [B01](02-observe/B01.md), [C05](02-observe/C05.md) | 22 |
| [H04](05-control/H04.md) | Inspect four stages and recover the reason for each edit | [H02](02-observe/H02.md), [G04](05-control/G04.md) | 23 |
| [H05](05-control/H05.md) | Version, activate and restore workload policies | [A03](01-foundation/A03.md), [G04](05-control/G04.md), [D06](03-evaluation/D06.md), [H03](03-evaluation/H03.md) | 23 |
| [H06](05-control/H06.md) | Build the policy editor and privacy controls | [H04](05-control/H04.md), [H05](05-control/H05.md), [H03](03-evaluation/H03.md) | 24 |
| [H07](05-control/H07.md) | Run and inspect a request in the web app | [H04](05-control/H04.md), [H06](05-control/H06.md), [B05](02-observe/B05.md) | 25 |

## Release 6 · Clients and integrations

| Ticket | Outcome | Requires | Wave |
|---|---|---|---:|
| [I01](06-integrations/I01.md) | Support OpenAI Chat Completions natively | [B06](02-observe/B06.md), [C02](02-observe/C02.md), [G03](05-control/G03.md) | 22 |
| [I02](06-integrations/I02.md) | Preserve OpenAI Responses items and continuation | [B06](02-observe/B06.md), [C02](02-observe/C02.md), [G03](05-control/G03.md) | 22 |
| [I08](06-integrations/I08.md) | Connect an approved local inference server | [B06](02-observe/B06.md), [C06](02-observe/C06.md), [G03](05-control/G03.md) | 22 |
| [I03](06-integrations/I03.md) | Publish the embedded Rust interface | [G04](05-control/G04.md), [D06](03-evaluation/D06.md), [F07](04-compression/F07.md) | 23 |
| [I04](06-integrations/I04.md) | Add a typed TypeScript client and web integration | [I01](06-integrations/I01.md), [I02](06-integrations/I02.md), [H07](05-control/H07.md) | 26 |
| [I05](06-integrations/I05.md) | Provide a versioned Pip event bridge | [I03](06-integrations/I03.md), [C05](02-observe/C05.md) | 24 |
| [I06](06-integrations/I06.md) | Test repeated agent handoffs against full prose | [I03](06-integrations/I03.md), [F07](04-compression/F07.md), [D06](03-evaluation/D06.md), [H03](03-evaluation/H03.md) | 24 |
| [I07](06-integrations/I07.md) | Certify the compatibility matrix and client examples | [I01](06-integrations/I01.md), [I02](06-integrations/I02.md), [I04](06-integrations/I04.md), [I05](06-integrations/I05.md), [I06](06-integrations/I06.md), [I08](06-integrations/I08.md) | 27 |

## Release 7 · Production and release

| Ticket | Outcome | Requires | Wave |
|---|---|---|---:|
| [J01](07-release/J01.md) | Enable authenticated remote workspaces | [B01](02-observe/B01.md), [C04](02-observe/C04.md), [H06](05-control/H06.md), [I02](06-integrations/I02.md) | 25 |
| [J02](07-release/J02.md) | Bound concurrency and survive overload | [B03](02-observe/B03.md), [C03](02-observe/C03.md), [G03](05-control/G03.md), [D03](03-evaluation/D03.md) | 22 |
| [J03](07-release/J03.md) | Expose operating metrics and incident controls | [J02](07-release/J02.md), [G04](05-control/G04.md), [J01](07-release/J01.md) | 26 |
| [J04](07-release/J04.md) | Test failure handling, privacy and restore procedures | [J01](07-release/J01.md), [J02](07-release/J02.md), [I07](06-integrations/I07.md), [H07](05-control/H07.md) | 28 |
| [J05](07-release/J05.md) | Enforce workload promotion and rollback gates | [D06](03-evaluation/D06.md), [H05](05-control/H05.md), [I07](06-integrations/I07.md), [J03](07-release/J03.md), [J04](07-release/J04.md) | 29 |
| [J06](07-release/J06.md) | Package the web service, CLI and SDK with release evidence | [J05](07-release/J05.md), [I03](06-integrations/I03.md), [I04](06-integrations/I04.md), [I05](06-integrations/I05.md) | 30 |

## Study group · Optional research

| Ticket | Outcome | Requires | Wave |
|---|---|---|---:|
| [R01](08-research/R01.md) | Compare model-specific compression formats | [I07](06-integrations/I07.md), [D06](03-evaluation/D06.md) | 28 |
| [R02](08-research/R02.md) | Test learned routing against fixed rules | [J05](07-release/J05.md) | 30 |
| [R03](08-research/R03.md) | Evaluate opt-in memory and long-session retrieval | [E07](04-compression/E07.md), [I06](06-integrations/I06.md), [J01](07-release/J01.md) | 26 |
| [R04](08-research/R04.md) | Test whether a smaller model can detect missing evidence | [F06](04-compression/F06.md), [E07](04-compression/E07.md), [D06](03-evaluation/D06.md) | 18 |

## Dependency chain

One longest chain to J06 with equal ticket durations is shown below. Recalculate it after estimates change.

[A01](01-foundation/A01.md) → [A02](01-foundation/A02.md) → [A05](01-foundation/A05.md) → [C01](02-observe/C01.md) → [C03](02-observe/C03.md) → [B03](02-observe/B03.md) → [B04](02-observe/B04.md) → [B05](02-observe/B05.md) → [B06](02-observe/B06.md) → [D01](03-evaluation/D01.md) → [D02](03-evaluation/D02.md) → [D03](03-evaluation/D03.md) → [D04](03-evaluation/D04.md) → [E03](04-compression/E03.md) → [E05](04-compression/E05.md) → [E06](04-compression/E06.md) → [E07](04-compression/E07.md) → [E08](04-compression/E08.md) → [G01](05-control/G01.md) → [G02](05-control/G02.md) → [G03](05-control/G03.md) → [G04](05-control/G04.md) → [H04](05-control/H04.md) → [H06](05-control/H06.md) → [H07](05-control/H07.md) → [I04](06-integrations/I04.md) → [I07](06-integrations/I07.md) → [J04](07-release/J04.md) → [J05](07-release/J05.md) → [J06](07-release/J06.md)

## Parallel work by dependency depth

| Wave | Ready after all listed prerequisites pass |
|---:|---|
| 1 | [A01](01-foundation/A01.md) |
| 2 | [A02](01-foundation/A02.md) |
| 3 | [A03](01-foundation/A03.md), [A04](01-foundation/A04.md), [A05](01-foundation/A05.md) |
| 4 | [A06](01-foundation/A06.md), [B02](02-observe/B02.md), [C01](02-observe/C01.md), [C02](02-observe/C02.md) |
| 5 | [B01](02-observe/B01.md), [C03](02-observe/C03.md), [C04](02-observe/C04.md) |
| 6 | [B03](02-observe/B03.md), [H01](02-observe/H01.md) |
| 7 | [B04](02-observe/B04.md) |
| 8 | [B05](02-observe/B05.md), [C05](02-observe/C05.md) |
| 9 | [B06](02-observe/B06.md), [C06](02-observe/C06.md) |
| 10 | [H02](02-observe/H02.md), [D01](03-evaluation/D01.md) |
| 11 | [D02](03-evaluation/D02.md), [E01](04-compression/E01.md), [F01](04-compression/F01.md) |
| 12 | [D03](03-evaluation/D03.md), [E02](04-compression/E02.md) |
| 13 | [D04](03-evaluation/D04.md) |
| 14 | [D05](03-evaluation/D05.md), [E03](04-compression/E03.md), [E04](04-compression/E04.md), [F02](04-compression/F02.md) |
| 15 | [D06](03-evaluation/D06.md), [E05](04-compression/E05.md), [F03](04-compression/F03.md) |
| 16 | [H03](03-evaluation/H03.md), [E06](04-compression/E06.md), [F04](04-compression/F04.md), [F05](04-compression/F05.md) |
| 17 | [E07](04-compression/E07.md), [F06](04-compression/F06.md) |
| 18 | [E08](04-compression/E08.md), [F07](04-compression/F07.md) |
| 19 | [G01](05-control/G01.md) |
| 20 | [G02](05-control/G02.md) |
| 21 | [G03](05-control/G03.md) |
| 22 | [G04](05-control/G04.md), [I01](06-integrations/I01.md), [I02](06-integrations/I02.md), [I08](06-integrations/I08.md), [J02](07-release/J02.md) |
| 23 | [H04](05-control/H04.md), [H05](05-control/H05.md), [I03](06-integrations/I03.md) |
| 24 | [H06](05-control/H06.md), [I05](06-integrations/I05.md), [I06](06-integrations/I06.md) |
| 25 | [H07](05-control/H07.md), [J01](07-release/J01.md) |
| 26 | [I04](06-integrations/I04.md), [J03](07-release/J03.md) |
| 27 | [I07](06-integrations/I07.md) |
| 28 | [J04](07-release/J04.md) |
| 29 | [J05](07-release/J05.md) |
| 30 | [J06](07-release/J06.md) |
