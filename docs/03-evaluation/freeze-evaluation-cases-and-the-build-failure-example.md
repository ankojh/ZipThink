# Freeze evaluation cases and the build failure example

The permanent suite is in [`fixtures/suites/core/`](../../fixtures/suites/core/). All of it is synthetic. Lint it with:

```sh
cargo run --locked -p zipthink-eval -- fixtures/suites/core
```

## Behavior

- A case has `public` (what a model may see), `simulator` (trusted data for a runner) and `expected` (the private answer key). `Case::provider_input()` builds a separate type from `public` only: no IDs, paths, family, split or expectations.
- `manifest.json` gives each case its family, split and digest. A family is in one split. Inputs in different splits may not be equal or nearly equal: at most two words or 5% apart after lowercasing and folding digits.
- A case digest covers the bytes and logical path of the case file and every file it reads. The suite digest also covers the manifest values, not its formatting or order.
- `history.json` records every frozen revision. `Suite::load` accepts only files that match the latest one. It reads nothing outside the suite directory, and at most 256 cases, 1 MiB a file and 32 MiB in all. A file no case uses is rejected.
- Byte ranges are half-open and refer to a part's decoded text or a file. Line numbers are 1-based and inclusive.
- The two 10,004-line logs are committed, not generated: the reviewed bytes are the digested bytes. `.gitattributes` stops line-ending conversion.

## Example: change a case

Edit the files, raise `revision` in `manifest.json`, then freeze and commit the result:

```sh
cargo run --locked -p zipthink-eval -- --freeze fixtures/suites/core
```

Never edit an earlier entry in `history.json`. To withdraw a faulty suite, add its digest to `withdrawn` there. It no longer loads; earlier reports stay.

## Failure response

A changed byte without a new revision exits 1 and names the cases, never their content:

```text
suite rejected: content changed without a new revision:
  ~ ci-01
```

`+` is an added case and `-` a removed one. Nothing runs from a rejected suite.
