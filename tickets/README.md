# ZipThink implementation plan

ZipThink is a web app and a Rust gateway for AI applications. Its job is to reduce **total cost per successful task** while it preserves user instructions, evidence and output requirements. A lower token count alone does not qualify a policy for use.

The repository was empty before the first planning commit. These files specify proposed work. No endpoint, model support, saving or release result is verified by this plan. All implementation paths are proposals relative to the repository root.

## Start with one Sonnet assignment

The 68 tickets contain **204 ordered assignments**. Each assignment specifies the change, a named test and the expected result. Each ticket includes an interface example and final acceptance checks. Release work has 192 assignments. The other 12 cover optional studies.

From the repository root, run this command with Python 3.9 or later.

```sh
python3 tickets/brief.py A01.1
```

Give the output to the coding agent. After the first test passes, use `A01.2` for the web build and `A01.3` for CI. Use the [agent guide](AGENTS-GUIDE.md) for the review process. The [brief tool](brief.py) only reads local planning files. It does not start a model or execute the proposed test commands.

## Work by ticket

1. Give [A01](01-foundation/A01.md) and the [agent guide](AGENTS-GUIDE.md) to the first coding agent.
2. Complete [A02](01-foundation/A02.md). Then assign [A03](01-foundation/A03.md), [A04](01-foundation/A04.md) and [A05](01-foundation/A05.md) to separate agents if available.
3. Use the [ordered index](INDEX.md) for the 64 delivery tickets and four independent research tickets. The [JSON index](index.json) provides direct dependencies, dependents, paths and start waves.
4. Verify the [demonstration and release criteria](RELEASES.md) before each release. Keep a workload in observe or compare mode until it qualifies.

| Planning document | Use |
|---|---|
| [Architecture and contracts](CONTRACTS.md) | Agree on process boundaries, types, API routes, costs and failure behavior. |
| [Permanent test cases](FIXTURES.md) | Reproduce the build failure, conflicting evidence, budgeting and transfer cases. |
| [Research and design choices](RESEARCH.md) | Check the primary sources, decisions and limits of the evidence. |
| [Release plan](RELEASES.md) | Find parallel work, the critical path, promotion checks and rollback steps. |

## What the user can do

A developer starts the service and opens the web app. The developer can use a synthetic example without a key. For a live request, the server resolves the approved connection from its environment. The browser shows whether that connection is ready.

The developer can preview a request, select a budget, run it, stop it or inspect the result. The trace explains each change and any charge. With permission, the developer can compare the original text, sent context, decision and final answer. A project owner can compare policies on fixed tasks, review mistakes, approve one workload and reverse the change.

An existing client can use a native HTTP route. An embedded Rust client can call the same engine without starting a server. An agent can request a validated record instead of prose. A separate consumer can replay permitted events without controlling live requests.

## Proposed choices that need owner review

| Decision | Working choice | Confirm before |
|---|---|---|
| Product name | Use ZipThink, the repository name. The handoff uses Concise. Use `zipthink` and `/zipthink/v1` for new controls. | Publishing a package, domain or public brand |
| Distribution | Start on one local host. Support a secured team deployment in J01. Keep managed hosting a separate business decision. | A multi-host service or customer data agreement |
| Main and helper models | Start with a mock and native Claude Messages. Keep the requested main model. Assign helper aliases only after comparison. Include OpenAI and local profiles in release 6. | Selecting a paid account, rates and live limits |
| Claude authentication | Use an approved API credential with an explicit type and configurable server variable. A variable name alone does not prove API access. | First live verification |
| Data handling | Default to metadata, temporary recovery, no prompt capture and no other destinations. Require project consent for longer retention. | Capture, a new destination or remote deployment |
| Risk | Permit experiments on approved read-only cases. Keep action-bearing, signed and exact responses native unless a tested contract permits the change. | Promotion of an additional task class |
| Evaluation | Use the proposed gates in the release guide. Require adequate evidence per workload and model pair. | First paid release study |
| Pip | Provide an independent event contract and test consumer. Verify an actual Pip version and interface before claiming interoperability. | Enabling an external integration |

The product does not need hidden reasoning, execution of user tools, a central prompt library, foundation model training or an IDE. The future studies have no dependency into the release path.
