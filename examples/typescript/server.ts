// A server that holds a project key: one streamed native request.

import { decodeSse, endsAnswer, ZipThinkError } from "@zipthink/client";
import { createServerClient } from "@zipthink/client/server";

export async function example(baseUrl: string, projectKey: string, signal?: AbortSignal) {
  const client = createServerClient({ baseUrl, projectKey });
  try {
    const { traceId, response } = await client.run(
      {
        path: "/v1/messages",
        headers: { "anthropic-version": "2023-06-01" },
        body: {
          model: "mock-small",
          max_tokens: 64,
          stream: true,
          messages: [{ role: "user", content: "Why did CI fail?" }],
        },
      },
      { signal },
    );
    // The provider's own error arrives as its response. It is not sent again.
    if (!response.ok || !response.body) return { traceId, status: response.status };
    let events = 0;
    for await (const _event of decodeSse(response.body, { isTerminal: endsAnswer })) events += 1;
    return { traceId, status: response.status, events };
  } catch (error) {
    if (error instanceof ZipThinkError) return { failed: error.kind, code: error.code, traceId: error.traceId };
    throw error;
  }
}
