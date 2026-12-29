// Who is signed in. Nothing here is kept in browser storage or a URL: a reload
// reads the session back with the HttpOnly cookie.

import {
  createContext,
  useCallback,
  useContext,
  useEffect,
  useMemo,
  useRef,
  useState,
  type ReactNode,
} from "react";

import { ZipThinkError, type Schemas } from "@zipthink/client";
import type { BrowserClient } from "@zipthink/client/browser";

import { api } from "../api";
import { takeHashCode } from "./hashCode";
import { QueryCache, QueryContext } from "./query";
import { navigate, shouldLandOnHome } from "./router";

export type SessionState =
  | { phase: "loading" }
  | { phase: "offline" }
  | { phase: "denied" }
  | { phase: "failed" }
  | { phase: "signed_out"; notice?: "expired" | "signed_out"; loginError?: unknown }
  | {
      phase: "signed_in";
      project: string;
      expiresIn: number;
      role?: Schemas["Session"]["remote_role"];
      epoch?: number;
    };

export interface Session {
  state: SessionState;
  api: BrowserClient;
  /** Rejects with a `ZipThinkError` and leaves the session as it was. */
  signIn(code: string): Promise<void>;
  signOut(): Promise<void>;
  /** Reads the session again, such as after being offline. */
  refresh(): Promise<void>;
  /** Every scoped result is dropped when the project changes. */
  selectProject(project: string): void;
}

export const SESSION_ENDED_EVENT = "zipthink:session-ended";

const SessionContext = createContext<Session | null>(null);

export function useSession(): Session {
  const session = useContext(SessionContext);
  if (!session) throw new Error("no SessionProvider");
  return session;
}

export function SessionProvider({ children }: { children: ReactNode }) {
  const [state, setState] = useState<SessionState>({ phase: "loading" });
  // Grows on every change of who is signed in, so that a late answer is ignored.
  const current = useRef<string | null>(null);
  const generation = useRef(0);
  // Read and strip `#code=` before anything renders.
  const pendingCode = useRef<string | null | undefined>(undefined);
  if (pendingCode.current === undefined) {
    pendingCode.current = takeHashCode();
  }
  const booted = useRef(false);
  const codeInFlight = useRef(false);

  const end = useCallback(
    (notice?: "expired" | "signed_out") => {
      generation.current += 1;
      current.current = null;
      api.reset();
      setState({ phase: "signed_out", notice });
    },
    [api],
  );

  const open = useCallback(
    (answer: Schemas["Session"]) => {
      if (current.current !== answer.csrf_token) {
        generation.current += 1;
        api.reset();
        current.current = answer.csrf_token;
      }
      api.setCsrf(answer.csrf_token);
      setState({
        phase: "signed_in",
        project: answer.project_id,
        role: answer.remote_role,
        epoch: generation.current,
        expiresIn: answer.expires_in_seconds,
      });
    },
    [api],
  );

  const refresh = useCallback(
    async (initialCode?: string) => {
      const asked = generation.current;
      try {
        const answer = await api.getSession();
        if (asked === generation.current) open(answer);
      } catch (error) {
        if (asked !== generation.current || !(error instanceof ZipThinkError)) return;
        const kind = error.kind;
        if (kind === "unauthenticated") {
          if (initialCode) {
            codeInFlight.current = true;
            try {
              const answer = await api.signIn(initialCode);
              if (asked === generation.current) {
                generation.current += 1;
                if (shouldLandOnHome(window.location.pathname, answer)) {
                  navigate("/", { replace: true });
                }
                open(answer);
              }
            } catch (failure) {
              if (asked === generation.current) {
                current.current = null;
                generation.current += 1;
                api.reset();
                setState({ phase: "signed_out", loginError: failure });
              }
            } finally {
              codeInFlight.current = false;
            }
            return;
          }
          current.current = null;
          generation.current += 1;
          api.reset();
          setState((old) => {
            if (old.phase === "signed_in") return { phase: "signed_out", notice: "expired" };
            return old.phase === "signed_out" ? old : { phase: "signed_out" };
          });
        } else {
          // A signed-in page keeps what it shows until the gateway answers again.
          const phase = kind === "offline" || kind === "denied" ? kind : "failed";
          setState((old) => (old.phase === "signed_in" ? old : { phase }));
        }
      }
    },
    [api, open],
  );

  useEffect(() => {
    const poll =
      location.protocol === "https:" ? setInterval(() => void refresh(), 3000) : undefined;
    api.onUnauthorized = () => end("expired");
    if (!booted.current) {
      booted.current = true;
      const code = pendingCode.current;
      pendingCode.current = null;
      void refresh(code ?? undefined);
    }
    // Another tab may have signed out, or the page may return from the
    // back/forward cache.
    const check = () => {
      if (document.visibilityState === "visible" && !codeInFlight.current) void refresh();
    };
    // Opening a new `#code=` link in the same tab fires only `hashchange`.
    // Strip the code at once, then check the session and sign in if signed out.
    const onHashChange = () => {
      const code = takeHashCode();
      if (!code) return;
      if (codeInFlight.current) generation.current += 1;
      void refresh(code);
    };
    document.addEventListener("visibilitychange", check);
    window.addEventListener("pageshow", check);
    window.addEventListener("hashchange", onHashChange);
    return () => {
      clearInterval(poll);
      document.removeEventListener("visibilitychange", check);
      window.removeEventListener("pageshow", check);
      window.removeEventListener("hashchange", onHashChange);
    };
  }, [api, end, refresh]);

  const prevPhase = useRef(state.phase);
  useEffect(() => {
    const was = prevPhase.current;
    prevPhase.current = state.phase;
    if (was === "signed_in" && state.phase === "signed_out") {
      window.dispatchEvent(new Event(SESSION_ENDED_EVENT));
    }
  }, [state.phase]);

  useEffect(() => {
    if (state.phase !== "signed_in") return;
    const timer = setTimeout(() => end("expired"), state.expiresIn * 1000);
    return () => clearTimeout(timer);
  }, [state, end]);

  const signIn = useCallback(
    async (code: string) => {
      const answer = await api.signIn(code);
      generation.current += 1;
      if (shouldLandOnHome(window.location.pathname, answer)) {
        navigate("/", { replace: true });
      }
      open(answer);
    },
    [api, open],
  );

  const signOut = useCallback(async () => {
    try {
      await api.signOut();
    } catch (error) {
      if (!(error instanceof ZipThinkError && error.kind === "unauthenticated")) throw error;
    }
    end("signed_out");
  }, [api, end]);

  const selectProject = useCallback((project: string) => {
    setState((old) => (old.phase === "signed_in" ? { ...old, project } : old));
  }, []);

  const session = useMemo(
    () => ({ state, api, signIn, signOut, refresh: () => refresh(), selectProject }),
    [state, api, signIn, signOut, refresh, selectProject],
  );
  const project = state.phase === "signed_in" ? state.project : null;
  return (
    <SessionContext value={session}>
      {project === null ? (
        children
      ) : (
        <ProjectScope key={JSON.stringify([project, state.phase === "signed_in" && state.epoch])}>
          {children}
        </ProjectScope>
      )}
    </SessionContext>
  );
}

/** A cache and component tree of one project of one sign-in. */
function ProjectScope({ children }: { children: ReactNode }) {
  const [cache] = useState(() => new QueryCache());
  useEffect(() => () => cache.clear(), [cache]);
  return <QueryContext value={cache}>{children}</QueryContext>;
}
