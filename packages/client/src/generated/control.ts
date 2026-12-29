// Generated from contracts/openapi/control.v1.json by `npm run generate`. Do not edit.

export interface paths {
    "/zipthink/v1/session": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get: operations["getSession"];
        put?: never;
        /** @description Exchanges a one-time code for a browser session cookie. Needs an Origin header. */
        post: operations["signIn"];
        delete: operations["signOut"];
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/zipthink/v1/connections": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get: operations["listConnections"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/zipthink/v1/capabilities": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get: operations["getCapabilities"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/zipthink/v1/sessions": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get: operations["listSessions"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/zipthink/v1/tasks": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get: operations["listTasks"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/zipthink/v1/tasks/{id}/outcomes": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        post: operations["recordTaskOutcome"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/zipthink/v1/traces": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get: operations["listTraces"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/zipthink/v1/traces/{id}": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get: operations["getTrace"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/zipthink/v1/traces/{id}/content": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get: operations["getTraceContent"];
        put?: never;
        post?: never;
        delete: operations["deleteTraceContent"];
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/zipthink/v1/privacy": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get: operations["getPrivacy"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/zipthink/v1/suites": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get: operations["listSuites"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/zipthink/v1/compare": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        post: operations["createComparison"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/zipthink/v1/compare/{id}": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get: operations["getComparison"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/zipthink/v1/compare/{id}/events": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get: operations["followComparisonEvents"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/zipthink/v1/compare/{id}/cancel": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        post: operations["cancelComparison"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/zipthink/v1/reports/{id}": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get: operations["getReport"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/zipthink/v1/reviews": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get: operations["listReviews"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/zipthink/v1/reviews/{id}": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        post: operations["submitReview"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/zipthink/v1/allowances": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get: operations["listAllowances"];
        put?: never;
        post: operations["importAllowance"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/zipthink/v1/playground": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get: operations["getPlayground"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/zipthink/v1/playground/preview": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        post: operations["previewPlayground"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/zipthink/v1/playground/runs": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        post: operations["runPlayground"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/zipthink/v1/preview": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        post: operations["preview"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/zipthink/v1/bypass": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get: operations["getBypass"];
        put: operations["setBypass"];
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/zipthink/v1/policies": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get: operations["listPolicies"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/zipthink/v1/policies/{id}": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get: operations["getPolicy"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/zipthink/v1/policies/{id}/validate": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        post: operations["validatePolicy"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/zipthink/v1/policies/{id}/revisions": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        post: operations["createPolicyRevision"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/zipthink/v1/policies/{id}/export": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get: operations["exportPolicy"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/zipthink/v1/policies/{id}/activate": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        post: operations["activatePolicy"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/zipthink/v1/policies/{id}/rollback": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        post: operations["rollbackPolicy"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/zipthink/v1/promotions": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get: operations["listPromotions"];
        put?: never;
        post: operations["planPromotion"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/zipthink/v1/promotions/{id}": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get: operations["getPromotion"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/zipthink/v1/promotions/{id}/job": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        post: operations["attachPromotionJob"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/zipthink/v1/promotions/{id}/attestations": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        post: operations["attestPromotion"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/zipthink/v1/promotions/{id}/critical": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        post: operations["reportCriticalEvent"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/zipthink/v1/promotions/{id}/grow": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        post: operations["growPromotion"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/v1/chat/completions": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        /** @description The body is the provider protocol's own and is passed through as it is. */
        post: operations["runChatCompletions"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/v1/responses": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        /** @description The body is the provider protocol's own and is passed through as it is. */
        post: operations["runResponses"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/zipthink/v1/access": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get: operations["listAccess"];
        put?: never;
        post: operations["changeAccess"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/zipthink/v1/oidc/login": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get: operations["startLogin"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/zipthink/v1/oidc/callback": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get: operations["finishLogin"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/zipthink/v1/operations": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        /** @description The operations figures, for a signed-in browser; an operator or admin of a remote workspace. Service tokens cannot read them. */
        get: operations["getOperations"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/zipthink/v1/metrics": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        /** @description The same counters in the Prometheus text format, for a local pull. Served only with metrics.export, and not beyond this machine under privacy.local_only. */
        get: operations["getMetrics"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/zipthink/v1/accounts": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        /** @description Local CLI account status (browser session only; absent in remote mode). */
        get: operations["listAccounts"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/zipthink/v1/accounts/{id}/login": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        /** @description Starts a CLI sign-in attempt for the provider. */
        post: operations["startAccountLogin"];
        /** @description Cancels the active sign-in attempt for the provider. */
        delete: operations["cancelAccountLogin"];
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/zipthink/v1/accounts/{id}/login/code": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        /** @description Submits the authorization code shown by Claude Console. */
        post: operations["submitAccountCode"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/zipthink/v1/accounts/{id}": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        post?: never;
        /** @description Signs out of ZipThink's own configuration folder for the provider. */
        delete: operations["disconnectAccount"];
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/zipthink/v1/think": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        /** @description Runs a prompt through three steps (shorten, think, expand) and streams events as text/event-stream. Browser session only; never mounted in remote mode; refused when privacy.local_only is true. */
        post: operations["runThink"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
}
export type webhooks = Record<string, never>;
export interface components {
    schemas: {
        SafeError: components["schemas"]["error.schema"];
        Handoff: components["schemas"]["handoff.schema"];
        Refusal: {
            error: components["schemas"]["error.schema"];
        };
        FieldError: {
            field: string;
            reason: string;
        };
        Session: {
            project_id: string;
            csrf_token: string;
            expires_in_seconds: number;
            /** @enum {string} */
            remote_role?: "viewer" | "reviewer" | "operator" | "admin";
        };
        SignIn: {
            code: string;
        };
        Connection: {
            alias: string;
            auth_kind: string;
            /** @enum {string} */
            status: "ready" | "missing_credential" | "disabled";
            env_name?: string;
            protocol?: string;
            local?: boolean;
            reason?: string;
        };
        ConnectionList: {
            items: components["schemas"]["Connection"][];
        };
        ProtocolRoute: {
            protocol: string;
            path: string;
            /** @enum {string} */
            status: "ready" | "missing_credential" | "disabled";
            env_name?: string;
            reason?: string;
        };
        Capability: {
            id: string;
            provider: string;
            model: string;
            protocol: string;
            endpoint: string;
            api_version: string;
            features: string[];
            native: boolean;
            allow: ("input_edit" | "output_render")[];
            reason: string;
            fixture_id: string;
            disabled: boolean;
        };
        Capabilities: {
            protocols: components["schemas"]["ProtocolRoute"][];
            items: components["schemas"]["Capability"][];
        };
        /** @enum {string} */
        Delivery: "not_sent" | "unknown" | "incomplete" | "completed";
        /** @enum {string} */
        TaskOutcome: "unknown" | "succeeded" | "failed";
        Costs: {
            known_nanousd: number | null;
            estimated_nanousd: number | null;
            unresolved_attempts: number;
            unresolved_bound_nanousd: number | null;
            pending_attempts: number;
            ledger_conflicts: number;
        };
        RunRoute: {
            model: string;
            policy_revision: string;
            policy_mode: string;
            reason: string;
            alternatives: string[];
        };
        TraceSummary: {
            trace_id: string;
            run_id: string;
            task_id: string;
            session_id: string | null;
            endpoint: string;
            created_at_unix_ms: number;
            route: components["schemas"]["RunRoute"] | null;
            transport: {
                delivery: components["schemas"]["Delivery"] | null;
                reason_code: string | null;
            };
            success: components["schemas"]["TaskOutcome"];
            timing: {
                first_content_ms: number | null;
                total_ms: number | null;
            };
            attempt_count: number;
            cost: components["schemas"]["Costs"];
        };
        Measure: {
            /** @enum {string} */
            state: "absent";
        } | {
            /** @enum {string} */
            state: "unknown";
        } | {
            /** @enum {string} */
            state: "estimated" | "measured";
            value: number;
        };
        Usage: {
            input_tokens: components["schemas"]["Measure"];
            cache_read_tokens: components["schemas"]["Measure"];
            cache_write_tokens: components["schemas"]["Measure"];
            output_tokens: components["schemas"]["Measure"];
            reasoning_tokens: components["schemas"]["Measure"];
        };
        Attempt: {
            attempt_id: string;
            number: number;
            state: string;
            created_at_unix_ms: number;
            dispatched_at_unix_ms: number | null;
            cost: {
                /** @enum {string} */
                status: "known" | "unresolved" | "pending" | "not_sent";
                amount_nanousd: number | null;
                basis: ("receipt" | "usage" | "local") | null;
                estimated_nanousd: number | null;
                reserved_bound_nanousd: number | null;
            };
            usage: components["schemas"]["Usage"] | null;
            ledger_conflict: boolean;
            local?: {
                connection: string;
                model_digest: string;
                elapsed_ms: number | null;
            };
        };
        Step: {
            seq: number;
            at_unix_ms: number;
            stage: string;
            /** @enum {string} */
            type: "route_choice" | "attempt" | "usage" | "retry" | "cancellation" | "terminal" | "stage";
            attempt_id?: string;
            phase?: string;
            kind?: string;
            number?: number;
            model?: string;
            policy_revision?: string;
            policy_mode?: string;
            reason?: string;
            alternatives?: string[];
            usage?: components["schemas"]["Usage"];
            reason_code?: string | null;
            failed?: boolean;
            delivery?: components["schemas"]["Delivery"] | null;
        };
        ChangeRecord: {
            /** @enum {string} */
            sent: "original" | "reduced";
            reason: string;
            notes: string[];
            token_method: string;
            original_size: number;
            sent_size: number;
            changes: {
                id: string;
                /** @enum {string} */
                operation: "repeat" | "omission" | "brief";
                restored: boolean;
                sources: {
                    id: string;
                    /** @enum {string} */
                    role: "replaced" | "kept" | "evidence";
                    block: string;
                    start: number;
                    end: number;
                }[];
            }[];
            /** @enum {string} */
            decision: "not_made" | "accepted" | "rejected";
            /** @enum {string} */
            answer: "provider_reply" | "verified_candidate" | "checked_template" | "no_safe_output" | "not_received";
            rejection: {
                /** @enum {string} */
                stage: "decision" | "rendering";
                checks: string[];
                attempt_id: string | null;
            } | null;
            attempt_id: string | null;
        };
        Outcome: {
            revision: number;
            /** @enum {string} */
            kind: "caller" | "evaluator";
            result: components["schemas"]["TaskOutcome"];
            source: string;
            evidence: string;
            recorded_at_unix_ms: number;
        };
        RecordedOutcome: components["schemas"]["Outcome"] & {
            task_id: string;
        };
        OutcomeRequest: {
            /** @enum {string} */
            kind: "caller" | "evaluator";
            result: components["schemas"]["TaskOutcome"];
            source: string;
            evidence: string;
            idempotency_key: string;
        };
        TraceDetail: {
            trace_id: string;
            run_id: string;
            task_id: string;
            session_id: string | null;
            endpoint: string;
            created_at_unix_ms: number;
            route: components["schemas"]["RunRoute"] | null;
            transport: {
                delivery: components["schemas"]["Delivery"] | null;
                reason_code: string | null;
            };
            success: components["schemas"]["TaskOutcome"];
            timing: {
                first_content_ms: number | null;
                total_ms: number | null;
            };
            attempt_count: number;
            cost: components["schemas"]["Costs"];
            caller_outcome: components["schemas"]["Outcome"] | null;
            evaluator_result: components["schemas"]["Outcome"] | null;
            capture: {
                /** @enum {string} */
                request: "captured" | "expired" | "deleted" | "not_captured";
                /** @enum {string} */
                sent: "captured" | "expired" | "deleted" | "not_captured";
                /** @enum {string} */
                decision: "captured" | "expired" | "deleted" | "not_captured";
                /** @enum {string} */
                response: "captured" | "expired" | "deleted" | "not_captured";
            };
            changes: components["schemas"]["ChangeRecord"] | null;
            attempts: components["schemas"]["Attempt"][];
            timeline: components["schemas"]["Step"][];
        };
        TracePage: {
            items: components["schemas"]["TraceSummary"][];
            next_cursor: string | null;
        };
        TaskSummary: {
            task_id: string;
            session_id: string | null;
            created_at_unix_ms: number;
            success: components["schemas"]["TaskOutcome"];
            caller_outcome: components["schemas"]["Outcome"] | null;
            evaluator_result: components["schemas"]["Outcome"] | null;
            run_count: number;
            cost: components["schemas"]["Costs"];
        };
        TaskPage: {
            items: components["schemas"]["TaskSummary"][];
            next_cursor: string | null;
        };
        SessionSummary: {
            session_id: string;
            created_at_unix_ms: number;
            task_count: number;
            run_count: number;
        };
        SessionPage: {
            items: components["schemas"]["SessionSummary"][];
            next_cursor: string | null;
        };
        ContentPage: {
            version: string;
            text: string;
            ranges: {
                source: string;
                start: number;
                end: number;
            }[];
            unlocated: string[];
            next_cursor: string | null;
            expires_at_unix_ms: number;
        };
        ContentDeleted: {
            /** @enum {string} */
            access: "denied";
            cleanup_pending: number;
            /** @enum {string} */
            backups: "not_purged";
        };
        Privacy: {
            /** @enum {string} */
            storage: "none" | "metadata";
            capture: boolean;
            content_ttl_ms: number | null;
            cleanup_pending: number;
            can_delete: boolean;
        };
        /** @enum {string} */
        JobMode: "offline" | "paid";
        /** @enum {string} */
        JobState: "queued" | "running" | "cancelling" | "completed" | "cancelled";
        /** @enum {string} */
        CellState: "queued" | "leased" | "sent" | "completed" | "failed" | "unresolved" | "cancelled";
        Suite: {
            digest: string;
            suite_id: string;
            revision: number;
            case_count: number;
            cases: string[];
        };
        Variant: {
            id: string;
            modes: components["schemas"]["JobMode"][];
            /** @enum {string} */
            group: "compression" | "model_change";
            model: string | null;
            priced: boolean;
            unavailable: string | null;
        };
        SuiteCatalog: {
            suites: components["schemas"]["Suite"][];
            variants: components["schemas"]["Variant"][];
            price_revision: string | null;
            max_repeats: number;
            max_cells: number;
        };
        ComparisonRequest: {
            suite_digest: string;
            variants: string[];
            repeats: number;
            mode: components["schemas"]["JobMode"];
            seed?: number;
            cache?: ("cold" | "warm")[];
            cap?: string | null;
            price_revision?: string | null;
            effort?: ("low" | "medium" | "high" | "xhigh" | "max") | null;
        };
        ComparisonCreated: {
            job_id: string;
            cells: number;
            mode: components["schemas"]["JobMode"];
            durable: boolean;
            outbound_calls: boolean;
            notice?: string;
        };
        Exposure: {
            settled_usd: string;
            held_usd: string;
            unresolved_usd: string;
        };
        Cell: {
            cell: number;
            case_id: string;
            variant: string;
            repeat: number;
            /** @enum {string} */
            cache_stratum: "cold" | "warm";
            state: components["schemas"]["CellState"];
            reason: string | null;
            attempts: string[];
            trace_id?: string;
        };
        Comparison: {
            job_id: string;
            state: components["schemas"]["JobState"];
            mode: components["schemas"]["JobMode"];
            durable: boolean;
            suite_digest: string;
            seed: number;
            repeats: number;
            cap: string | null;
            price_revision: string | null;
            last_event_id: number;
            cost: components["schemas"]["Exposure"];
            counts: {
                total: number;
                queued: number;
                leased: number;
                sent: number;
                completed: number;
                failed: number;
                unresolved: number;
                cancelled: number;
            };
            cells: components["schemas"]["Cell"][];
            helper?: {
                model: string | null;
                encoder: string;
            };
            judge_cost?: components["schemas"]["Exposure"];
        };
        ComparisonEvent: {
            seq: number;
            kind: string;
            at_unix_ms: number;
            cell?: number;
        };
        /** @description Job metrics and optional transfer receipts keyed by trial ordinal. Hop costs are nanodollars. */
        Report: components["schemas"]["report.schema"];
        ReviewPart: {
            /** @enum {string} */
            kind: "text";
            /** @enum {string} */
            trust: "instruction" | "untrusted";
            text: string;
        } | {
            /** @enum {string} */
            kind: "attachment";
            /** @enum {string} */
            trust: "instruction" | "untrusted";
            name: string;
            text: string;
        } | {
            /** @enum {string} */
            kind: "tool_call";
            call_id: string;
            name: string;
            arguments: string;
        } | {
            /** @enum {string} */
            kind: "tool_result";
            call_id: string;
            is_error: boolean;
            content: string;
        };
        ReviewItem: {
            id: string;
            /** @enum {string} */
            stage: "decision" | "final_output";
            /** @enum {string} */
            role: "reviewer" | "adjudicator";
            version: number;
            task: {
                messages: {
                    /** @enum {string} */
                    role: "system" | "user" | "assistant";
                    parts: components["schemas"]["ReviewPart"][];
                }[];
            };
            answer: string | null;
            /** @enum {string} */
            answer_status: "available" | "no_stored_text";
            rubric: {
                id: string;
                class: string;
                /** @enum {string} */
                severity: "critical" | "major";
                question: string;
            }[];
        };
        ReviewList: {
            items: components["schemas"]["ReviewItem"][];
            open: number;
        };
        ReviewSubmission: {
            version: number;
            labels: {
                [key: string]: "pass" | "fail" | "inconclusive";
            };
        };
        Reviewed: {
            id: string;
            version: number;
        };
        AllowanceWindow: {
            connection: string;
            source_id: string;
            window_id: string;
            revision: number;
            /** @enum {string} */
            unit: "requests" | "messages" | "tokens" | "percent" | "credits";
            /** @enum {string} */
            origin: "provider_signal" | "manual";
            observed_at_unix_ms: number;
            start_unix_ms: number;
            end_unix_ms: number;
            allowance?: number | null;
            observed?: number | null;
            reset_at_unix_ms?: number | null;
            exhausted_at_unix_ms?: number | null;
            compute_ms?: number | null;
            local_rate_nanousd_per_hour?: number | null;
        };
        AllowanceRevision: {
            recorded_at_unix_ms: number;
            recorded_by: string;
            connection: string;
            source_id: string;
            window_id: string;
            revision: number;
            /** @enum {string} */
            unit: "requests" | "messages" | "tokens" | "percent" | "credits";
            /** @enum {string} */
            origin: "provider_signal" | "manual";
            observed_at_unix_ms: number;
            start_unix_ms: number;
            end_unix_ms: number;
            allowance: number | null;
            observed: number | null;
            reset_at_unix_ms: number | null;
            exhausted_at_unix_ms: number | null;
            compute_ms: number | null;
            local_rate_nanousd_per_hour: number | null;
        };
        WindowReport: {
            recorded_at_unix_ms: number;
            recorded_by: string;
            connection: string;
            source_id: string;
            window_id: string;
            revision: number;
            /** @enum {string} */
            unit: "requests" | "messages" | "tokens" | "percent" | "credits";
            /** @enum {string} */
            origin: "provider_signal" | "manual";
            observed_at_unix_ms: number;
            start_unix_ms: number;
            end_unix_ms: number;
            allowance: number | null;
            observed: number | null;
            reset_at_unix_ms: number | null;
            exhausted_at_unix_ms: number | null;
            compute_ms: number | null;
            local_rate_nanousd_per_hour: number | null;
            unit_label: string;
            partial: boolean;
            utilization: {
                numerator: number;
                denominator: number;
                value: number;
            } | null;
            completed_tasks: number;
            metered_tasks: number;
            tasks_per_unit: {
                numerator: number;
                denominator: number;
                value: number;
            } | null;
            tasks_spanning_reset: number;
            spanning_reset_task_ids: string[];
            time_to_limit_ms: number | null;
            local: {
                compute_ms: number | null;
                operator_supplied: {
                    basis: string;
                    rate_nanousd_per_hour: number;
                    cost_nanousd: number | null;
                } | null;
            } | null;
            metered_helpers: components["schemas"]["Costs"];
            earlier_revisions: components["schemas"]["AllowanceRevision"][];
        };
        AllowancePage: {
            subscription: components["schemas"]["WindowReport"][];
            local: components["schemas"]["WindowReport"][];
            /** @enum {string} */
            task_scope: "project";
            next_cursor: string | null;
        };
        AllowanceImported: {
            stored: boolean;
            active_revision: number;
        };
        Bypass: {
            enabled: boolean;
            revision: number;
            reason_code: string | null;
            actor: string | null;
            changed_at_unix_ms: number | null;
            durable: boolean;
        };
        BypassChange: {
            enabled: boolean;
            reason_code: string;
            revision: number;
        };
        Plan: {
            revision: {
                policy: string;
                rates: string;
                approval: string | null;
                bypass: number;
            };
            bypass: boolean;
            selected: {
                id: string;
                strategy: string;
                calls: {
                    role: string;
                    connection: string;
                    model: string;
                }[];
                expected: {
                    low: number;
                    high: number;
                } | null;
                exposure: number | null;
                latency_ms: {
                    low: number;
                    high: number;
                } | null;
            } | null;
            primary_reason: string;
            candidates: {
                id: string;
                strategy: string;
                reasons: string[];
            }[];
            protected_counts: {
                blocks: number;
                exact_blocks: number;
                protected: {
                    [key: string]: number;
                };
                eligible_ranges: number;
                eligible_bytes: number;
            } | null;
            allowable_changes: {
                transforms: ("input_edit" | "output_render")[];
                eligible: {
                    start: number;
                    end: number;
                }[];
                local_cleanup: {
                    transform: string;
                    block: number;
                    bytes: {
                        start: number;
                        end: number;
                    };
                    restored: boolean;
                }[];
            } | null;
            estimates: {
                id: string;
                cost_usd: {
                    low: number;
                    high: number;
                } | null;
                max_cost_usd: number | null;
                latency_ms: {
                    low: number;
                    high: number;
                } | null;
                /** @enum {string} */
                confidence: "low" | "calibrated";
                uncertainty: string[];
            }[];
        };
        PreviewRequest: {
            request: {
                [key: string]: unknown;
            };
            options?: {
                policy?: string | null;
                policy_revision?: string | null;
                mode?: string | null;
                strategy?: string | null;
                max_spend_usd?: string | null;
                deadline_ms?: number | null;
            };
        };
        Sourced: {
            field: string;
            value: unknown;
            /** @enum {string} */
            layer: "default" | "installation" | "project" | "workload" | "request";
        };
        PolicyDocument: components["schemas"]["policy.schema"];
        PolicyList: {
            version: number;
            installation: components["schemas"]["Sourced"][];
            policies: {
                id: string;
                active: string | null;
                problem: components["schemas"]["FieldError"] | null;
            }[];
        };
        PolicyRevision: {
            revision: string;
            parent: string | null;
            actor: string;
            reason_code: string;
            created_at_unix_ms: number;
        };
        PolicyEvent: {
            audit_id: string;
            action: string;
            revision: string;
            previous: string | null;
            effective_revision: string;
            evidence_id: string | null;
            actor: string;
            reason_code: string;
            at_unix_ms: number;
        };
        Policy: {
            version: number;
            id: string;
            active: string | null;
            problem: components["schemas"]["FieldError"] | null;
            revisions: components["schemas"]["PolicyRevision"][];
            history: components["schemas"]["PolicyEvent"][];
        };
        PolicyChecked: {
            revision: string;
            effective_revision: string;
            needs_approval: boolean;
            effective: components["schemas"]["Sourced"][];
            document: components["schemas"]["policy.schema"];
        };
        PolicySaved: {
            revision: string;
            created: boolean;
            effective_revision: string;
        };
        PolicyActivation: {
            revision: string;
            expected_active: string | null;
            evidence_id?: string | null;
            reason_code?: string | null;
        };
        PolicyActivated: {
            active: string;
            audit_id: string;
        };
        PolicyConflict: {
            error: components["schemas"]["error.schema"];
            active?: string | null;
        };
        PlaygroundTargets: {
            targets: {
                /** @enum {string} */
                id: "example" | "selected";
                connection: string;
                reason: string | null;
                models: string[];
            }[];
            max_tokens: number;
        };
        PlaygroundDraft: {
            /** @enum {string} */
            target: "example" | "selected";
            messages: {
                /** @enum {string} */
                role: "user" | "assistant";
                text: string;
            }[];
            model: string;
            stream: boolean;
            attachments?: {
                name: string;
                text: string;
            }[];
            policy?: string | null;
            audience?: string | null;
            cap?: string | null;
            session?: string | null;
        };
        PlaygroundSubmission: {
            /** @enum {string} */
            target: "example" | "selected";
            messages: {
                /** @enum {string} */
                role: "user" | "assistant";
                text: string;
            }[];
            model: string;
            stream: boolean;
            preview_revision: string;
            attachments?: {
                name: string;
                text: string;
            }[];
            policy?: string | null;
            audience?: string | null;
            cap?: string | null;
            session?: string | null;
        };
        PlaygroundPreview: {
            revision: string;
            /** @enum {string} */
            target: "example" | "selected";
            destination: {
                connection: string;
                origin: string;
            };
            model: string;
            max_tokens: number;
            max_cost_usd: string | null;
            cap: string | null;
            blocked: ("cost_unknown" | "above_cap") | null;
            audience: string;
            plan: components["schemas"]["Plan"];
        };
        AlreadySubmitted: {
            error: components["schemas"]["error.schema"];
            earlier_trace_id?: string | null;
        };
        AccessChange: {
            subject: string;
            service: boolean;
            /** @enum {string} */
            role: "viewer" | "reviewer" | "operator" | "admin";
            content: boolean;
            expires: number;
        };
        AccessEntry: {
            subject: string;
            service: boolean;
            /** @enum {string} */
            role: "viewer" | "reviewer" | "operator" | "admin";
            content: boolean;
            expires: number;
            revision: number;
        };
        AccessList: {
            entries: components["schemas"]["AccessEntry"][];
        };
        AccessResult: {
            secret: string | null;
        };
        OperationSpend: {
            confirmed_nanousd: number;
        };
        OperationHeld: {
            in_progress_nanousd: number;
            unknown_nanousd: number;
            unknown_attempts: number;
        };
        OperationAlert: {
            /** @enum {string} */
            name: "unknown_spend" | "throttling" | "stuck_cleanup" | "database_pressure" | "policy_errors";
            /** @enum {string} */
            state: "ok" | "firing" | "unavailable";
            value: number | null;
            threshold: number;
            window_seconds: number;
            runbook: string;
        };
        OperationSnapshot: {
            window: {
                since_unix_ms: number;
                at_unix_ms: number;
            };
            readiness: {
                /** @enum {string} */
                connection: "ready" | "not_ready";
                /** @enum {string} */
                storage: "ok" | "pressure" | "unavailable";
                /** @enum {string} */
                provider: "unknown" | "answering" | "failing";
            };
            queue: {
                running: number;
                queued_live: number;
                queued_jobs: number;
                buffered_bytes: number;
                overloaded: number;
                expired: number;
                limit_global: number;
                limit_project: number;
                limit_provider: number;
                saturation_percent: number;
            };
            attempts: {
                runs_admitted: number;
                runs_delivered: number;
                runs_failed: number;
                runs_client_gone: number;
                runs_per_minute: number;
                dispatched: number;
                settled: number;
                unresolved: number;
                retries: number;
                retry_percent: number;
            };
            failures: {
                refusals: number;
                rejected_transforms: number;
                recent_traces: string[];
            };
            spend: components["schemas"]["OperationSpend"] | null;
            held: components["schemas"]["OperationHeld"] | null;
            fallback: {
                attempts: number;
                percent: number;
            };
            purge_pending: number | null;
            bypass: {
                enabled: boolean;
                revision: number;
                changed_at_unix_ms: number | null;
            };
            latency: {
                /** @enum {string} */
                name: "queue" | "first_useful" | "end_to_end";
                protocol: string;
                count: number;
                mean_ms: number;
                p95_under_ms: number | null;
            }[];
            cache: {
                input_tokens: number;
                cache_read_tokens: number;
                cache_write_tokens: number;
                unreported_runs: number;
            };
            alerts: components["schemas"]["OperationAlert"][];
            export: boolean;
        };
        Promotion: {
            id: string;
            policy_id: string;
            revision: string;
            /** @description The frozen sample plan and its evidence key. */
            plan: Record<string, never>;
            job_id: string | null;
            evidence: string | null;
            studies: Record<string, never>[];
            decision: {
                /** @enum {string} */
                verdict: "pass" | "fail" | "inconclusive";
                checks: {
                    name: string;
                    /** @enum {string} */
                    verdict: "pass" | "fail" | "inconclusive";
                    reason?: string | null;
                    attested?: unknown;
                }[];
            } | null;
            attested: {
                drill: string;
                reference: string;
                date: string;
                actor: string;
            }[];
            invalidated: string | null;
            /** @description Why the record approves nothing now. Empty if it does. */
            blockers: string[];
            cohort: {
                revision: string;
                basis_points: number;
                started_at_unix_ms: number;
                rollback: string | null;
                paused: string | null;
                runs: number;
            } | null;
            active: boolean;
        };
        PromotionList: {
            promotions: components["schemas"]["Promotion"][];
            drills: string[];
        };
        PromotionPlan: {
            policy_id: string;
            revision: string;
            main_model: string;
            population: string;
            suite_digest: string;
            variant: string;
            pilot_discordance_basis_points: number;
            p95_budget_ms: number;
            expires_in_days: number;
            cohort_basis_points: number;
            window_ms: number;
            cohort_runs: number;
        };
        PromotionJob: {
            job_id: string;
        };
        PromotionAttestation: {
            drill: string;
            reference: string;
            date: string;
        };
        PromotionCritical: {
            reason_code?: string | null;
        };
        PromotionGrowth: {
            basis_points: number;
        };
        /** @enum {string} */
        AccountProviderId: "claude" | "codex";
        /** @enum {string} */
        AccountState: "not_installed" | "signed_out" | "signing_in" | "signed_in" | "blocked";
        /** @enum {string} */
        AccountLoginMethod: "browser" | "code";
        AccountModel: {
            id: string;
            name: string;
        };
        AccountStatus: {
            id: components["schemas"]["AccountProviderId"];
            state: components["schemas"]["AccountState"];
            email?: string | null;
            models: components["schemas"]["AccountModel"][];
            cheap?: string | null;
            smart?: string | null;
            login_id?: string | null;
            error?: string | null;
        };
        AccountList: {
            accounts: components["schemas"]["AccountStatus"][];
        };
        AccountLoginRequest: {
            method: components["schemas"]["AccountLoginMethod"];
        };
        AccountLoginStart: {
            login_id: string;
            url: string;
            user_code?: string | null;
        };
        AccountCodeRequest: {
            login_id: string;
            code: string;
        };
        /** @enum {string} */
        ThinkStepName: "shorten" | "think" | "expand";
        /** @enum {string} */
        ThinkFailureReason: "not_connected" | "usage_limit" | "model_unavailable" | "timed_out" | "empty_answer" | "stopped" | "provider_error";
        ThinkModelChoice: {
            account: components["schemas"]["AccountProviderId"];
            model: string;
        };
        ThinkRequest: {
            prompt: string;
            cheap: components["schemas"]["ThinkModelChoice"];
            smart: components["schemas"]["ThinkModelChoice"];
        };
        ThinkUsage: {
            input_tokens: number;
            cached_input_tokens: number;
            output_tokens: number;
        };
        ThinkStepStartedEvent: {
            step: components["schemas"]["ThinkStepName"];
            account: components["schemas"]["AccountProviderId"];
            model: string;
            instructions: string;
            input: string;
        };
        ThinkDeltaEvent: {
            step: components["schemas"]["ThinkStepName"];
            text: string;
        };
        ThinkStepDoneEvent: {
            step: components["schemas"]["ThinkStepName"];
            text: string;
            model: string | null;
            usage: components["schemas"]["ThinkUsage"] | null;
            ms: number;
            /** @enum {string|null} */
            note: "kept_original" | null;
        };
        ThinkDoneEvent: Record<string, never>;
        ThinkFailedEvent: {
            step: components["schemas"]["ThinkStepName"];
            reason: components["schemas"]["ThinkFailureReason"];
            message: string;
        };
        ThinkEvent: components["schemas"]["ThinkStepStartedEvent"] | components["schemas"]["ThinkDeltaEvent"] | components["schemas"]["ThinkStepDoneEvent"] | components["schemas"]["ThinkDoneEvent"] | components["schemas"]["ThinkFailedEvent"];
        /** SafeError */
        "error.schema": {
            /** @enum {unknown} */
            origin: "client" | "gateway" | "provider" | "network";
            /** @enum {unknown} */
            code: "malformed_request" | "invalid_id" | "unauthenticated" | "denied" | "not_found" | "conflict" | "too_large" | "unsupported_version" | "unsupported" | "budget_exceeded" | "capacity" | "cancelled" | "deadline" | "upstream_rejected" | "upstream_rate_limited" | "upstream_unavailable" | "transport" | "store_unavailable" | "internal";
            /** @enum {unknown} */
            stage: "authentication" | "validation" | "policy" | "budget" | "dispatch" | "upstream" | "delivery" | "storage" | "internal";
            retryable: boolean;
            /** @enum {unknown} */
            retry: "never" | "safe" | "backoff" | "ambiguous";
            /** @enum {unknown} */
            delivery: "not_sent" | "unknown" | "incomplete" | "completed";
            trace_id: string;
            upstream_status?: number;
            upstream_request_id?: string;
            fields?: {
                field: string;
                reason: string;
            }[];
        };
        exact: {
            numerator: number;
            denominator: number;
            decimal: string;
        };
        spend: {
            known: number;
            confirmed: number;
            estimated: number;
            unresolved_bound: number;
            unknown_charges: number;
        };
        quotient: {
            value: components["schemas"]["exact"];
            reason: null;
        } | {
            value: null;
            /** @enum {unknown} */
            reason: "measures_no_savings" | "not_metered" | "job_incomplete" | "no_baseline" | "unmatched_trials" | "unknown_charges" | "missing_outcomes" | "no_successes" | "zero_baseline" | "unknown_latency" | "too_large" | "too_few_families" | "too_many_invalid_draws";
        };
        latency: {
            known: number;
            unknown: number;
            median_ms: components["schemas"]["exact"] | null;
            p95_ms: number | null;
        };
        arm: {
            policy: string;
            /** @enum {unknown} */
            comparison: "compression" | "model_change";
            /** @enum {unknown} */
            billing_basis: "metered" | "subscription" | "local";
            tasks: number;
            successes: number;
            failures: number;
            missing_outcomes: number;
            critical_failures: number;
            spend: components["schemas"]["spend"] | null;
            cost_per_success_usd: components["schemas"]["quotient"];
            tokens: {
                input: number;
                cache_read: number;
                cache_write: number;
                output: number;
                attempts_without_usage: number;
            };
            first_useful: components["schemas"]["latency"];
            end_to_end: components["schemas"]["latency"];
        };
        interval: {
            lower: string | null;
            upper: string | null;
            valid_draws: number;
            invalid_draws: number;
            reason: ("measures_no_savings" | "not_metered" | "job_incomplete" | "no_baseline" | "unmatched_trials" | "unknown_charges" | "missing_outcomes" | "no_successes" | "zero_baseline" | "unknown_latency" | "too_large" | "too_few_families" | "too_many_invalid_draws") | null;
        };
        group: {
            /** @enum {unknown} */
            workload: "diagnosis" | "cited_answer" | "review" | "short_answer" | "json" | "patch" | "handoff" | "gateway";
            /** @enum {unknown} */
            comparison: "compression" | "model_change";
            policy: string;
            baseline_model: string | null;
            model: string;
            /** @enum {unknown} */
            cache_stratum: "cold" | "warm" | "unknown";
            matched_pairs: number;
            unmatched_pairs: number;
            independent_families: number;
            exclusions: {
                /** @enum {unknown} */
                reason: "comparable" | "model_change" | "partial" | "controls_differ" | "snapshot_differs" | "cache_differs" | "no_baseline";
                count: number;
            }[];
            direct: components["schemas"]["arm"] | null;
            candidate: components["schemas"]["arm"];
            savings_percent: components["schemas"]["quotient"];
            success_change_points: components["schemas"]["quotient"];
            p95_end_to_end_ratio: components["schemas"]["quotient"];
            uncertainty: {
                savings_percent: components["schemas"]["interval"];
                success_change_points: components["schemas"]["interval"];
                p95_end_to_end_ratio: components["schemas"]["interval"];
            };
            promotion: {
                eligible: boolean;
                reasons: string[];
            };
        };
        trial: {
            ordinal: number;
            case_id: string;
            family_id: string;
            /** @enum {unknown} */
            workload: "diagnosis" | "cited_answer" | "review" | "short_answer" | "json" | "patch" | "handoff" | "gateway";
            policy: string;
            repeat: number;
            /** @enum {unknown} */
            cache_stratum: "cold" | "warm";
            /** @enum {unknown} */
            observed_cache: "cold" | "warm" | "unknown";
            /** @enum {unknown} */
            state: "queued" | "leased" | "sent" | "completed" | "failed" | "unresolved" | "cancelled";
            verdict: ("comparable" | "model_change" | "partial" | "controls_differ" | "snapshot_differs" | "cache_differs" | "no_baseline") | null;
            /** @enum {unknown} */
            billing_basis: "metered" | "subscription" | "local";
            spend: components["schemas"]["spend"] | null;
            success: boolean | null;
            first_useful_ms: number | null;
            end_to_end_ms: number | null;
        };
        /**
         * ReportV1
         * @description One comparison job's economics, latency and uncertainty. Money is integer nanodollars; a ratio without a value carries its reason.
         */
        "report.schema": {
            transfers?: {
                ordinal: number;
                /** @enum {unknown} */
                depth: 1 | 3 | 5;
                receiver_revision: string;
                hops: {
                    hop: number;
                    facts: {
                        /** @enum {unknown} */
                        id: "no_edit" | "timeout_ms" | "deploy";
                        /** @enum {unknown} */
                        status: "intact" | "missing" | "incorrect" | "unsupported";
                        changed: boolean;
                        first_loss: number | null;
                        recovered: boolean;
                    }[];
                    evidence: boolean;
                    deployed: boolean | null;
                    unknown: boolean;
                    success: boolean;
                    elapsed_ms: number;
                    request_bytes: number;
                    cost: number | null;
                    tokens: {
                        input: number;
                        cache_read: number;
                        cache_write: number;
                        output: number;
                    } | null;
                }[];
            }[];
            /** @constant */
            version: "1";
            report_id: string;
            /** @enum {unknown} */
            job_state: "queued" | "running" | "cancelling" | "completed" | "cancelled";
            /** @enum {unknown} */
            mode: "offline" | "paid";
            /** @enum {unknown} */
            evidence: "offline" | "mock" | "metered";
            /** @enum {unknown} */
            label: "metered" | "measures no savings";
            /** @constant */
            currency: "USD";
            suite_digest: string;
            seed: number;
            repeats: number;
            price_revision: string | null;
            method: {
                bootstrap: string;
                seed: number;
                draws: number;
                confidence_percent: number;
                min_families: number;
            };
            inputs: {
                trials: string;
                outcomes: string;
                settlements: string;
                times: string;
            };
            completeness: {
                complete: boolean;
                cells: number;
                completed: number;
                failed: number;
                unresolved: number;
                cancelled: number;
                pending: number;
                unknown_charges: number;
                missing_outcomes: number;
                unknown_first_useful: number;
                unknown_end_to_end: number;
            };
            policy_spend: components["schemas"]["spend"];
            job_overhead: components["schemas"]["spend"];
            job_bill: components["schemas"]["spend"];
            arms: components["schemas"]["arm"][];
            subscription: components["schemas"]["arm"][];
            local: components["schemas"]["arm"][];
            groups: components["schemas"]["group"][];
            trials: components["schemas"]["trial"][];
            $defs: {
                spend: {
                    known: number;
                    confirmed: number;
                    estimated: number;
                    unresolved_bound: number;
                    unknown_charges: number;
                };
                exact: {
                    numerator: number;
                    denominator: number;
                    decimal: string;
                };
                quotient: {
                    value: components["schemas"]["exact"];
                    reason: null;
                } | {
                    value: null;
                    /** @enum {unknown} */
                    reason: "measures_no_savings" | "not_metered" | "job_incomplete" | "no_baseline" | "unmatched_trials" | "unknown_charges" | "missing_outcomes" | "no_successes" | "zero_baseline" | "unknown_latency" | "too_large" | "too_few_families" | "too_many_invalid_draws";
                };
                latency: {
                    known: number;
                    unknown: number;
                    median_ms: components["schemas"]["exact"] | null;
                    p95_ms: number | null;
                };
                arm: {
                    policy: string;
                    /** @enum {unknown} */
                    comparison: "compression" | "model_change";
                    /** @enum {unknown} */
                    billing_basis: "metered" | "subscription" | "local";
                    tasks: number;
                    successes: number;
                    failures: number;
                    missing_outcomes: number;
                    critical_failures: number;
                    spend: components["schemas"]["spend"] | null;
                    cost_per_success_usd: components["schemas"]["quotient"];
                    tokens: {
                        input: number;
                        cache_read: number;
                        cache_write: number;
                        output: number;
                        attempts_without_usage: number;
                    };
                    first_useful: components["schemas"]["latency"];
                    end_to_end: components["schemas"]["latency"];
                };
                interval: {
                    lower: string | null;
                    upper: string | null;
                    valid_draws: number;
                    invalid_draws: number;
                    reason: ("measures_no_savings" | "not_metered" | "job_incomplete" | "no_baseline" | "unmatched_trials" | "unknown_charges" | "missing_outcomes" | "no_successes" | "zero_baseline" | "unknown_latency" | "too_large" | "too_few_families" | "too_many_invalid_draws") | null;
                };
                group: {
                    /** @enum {unknown} */
                    workload: "diagnosis" | "cited_answer" | "review" | "short_answer" | "json" | "patch" | "handoff" | "gateway";
                    /** @enum {unknown} */
                    comparison: "compression" | "model_change";
                    policy: string;
                    baseline_model: string | null;
                    model: string;
                    /** @enum {unknown} */
                    cache_stratum: "cold" | "warm" | "unknown";
                    matched_pairs: number;
                    unmatched_pairs: number;
                    independent_families: number;
                    exclusions: {
                        /** @enum {unknown} */
                        reason: "comparable" | "model_change" | "partial" | "controls_differ" | "snapshot_differs" | "cache_differs" | "no_baseline";
                        count: number;
                    }[];
                    direct: components["schemas"]["arm"] | null;
                    candidate: components["schemas"]["arm"];
                    savings_percent: components["schemas"]["quotient"];
                    success_change_points: components["schemas"]["quotient"];
                    p95_end_to_end_ratio: components["schemas"]["quotient"];
                    uncertainty: {
                        savings_percent: components["schemas"]["interval"];
                        success_change_points: components["schemas"]["interval"];
                        p95_end_to_end_ratio: components["schemas"]["interval"];
                    };
                    promotion: {
                        eligible: boolean;
                        reasons: string[];
                    };
                };
                trial: {
                    ordinal: number;
                    case_id: string;
                    family_id: string;
                    /** @enum {unknown} */
                    workload: "diagnosis" | "cited_answer" | "review" | "short_answer" | "json" | "patch" | "handoff" | "gateway";
                    policy: string;
                    repeat: number;
                    /** @enum {unknown} */
                    cache_stratum: "cold" | "warm";
                    /** @enum {unknown} */
                    observed_cache: "cold" | "warm" | "unknown";
                    /** @enum {unknown} */
                    state: "queued" | "leased" | "sent" | "completed" | "failed" | "unresolved" | "cancelled";
                    verdict: ("comparable" | "model_change" | "partial" | "controls_differ" | "snapshot_differs" | "cache_differs" | "no_baseline") | null;
                    /** @enum {unknown} */
                    billing_basis: "metered" | "subscription" | "local";
                    spend: components["schemas"]["spend"] | null;
                    success: boolean | null;
                    first_useful_ms: number | null;
                    end_to_end_ms: number | null;
                };
            };
        };
        /** PartialPolicy */
        "policy.schema": {
            allow_main_model_substitution?: boolean;
            exact_spans?: ("code" | "diff" | "quote" | "identifier" | "number" | "date" | "negation" | "schema")[];
            limits?: {
                deadline_ms?: number;
                max_extra_calls?: number;
                max_recovery_rounds?: number;
                max_repairs?: number;
                max_spend_usd?: string | number;
                min_estimated_savings_fraction?: string | number;
            };
            /** @enum {unknown} */
            mode?: "observe" | "compare" | "active";
            models?: {
                allowed?: string[];
                compressor?: string;
                main?: string;
                renderer?: string;
            };
            output?: {
                /** @enum {unknown} */
                audience?: "human" | "agent";
                /** @enum {unknown} */
                format?: "auto" | "exact";
                /** @enum {unknown} */
                streaming?: "preserve" | "buffered";
            };
            preserve_cached_prefix?: boolean;
            privacy?: {
                allowed_connections?: string[];
                capture_content?: boolean;
                local_only?: boolean;
                /** @enum {unknown} */
                source_retention?: "request" | "task" | "session";
                /** @enum {unknown} */
                storage?: "none" | "metadata";
            };
            protect_current_user_message?: boolean;
            /** @enum {unknown} */
            strategy?: "direct" | "input" | "output" | "both" | "handoff" | "adaptive";
            /** @constant */
            version: 1;
        };
        text: string;
        /** @description A source alias of the run and 1-based inclusive lines. */
        citation: string;
        claim: {
            claim: components["schemas"]["text"];
            evidence: components["schemas"]["citation"][];
            /** @enum {unknown} */
            support: "supported" | "uncertain";
        };
        action: {
            action: string;
            target: string;
            /** @enum {unknown} */
            state: "requested" | "confirmed" | "failed" | "unresolved";
        };
        reference: {
            /** @enum {unknown} */
            kind: "source" | "artifact";
            name: string;
            revision?: number;
            available: boolean;
            ref?: string;
        };
        /**
         * HandoffV1
         * @description A validated decision for an authorized agent that opted in. It is derived from the provider's response, not that response, and holds no usage. A ref is a scoped reference, never a grant: the store checks every read. support uncertain means neither shown nor refuted.
         */
        "handoff.schema": {
            version: string;
            decision: {
                /** @enum {unknown} */
                task: "explain_ci_failure" | "cited_answer" | "review" | "short_answer";
                findings: components["schemas"]["claim"][];
                exceptions: components["schemas"]["claim"][];
                recommendations: components["schemas"]["text"][];
                actions_taken: components["schemas"]["action"][];
            };
            provenance: {
                /** @constant */
                derived: true;
                decision_digest: string;
                profile_version: number;
            };
            recipient_scope: {
                /** @constant */
                audience: "agent";
                project: string;
                principal: string;
                session?: string;
            };
            availability: components["schemas"]["reference"][];
            /** @enum {unknown} */
            status: "answered" | "diagnosed" | "verified" | "conflict" | "uncertain" | "incomplete" | "clarification_needed" | "refused";
            unknowns: components["schemas"]["text"][];
            $defs: {
                text: string;
                /** @description A source alias of the run and 1-based inclusive lines. */
                citation: string;
                action: {
                    action: string;
                    target: string;
                    /** @enum {unknown} */
                    state: "requested" | "confirmed" | "failed" | "unresolved";
                };
                claim: {
                    claim: components["schemas"]["text"];
                    evidence: components["schemas"]["citation"][];
                    /** @enum {unknown} */
                    support: "supported" | "uncertain";
                };
                reference: {
                    /** @enum {unknown} */
                    kind: "source" | "artifact";
                    name: string;
                    revision?: number;
                    available: boolean;
                    ref?: string;
                };
            };
        };
    };
    responses: {
        /** @description ZipThink refused the request. */
        Refused: {
            headers: {
                "x-zipthink-trace-id": components["headers"]["TraceId"];
                [name: string]: unknown;
            };
            content: {
                "application/json": components["schemas"]["Refusal"];
            };
        };
    };
    parameters: {
        /** @description Opaque next_cursor of the page before. */
        Cursor: string;
    };
    requestBodies: never;
    headers: {
        /** @description The trace ID of this answer. */
        TraceId: string;
    };
    pathItems: never;
}
export type $defs = Record<string, never>;
export interface operations {
    getSession: {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description Done. */
            200: {
                headers: {
                    "x-zipthink-trace-id": components["headers"]["TraceId"];
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["Session"];
                };
            };
            default: components["responses"]["Refused"];
        };
    };
    signIn: {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["SignIn"];
            };
        };
        responses: {
            /** @description Done. */
            200: {
                headers: {
                    "x-zipthink-trace-id": components["headers"]["TraceId"];
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["Session"];
                };
            };
            default: components["responses"]["Refused"];
        };
    };
    signOut: {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description Done. */
            204: {
                headers: {
                    "x-zipthink-trace-id": components["headers"]["TraceId"];
                    [name: string]: unknown;
                };
                content?: never;
            };
            default: components["responses"]["Refused"];
        };
    };
    listConnections: {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description Done. */
            200: {
                headers: {
                    "x-zipthink-trace-id": components["headers"]["TraceId"];
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ConnectionList"];
                };
            };
            default: components["responses"]["Refused"];
        };
    };
    getCapabilities: {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description Done. */
            200: {
                headers: {
                    "x-zipthink-trace-id": components["headers"]["TraceId"];
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["Capabilities"];
                };
            };
            default: components["responses"]["Refused"];
        };
    };
    listSessions: {
        parameters: {
            query?: {
                from?: number;
                to?: number;
                limit?: number;
                /** @description Opaque next_cursor of the page before. */
                cursor?: components["parameters"]["Cursor"];
            };
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description Done. */
            200: {
                headers: {
                    "x-zipthink-trace-id": components["headers"]["TraceId"];
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["SessionPage"];
                };
            };
            default: components["responses"]["Refused"];
        };
    };
    listTasks: {
        parameters: {
            query?: {
                session?: string;
                outcome?: string;
                from?: number;
                to?: number;
                limit?: number;
                /** @description Opaque next_cursor of the page before. */
                cursor?: components["parameters"]["Cursor"];
            };
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description Done. */
            200: {
                headers: {
                    "x-zipthink-trace-id": components["headers"]["TraceId"];
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["TaskPage"];
                };
            };
            default: components["responses"]["Refused"];
        };
    };
    recordTaskOutcome: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                id: string;
            };
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["OutcomeRequest"];
            };
        };
        responses: {
            /** @description Done. */
            200: {
                headers: {
                    "x-zipthink-trace-id": components["headers"]["TraceId"];
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["RecordedOutcome"];
                };
            };
            default: components["responses"]["Refused"];
        };
    };
    listTraces: {
        parameters: {
            query?: {
                session?: string;
                task?: string;
                model?: string;
                policy?: string;
                outcome?: string;
                delivery?: string;
                from?: number;
                to?: number;
                limit?: number;
                /** @description Opaque next_cursor of the page before. */
                cursor?: components["parameters"]["Cursor"];
            };
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description Done. */
            200: {
                headers: {
                    "x-zipthink-trace-id": components["headers"]["TraceId"];
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["TracePage"];
                };
            };
            default: components["responses"]["Refused"];
        };
    };
    getTrace: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                id: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description Done. */
            200: {
                headers: {
                    "x-zipthink-trace-id": components["headers"]["TraceId"];
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["TraceDetail"];
                };
            };
            default: components["responses"]["Refused"];
        };
    };
    getTraceContent: {
        parameters: {
            query: {
                stage: "request" | "sent" | "decision" | "response";
                /** @description Opaque next_cursor of the page before. */
                cursor?: components["parameters"]["Cursor"];
            };
            header?: never;
            path: {
                id: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description Done. */
            200: {
                headers: {
                    "x-zipthink-trace-id": components["headers"]["TraceId"];
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ContentPage"];
                };
            };
            default: components["responses"]["Refused"];
        };
    };
    deleteTraceContent: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                id: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description Done. */
            200: {
                headers: {
                    "x-zipthink-trace-id": components["headers"]["TraceId"];
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ContentDeleted"];
                };
            };
            default: components["responses"]["Refused"];
        };
    };
    getPrivacy: {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description Done. */
            200: {
                headers: {
                    "x-zipthink-trace-id": components["headers"]["TraceId"];
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["Privacy"];
                };
            };
            default: components["responses"]["Refused"];
        };
    };
    listSuites: {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description Done. */
            200: {
                headers: {
                    "x-zipthink-trace-id": components["headers"]["TraceId"];
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["SuiteCatalog"];
                };
            };
            default: components["responses"]["Refused"];
        };
    };
    createComparison: {
        parameters: {
            query?: never;
            header: {
                /** @description Chosen by the caller and reused only for the same submission. */
                "idempotency-key": string;
            };
            path?: never;
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["ComparisonRequest"];
            };
        };
        responses: {
            /** @description Done. */
            202: {
                headers: {
                    "x-zipthink-trace-id": components["headers"]["TraceId"];
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ComparisonCreated"];
                };
            };
            default: components["responses"]["Refused"];
        };
    };
    getComparison: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                id: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description Done. */
            200: {
                headers: {
                    "x-zipthink-trace-id": components["headers"]["TraceId"];
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["Comparison"];
                };
            };
            default: components["responses"]["Refused"];
        };
    };
    followComparisonEvents: {
        parameters: {
            query?: {
                after?: number;
            };
            header?: {
                "last-event-id"?: number;
            };
            path: {
                id: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description Frames of id, event and data; data is a ComparisonEvent. */
            200: {
                headers: {
                    "x-zipthink-trace-id": components["headers"]["TraceId"];
                    [name: string]: unknown;
                };
                content: {
                    "text/event-stream": string;
                };
            };
            /** @description The job is done and nothing follows the cursor. */
            204: {
                headers: {
                    "x-zipthink-trace-id": components["headers"]["TraceId"];
                    [name: string]: unknown;
                };
                content?: never;
            };
            default: components["responses"]["Refused"];
        };
    };
    cancelComparison: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                id: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description Done. */
            200: {
                headers: {
                    "x-zipthink-trace-id": components["headers"]["TraceId"];
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["Comparison"];
                };
            };
            default: components["responses"]["Refused"];
        };
    };
    getReport: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                id: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description Done. */
            200: {
                headers: {
                    "x-zipthink-trace-id": components["headers"]["TraceId"];
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["report.schema"];
                };
            };
            default: components["responses"]["Refused"];
        };
    };
    listReviews: {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description Done. */
            200: {
                headers: {
                    "x-zipthink-trace-id": components["headers"]["TraceId"];
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ReviewList"];
                };
            };
            default: components["responses"]["Refused"];
        };
    };
    submitReview: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                id: string;
            };
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["ReviewSubmission"];
            };
        };
        responses: {
            /** @description Done. */
            200: {
                headers: {
                    "x-zipthink-trace-id": components["headers"]["TraceId"];
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["Reviewed"];
                };
            };
            default: components["responses"]["Refused"];
        };
    };
    listAllowances: {
        parameters: {
            query?: {
                connection?: string;
                source?: string;
                unit?: string;
                from?: number;
                to?: number;
                limit?: number;
                /** @description Opaque next_cursor of the page before. */
                cursor?: components["parameters"]["Cursor"];
            };
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description Done. */
            200: {
                headers: {
                    "x-zipthink-trace-id": components["headers"]["TraceId"];
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["AllowancePage"];
                };
            };
            default: components["responses"]["Refused"];
        };
    };
    importAllowance: {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["AllowanceWindow"];
            };
        };
        responses: {
            /** @description Done. */
            200: {
                headers: {
                    "x-zipthink-trace-id": components["headers"]["TraceId"];
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["AllowanceImported"];
                };
            };
            default: components["responses"]["Refused"];
        };
    };
    getPlayground: {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description Done. */
            200: {
                headers: {
                    "x-zipthink-trace-id": components["headers"]["TraceId"];
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["PlaygroundTargets"];
                };
            };
            default: components["responses"]["Refused"];
        };
    };
    previewPlayground: {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["PlaygroundDraft"];
            };
        };
        responses: {
            /** @description Done. */
            200: {
                headers: {
                    "x-zipthink-trace-id": components["headers"]["TraceId"];
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["PlaygroundPreview"];
                };
            };
            default: components["responses"]["Refused"];
        };
    };
    runPlayground: {
        parameters: {
            query?: never;
            header: {
                /** @description Chosen by the caller and reused only for the same submission. */
                "idempotency-key": string;
            };
            path?: never;
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["PlaygroundSubmission"];
            };
        };
        responses: {
            /** @description The provider's reply, whole or streamed. */
            200: {
                headers: {
                    "x-zipthink-trace-id": components["headers"]["TraceId"];
                    [name: string]: unknown;
                };
                content: {
                    "application/json": unknown;
                    "text/event-stream": string;
                };
            };
            /** @description The preview is stale or the key was already submitted. */
            409: {
                headers: {
                    "x-zipthink-trace-id": components["headers"]["TraceId"];
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["AlreadySubmitted"];
                };
            };
            default: components["responses"]["Refused"];
        };
    };
    preview: {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["PreviewRequest"];
            };
        };
        responses: {
            /** @description Done. */
            200: {
                headers: {
                    "x-zipthink-trace-id": components["headers"]["TraceId"];
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["Plan"];
                };
            };
            default: components["responses"]["Refused"];
        };
    };
    getBypass: {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description Done. */
            200: {
                headers: {
                    "x-zipthink-trace-id": components["headers"]["TraceId"];
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["Bypass"];
                };
            };
            default: components["responses"]["Refused"];
        };
    };
    setBypass: {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["BypassChange"];
            };
        };
        responses: {
            /** @description Done. */
            200: {
                headers: {
                    "x-zipthink-trace-id": components["headers"]["TraceId"];
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["Bypass"];
                };
            };
            default: components["responses"]["Refused"];
        };
    };
    listPolicies: {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description Done. */
            200: {
                headers: {
                    "x-zipthink-trace-id": components["headers"]["TraceId"];
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["PolicyList"];
                };
            };
            default: components["responses"]["Refused"];
        };
    };
    getPolicy: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                id: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description Done. */
            200: {
                headers: {
                    "x-zipthink-trace-id": components["headers"]["TraceId"];
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["Policy"];
                };
            };
            default: components["responses"]["Refused"];
        };
    };
    validatePolicy: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                id: string;
            };
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["policy.schema"];
                "application/yaml": string;
            };
        };
        responses: {
            /** @description Done. */
            200: {
                headers: {
                    "x-zipthink-trace-id": components["headers"]["TraceId"];
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["PolicyChecked"];
                };
            };
            default: components["responses"]["Refused"];
        };
    };
    createPolicyRevision: {
        parameters: {
            query?: {
                reason_code?: string;
                expected_active?: string;
            };
            header?: never;
            path: {
                id: string;
            };
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["policy.schema"];
                "application/yaml": string;
            };
        };
        responses: {
            /** @description Done. */
            200: {
                headers: {
                    "x-zipthink-trace-id": components["headers"]["TraceId"];
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["PolicySaved"];
                };
            };
            default: components["responses"]["Refused"];
        };
    };
    exportPolicy: {
        parameters: {
            query?: {
                revision?: string;
            };
            header?: never;
            path: {
                id: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description Done. */
            200: {
                headers: {
                    "x-zipthink-trace-id": components["headers"]["TraceId"];
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["policy.schema"];
                };
            };
            default: components["responses"]["Refused"];
        };
    };
    activatePolicy: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                id: string;
            };
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["PolicyActivation"];
            };
        };
        responses: {
            /** @description Done. */
            200: {
                headers: {
                    "x-zipthink-trace-id": components["headers"]["TraceId"];
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["PolicyActivated"];
                };
            };
            /** @description Another revision is active. */
            409: {
                headers: {
                    "x-zipthink-trace-id": components["headers"]["TraceId"];
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["PolicyConflict"];
                };
            };
            default: components["responses"]["Refused"];
        };
    };
    rollbackPolicy: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                id: string;
            };
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["PolicyActivation"];
            };
        };
        responses: {
            /** @description Done. */
            200: {
                headers: {
                    "x-zipthink-trace-id": components["headers"]["TraceId"];
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["PolicyActivated"];
                };
            };
            /** @description Another revision is active. */
            409: {
                headers: {
                    "x-zipthink-trace-id": components["headers"]["TraceId"];
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["PolicyConflict"];
                };
            };
            default: components["responses"]["Refused"];
        };
    };
    listPromotions: {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description Done. */
            200: {
                headers: {
                    "x-zipthink-trace-id": components["headers"]["TraceId"];
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["PromotionList"];
                };
            };
            default: components["responses"]["Refused"];
        };
    };
    planPromotion: {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["PromotionPlan"];
            };
        };
        responses: {
            /** @description Done. */
            200: {
                headers: {
                    "x-zipthink-trace-id": components["headers"]["TraceId"];
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["Promotion"];
                };
            };
            default: components["responses"]["Refused"];
        };
    };
    getPromotion: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                id: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description Done. */
            200: {
                headers: {
                    "x-zipthink-trace-id": components["headers"]["TraceId"];
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["Promotion"];
                };
            };
            default: components["responses"]["Refused"];
        };
    };
    attachPromotionJob: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                id: string;
            };
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["PromotionJob"];
            };
        };
        responses: {
            /** @description Done. */
            200: {
                headers: {
                    "x-zipthink-trace-id": components["headers"]["TraceId"];
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["Promotion"];
                };
            };
            default: components["responses"]["Refused"];
        };
    };
    attestPromotion: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                id: string;
            };
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["PromotionAttestation"];
            };
        };
        responses: {
            /** @description Done. */
            200: {
                headers: {
                    "x-zipthink-trace-id": components["headers"]["TraceId"];
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["Promotion"];
                };
            };
            default: components["responses"]["Refused"];
        };
    };
    reportCriticalEvent: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                id: string;
            };
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["PromotionCritical"];
            };
        };
        responses: {
            /** @description Done. */
            200: {
                headers: {
                    "x-zipthink-trace-id": components["headers"]["TraceId"];
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["Promotion"];
                };
            };
            default: components["responses"]["Refused"];
        };
    };
    growPromotion: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                id: string;
            };
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["PromotionGrowth"];
            };
        };
        responses: {
            /** @description Done. */
            200: {
                headers: {
                    "x-zipthink-trace-id": components["headers"]["TraceId"];
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["Promotion"];
                };
            };
            default: components["responses"]["Refused"];
        };
    };
    runChatCompletions: {
        parameters: {
            query?: never;
            header?: {
                "x-zipthink-session"?: string;
                "x-zipthink-task"?: string;
                "x-zipthink-policy"?: string;
                "x-zipthink-mode"?: string;
                "x-zipthink-strategy"?: string;
                "x-zipthink-max-spend-usd"?: string;
                "x-zipthink-deadline-ms"?: string;
            };
            path?: never;
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": unknown;
            };
        };
        responses: {
            /** @description The provider's status, headers and body, unchanged. */
            200: {
                headers: {
                    "x-zipthink-trace-id": components["headers"]["TraceId"];
                    [name: string]: unknown;
                };
                content: {
                    "application/json": unknown;
                    "text/event-stream": string;
                };
            };
            /** @description A ZipThink refusal (Refusal, with the same trace ID as the header) or the provider's own error, unchanged. */
            default: {
                headers: {
                    "x-zipthink-trace-id": components["headers"]["TraceId"];
                    [name: string]: unknown;
                };
                content: {
                    "application/json": unknown;
                };
            };
        };
    };
    runResponses: {
        parameters: {
            query?: never;
            header?: {
                "x-zipthink-session"?: string;
                "x-zipthink-task"?: string;
                "x-zipthink-policy"?: string;
                "x-zipthink-mode"?: string;
                "x-zipthink-strategy"?: string;
                "x-zipthink-max-spend-usd"?: string;
                "x-zipthink-deadline-ms"?: string;
            };
            path?: never;
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": unknown;
            };
        };
        responses: {
            /** @description The provider's status, headers and body, unchanged. */
            200: {
                headers: {
                    "x-zipthink-trace-id": components["headers"]["TraceId"];
                    [name: string]: unknown;
                };
                content: {
                    "application/json": unknown;
                    "text/event-stream": string;
                };
            };
            /** @description A ZipThink refusal (Refusal, with the same trace ID as the header) or the provider's own error, unchanged. */
            default: {
                headers: {
                    "x-zipthink-trace-id": components["headers"]["TraceId"];
                    [name: string]: unknown;
                };
                content: {
                    "application/json": unknown;
                };
            };
        };
    };
    listAccess: {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description Done. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["AccessList"];
                };
            };
            /** @description Request refused. */
            400: {
                headers: {
                    [name: string]: unknown;
                };
                content?: never;
            };
            /** @description Request refused. */
            401: {
                headers: {
                    [name: string]: unknown;
                };
                content?: never;
            };
            /** @description Request refused. */
            403: {
                headers: {
                    [name: string]: unknown;
                };
                content?: never;
            };
            /** @description Request refused. */
            429: {
                headers: {
                    [name: string]: unknown;
                };
                content?: never;
            };
            /** @description Request refused. */
            503: {
                headers: {
                    [name: string]: unknown;
                };
                content?: never;
            };
        };
    };
    changeAccess: {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["AccessChange"];
            };
        };
        responses: {
            /** @description Done. */
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["AccessResult"];
                };
            };
            /** @description Request refused. */
            400: {
                headers: {
                    [name: string]: unknown;
                };
                content?: never;
            };
            /** @description Request refused. */
            401: {
                headers: {
                    [name: string]: unknown;
                };
                content?: never;
            };
            /** @description Request refused. */
            403: {
                headers: {
                    [name: string]: unknown;
                };
                content?: never;
            };
            /** @description Request refused. */
            429: {
                headers: {
                    [name: string]: unknown;
                };
                content?: never;
            };
            /** @description Request refused. */
            503: {
                headers: {
                    [name: string]: unknown;
                };
                content?: never;
            };
        };
    };
    startLogin: {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description Continue via browser redirect. */
            303: {
                headers: {
                    [name: string]: unknown;
                };
                content?: never;
            };
            /** @description Request refused. */
            400: {
                headers: {
                    [name: string]: unknown;
                };
                content?: never;
            };
            /** @description Request refused. */
            401: {
                headers: {
                    [name: string]: unknown;
                };
                content?: never;
            };
            /** @description Request refused. */
            403: {
                headers: {
                    [name: string]: unknown;
                };
                content?: never;
            };
            /** @description Request refused. */
            429: {
                headers: {
                    [name: string]: unknown;
                };
                content?: never;
            };
            /** @description Request refused. */
            503: {
                headers: {
                    [name: string]: unknown;
                };
                content?: never;
            };
        };
    };
    finishLogin: {
        parameters: {
            query: {
                code: string;
                state: string;
            };
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description Continue via browser redirect. */
            303: {
                headers: {
                    [name: string]: unknown;
                };
                content?: never;
            };
            /** @description Request refused. */
            400: {
                headers: {
                    [name: string]: unknown;
                };
                content?: never;
            };
            /** @description Request refused. */
            401: {
                headers: {
                    [name: string]: unknown;
                };
                content?: never;
            };
            /** @description Request refused. */
            403: {
                headers: {
                    [name: string]: unknown;
                };
                content?: never;
            };
            /** @description Request refused. */
            429: {
                headers: {
                    [name: string]: unknown;
                };
                content?: never;
            };
            /** @description Request refused. */
            503: {
                headers: {
                    [name: string]: unknown;
                };
                content?: never;
            };
        };
    };
    getOperations: {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description Done. */
            200: {
                headers: {
                    "x-zipthink-trace-id": components["headers"]["TraceId"];
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["OperationSnapshot"];
                };
            };
            default: components["responses"]["Refused"];
        };
    };
    getMetrics: {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description Done. */
            200: {
                headers: {
                    "x-zipthink-trace-id": components["headers"]["TraceId"];
                    [name: string]: unknown;
                };
                content: {
                    "text/plain": string;
                };
            };
            default: components["responses"]["Refused"];
        };
    };
    listAccounts: {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description Done. */
            200: {
                headers: {
                    "x-zipthink-trace-id": components["headers"]["TraceId"];
                    "Cache-Control"?: "no-store";
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["AccountList"];
                };
            };
            default: components["responses"]["Refused"];
        };
    };
    startAccountLogin: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                id: components["schemas"]["AccountProviderId"];
            };
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["AccountLoginRequest"];
            };
        };
        responses: {
            /** @description Done. */
            200: {
                headers: {
                    "x-zipthink-trace-id": components["headers"]["TraceId"];
                    "Cache-Control"?: "no-store";
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["AccountLoginStart"];
                };
            };
            default: components["responses"]["Refused"];
        };
    };
    cancelAccountLogin: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                id: components["schemas"]["AccountProviderId"];
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description Done. */
            204: {
                headers: {
                    "x-zipthink-trace-id": components["headers"]["TraceId"];
                    "Cache-Control"?: "no-store";
                    [name: string]: unknown;
                };
                content?: never;
            };
            default: components["responses"]["Refused"];
        };
    };
    submitAccountCode: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                id: components["schemas"]["AccountProviderId"];
            };
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["AccountCodeRequest"];
            };
        };
        responses: {
            /** @description Done. */
            204: {
                headers: {
                    "x-zipthink-trace-id": components["headers"]["TraceId"];
                    "Cache-Control"?: "no-store";
                    [name: string]: unknown;
                };
                content?: never;
            };
            default: components["responses"]["Refused"];
        };
    };
    disconnectAccount: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                id: components["schemas"]["AccountProviderId"];
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description Done. */
            204: {
                headers: {
                    "x-zipthink-trace-id": components["headers"]["TraceId"];
                    "Cache-Control"?: "no-store";
                    [name: string]: unknown;
                };
                content?: never;
            };
            default: components["responses"]["Refused"];
        };
    };
    runThink: {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["ThinkRequest"];
            };
        };
        responses: {
            /** @description Server-sent events: step_started, delta, step_done, and terminal done or failed. */
            200: {
                headers: {
                    "x-zipthink-trace-id": components["headers"]["TraceId"];
                    "Cache-Control"?: "no-store";
                    [name: string]: unknown;
                };
                content: {
                    "text/event-stream": components["schemas"]["ThinkEvent"];
                };
            };
            default: components["responses"]["Refused"];
        };
    };
}
