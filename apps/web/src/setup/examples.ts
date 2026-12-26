// Text shown on the setup page. Examples name variables, never values.

const REASONS: Record<string, string> = {
  variable_unset: "The server variable is unset or empty",
  project_key_unset: "No project key is configured, so client requests are refused",
  provider_not_supported: "This provider is not supported yet",
  unsupported_auth: "This sign-in method (such as a subscription) is not supported",
  https_required: "The address must use HTTPS",
  no_base_url: "No base_url is configured",
  not_allowed_by_policy: "It is not in policy.privacy.allowed_connections",
  zero_spend_limit: "A spend limit is zero, so paid calls are denied",
  no_models_listed: "No model is listed for it",
  unknown_mock_model: "The mock does not know a listed model",
  storage_none: "Spending cannot be tracked with privacy.storage set to none",
  not_selected: "It is configured but is not the selected connection",
  no_openai_connection: "No connection is named by the openai setting",
  not_the_openai_connection: "The openai setting does not name it",
  local_only: "policy.privacy.local_only refuses every destination off this machine",
  local_connection_chat_only: "A local connection serves Chat Completions only",
};

export function reasonText(reason: string | undefined): string {
  if (!reason) return "";
  return `${REASONS[reason] ?? reason}.`;
}

export function restartSteps(variable: string): string {
  return `Stop zipthink serve (Ctrl+C), export ${variable} in that shell and start it again. Never enter a key on this page.`;
}

export function curlExample(origin: string, keyName: string, model: string): string {
  return [
    `curl ${origin}/v1/messages \\`,
    `  -H "x-api-key: $${keyName}" \\`,
    `  -H 'anthropic-version: 2023-06-01' \\`,
    `  -H 'content-type: application/json' \\`,
    `  -d '{"model":"${model}","max_tokens":64,"messages":[{"role":"user","content":"Hi"}]}'`,
  ].join("\n");
}

/** `tier` is for a paid connection; a local one refuses the field. */
export function chatExample(origin: string, keyName: string, model: string, tier = true): string {
  return [
    `curl ${origin}/v1/chat/completions \\`,
    `  -H "authorization: Bearer $${keyName}" \\`,
    `  -H 'content-type: application/json' \\`,
    `  -d '{"model":"${model}","max_completion_tokens":64,${tier ? '"service_tier":"default",' : ""}"messages":[{"role":"user","content":"Hi"}]}'`,
  ].join("\n");
}
