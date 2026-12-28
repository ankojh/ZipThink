// A page that the gateway serves: sign in, preview a request, list recent runs.

import { ZipThinkError } from "@zipthink/client";
import { createBrowserClient } from "@zipthink/client/browser";

export async function example(code: string) {
  const client = createBrowserClient();
  const session = await client.signIn(code);
  client.setCsrf(session.csrf_token);
  try {
    const plan = await client.preview({
      request: { model: "mock-small", max_output_tokens: 64, store: false, input: [{ role: "user", content: "Why did CI fail?" }] },
    });
    const runs = await client.listTraces({ limit: 5 });
    return { reason: plan.primary_reason, traces: runs.items.map((run) => run.trace_id) };
  } catch (error) {
    // A stable code and no response text.
    if (error instanceof ZipThinkError) return { failed: error.kind, traceId: error.traceId };
    throw error;
  } finally {
    await client.signOut();
  }
}
