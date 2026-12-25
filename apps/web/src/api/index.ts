// The app's one gateway client. Everything about the wire is in `packages/client`.

import { createBrowserClient } from "@zipthink/client/browser";

export const api = createBrowserClient();
