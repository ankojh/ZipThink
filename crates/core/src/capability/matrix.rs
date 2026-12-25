//! The public compatibility document, rendered from validated rows.

use std::fmt::Write as _;

use super::{CapabilityKey, Registry};
use crate::envelope::Protocol;

const HEADER: &str = "# Compatibility

<!-- Generated from config/capabilities/. Do not edit. -->

**No live provider is verified.** These rows describe mock registry permissions.
See [tested clients](client-compatibility.md) for measured results and runnable examples.

A combination without a row is unsupported. So is a request with any field or block type that ZipThink does not
recognize. `supported` allows the listed edits, `native_only` carries the original bytes unchanged, and
`unsupported` is rejected before dispatch.

A local runtime has no rows here. Its tested builds and model digests, with mock and real evidence apart, are in
[config/capabilities/local/](../config/capabilities/local/llama-server.yaml).

Regenerate from the repository root with `cargo run --locked -p zipthink-core --example compatibility`.
";

fn protocol(protocol: Protocol) -> &'static str {
    match protocol {
        Protocol::AnthropicMessages => "anthropic_messages",
        Protocol::OpenaiChatCompletions => "openai_chat_completions",
        Protocol::OpenaiResponses => "openai_responses",
    }
}

fn joined<'a>(names: impl Iterator<Item = &'a str>) -> String {
    let names: Vec<_> = names.collect();
    if names.is_empty() {
        "none".into()
    } else {
        names.join(", ")
    }
}

impl Registry {
    /// Markdown for `docs/compatibility.md`. Status and edits are what
    /// resolution returns, which may be less than a row declares. The same rows
    /// give the same bytes.
    pub fn render_matrix(&self) -> String {
        let mut out = String::from(HEADER);
        out.push_str(
            "\n| Endpoint | Model | Features | Provider | Protocol | API version | Status | Edits | Reason \
             | Evidence (mock) | Live |\n|---|---|---|---|---|---|---|---|---|---|---|\n",
        );
        let mut keys: Vec<&CapabilityKey> = self.rows.keys().collect();
        keys.sort_by_key(|k| {
            (
                &k.endpoint,
                &k.model,
                &k.features,
                &k.provider,
                protocol(k.protocol),
                &k.api_version,
            )
        });
        for key in keys {
            let resolution = self.resolve_key(key);
            let fixture = &self.rows[key].fixture_id;
            // Writing to a `String` cannot fail.
            let _ = writeln!(
                out,
                "| `{}` | `{}` | {} | {} | {} | {} | {} | {} | `{}` | [{fixture}](../{}) | unverified |",
                key.endpoint,
                key.model,
                joined(key.features.iter().map(|f| f.as_str())),
                key.provider,
                protocol(key.protocol),
                key.api_version,
                resolution.mode.as_str(),
                joined(resolution.allowed_ops.iter().map(|op| op.as_str())),
                resolution.reason.as_str(),
                self.evidence_path(fixture).unwrap_or_default(),
            );
        }
        out.push_str("\n## Aliases\n\n| Provider | Alias | Pinned model |\n|---|---|---|\n");
        for ((provider, alias), model) in &self.aliases {
            let _ = writeln!(out, "| {provider} | `{alias}` | `{model}` |");
        }
        out
    }
}
