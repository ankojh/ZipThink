// The routes that both a browser session and a project key may call.

import { PREFIX, query, segment, type CallOptions, type RawDocument, type Send } from "./http.js";
import type { Schemas } from "./types.js";

export const policyRoute = (id: string) => `${PREFIX}/policies/${segment(id)}`;

/** The download address of one revision, for a link. */
export const exportPolicyPath = (id: string, revision: string) =>
  `${policyRoute(id)}/export${query({ revision })}`;

const promotionRoute = (id: string) => `${PREFIX}/promotions/${segment(id)}`;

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
    listPromotions: async ({ signal }: CallOptions = {}) =>
      send<Schemas["PromotionList"]>(`${PREFIX}/promotions`, { signal }),
    getPromotion: async (id: string, { signal }: CallOptions = {}) =>
      send<Schemas["Promotion"]>(promotionRoute(id), { signal }),
    planPromotion: async (body: Schemas["PromotionPlan"], { signal }: CallOptions = {}) =>
      send<Schemas["Promotion"]>(`${PREFIX}/promotions`, { method: "POST", body, signal }),
    attachPromotionJob: async (id: string, body: Schemas["PromotionJob"], { signal }: CallOptions = {}) =>
      send<Schemas["Promotion"]>(`${promotionRoute(id)}/job`, { method: "POST", body, signal }),
    attestPromotion: async (id: string, body: Schemas["PromotionAttestation"], { signal }: CallOptions = {}) =>
      send<Schemas["Promotion"]>(`${promotionRoute(id)}/attestations`, { method: "POST", body, signal }),
    reportCriticalEvent: async (id: string, body: Schemas["PromotionCritical"], { signal }: CallOptions = {}) =>
      send<Schemas["Promotion"]>(`${promotionRoute(id)}/critical`, { method: "POST", body, signal }),
    growPromotion: async (id: string, body: Schemas["PromotionGrowth"], { signal }: CallOptions = {}) =>
      send<Schemas["Promotion"]>(`${promotionRoute(id)}/grow`, { method: "POST", body, signal }),
  };
}
