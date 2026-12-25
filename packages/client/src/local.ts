// The routes that both a browser session and a project key may call.

import { PREFIX, query, segment, type CallOptions, type RawDocument, type Send } from "./http.js";
import type { Schemas } from "./types.js";

export const policyRoute = (id: string) => `${PREFIX}/policies/${segment(id)}`;

/** The download address of one revision, for a link. */
export const exportPolicyPath = (id: string, revision: string) =>
  `${policyRoute(id)}/export${query({ revision })}`;

export function localMethods(send: Send) {
  return {
    preview: async (body: Schemas["PreviewRequest"], { signal }: CallOptions = {}) =>
      send<Schemas["Plan"]>(`${PREFIX}/preview`, { method: "POST", body, signal }),
    getBypass: async ({ signal }: CallOptions = {}) =>
      send<Schemas["Bypass"]>(`${PREFIX}/bypass`, { signal }),
    setBypass: async (body: Schemas["BypassChange"], { signal }: CallOptions = {}) =>
      send<Schemas["Bypass"]>(`${PREFIX}/bypass`, { method: "PUT", body, signal }),
    listPolicies: async ({ signal }: CallOptions = {}) =>
      send<Schemas["PolicyList"]>(`${PREFIX}/policies`, { signal }),
    getPolicy: async (id: string, { signal }: CallOptions = {}) =>
      send<Schemas["Policy"]>(policyRoute(id), { signal }),
    validatePolicy: async (id: string, raw: RawDocument, { signal }: CallOptions = {}) =>
      send<Schemas["PolicyChecked"]>(`${policyRoute(id)}/validate`, { method: "POST", raw, signal }),
    createPolicyRevision: async (
      id: string,
      body: Schemas["PolicyDocument"],
      { expectedActive, reasonCode, signal }: CallOptions & { expectedActive?: string; reasonCode?: string } = {},
    ) =>
      send<Schemas["PolicySaved"]>(
        `${policyRoute(id)}/revisions${query({ reason_code: reasonCode, expected_active: expectedActive })}`,
        { method: "POST", body, signal },
      ),
    exportPolicy: async (id: string, revision: string, { signal }: CallOptions = {}) =>
      send<Schemas["PolicyDocument"]>(exportPolicyPath(id, revision), { signal }),
    activatePolicy: async (id: string, body: Schemas["PolicyActivation"], { signal }: CallOptions = {}) =>
      send<Schemas["PolicyActivated"]>(`${policyRoute(id)}/activate`, { method: "POST", body, signal }),
    rollbackPolicy: async (id: string, body: Schemas["PolicyActivation"], { signal }: CallOptions = {}) =>
      send<Schemas["PolicyActivated"]>(`${policyRoute(id)}/rollback`, { method: "POST", body, signal }),
  };
}
