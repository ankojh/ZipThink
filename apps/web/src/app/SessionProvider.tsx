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

import { ApiClient, ApiError } from "./api";
import { QueryCache, QueryContext } from "./query";

export type SessionState =
  | { phase: "loading" }
  | { phase: "offline" }
  | { phase: "denied" }
  | { phase: "failed" }
  | { phase: "signed_out"; notice?: "expired" | "signed_out" }
  | { phase: "signed_in"; project: string; expiresIn: number };

interface SessionAnswer {
  project_id: string;
  csrf_token: string;
  expires_in_seconds: number;
}

export interface Session {
  state: SessionState;
  api: ApiClient;
  /** Rejects with an `ApiError` and leaves the session as it was. */
  signIn(code: string): Promise<void>;
  signOut(): Promise<void>;
  /** Reads the session again, such as after being offline. */
  refresh(): Promise<void>;
  /** Every scoped result is dropped when the project changes. */
  selectProject(project: string): void;
}

const SessionContext = createContext<Session | null>(null);

export function useSession(): Session {
  const session = useContext(SessionContext);
  if (!session) throw new Error("no SessionProvider");
  return session;
}

export function SessionProvider({ children }: { children: ReactNode }) {
  const [api] = useState(() => new ApiClient());
  const [state, setState] = useState<SessionState>({ phase: "loading" });
  // Grows on every change of who is signed in, so that a late answer is ignored.
  const generation = useRef(0);

  const end = useCallback(
    (notice?: "expired" | "signed_out") => {
      generation.current += 1;
      api.reset();
      setState({ phase: "signed_out", notice });
    },
    [api],
  );

  const open = useCallback(
    (answer: SessionAnswer) => {
      api.setCsrf(answer.csrf_token);
      setState({
        phase: "signed_in",
        project: answer.project_id,
        expiresIn: answer.expires_in_seconds,
      });
    },
    [api],
  );

  const refresh = useCallback(async () => {
    const asked = generation.current;
    try {
      const answer = await api.request<SessionAnswer>("/zipthink/v1/session", { anonymous: true });
      if (asked === generation.current) open(answer);
    } catch (error) {
      if (asked !== generation.current || !(error instanceof ApiError)) return;
      const kind = error.kind;
      if (kind === "unauthenticated") {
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
  }, [api, open]);

  useEffect(() => {
    api.onUnauthorized = () => end("expired");
    void refresh();
    // Another tab may have signed out, or the page may return from the
    // back/forward cache.
    const check = () => {
      if (document.visibilityState === "visible") void refresh();
    };
    document.addEventListener("visibilitychange", check);
    window.addEventListener("pageshow", check);
    return () => {
      document.removeEventListener("visibilitychange", check);
      window.removeEventListener("pageshow", check);
    };
  }, [api, end, refresh]);

  useEffect(() => {
    if (state.phase !== "signed_in") return;
    const timer = setTimeout(() => end("expired"), state.expiresIn * 1000);
    return () => clearTimeout(timer);
  }, [state, end]);

  const signIn = useCallback(
    async (code: string) => {
      const answer = await api.request<SessionAnswer>("/zipthink/v1/session", {
        method: "POST",
        body: { code },
        anonymous: true,
      });
      generation.current += 1;
      open(answer);
    },
    [api, open],
  );

  const signOut = useCallback(async () => {
    try {
      await api.request("/zipthink/v1/session", { method: "DELETE" });
    } catch (error) {
      if (!(error instanceof ApiError && error.kind === "unauthenticated")) throw error;
    }
    end("signed_out");
  }, [api, end]);

  const selectProject = useCallback((project: string) => {
    setState((old) => (old.phase === "signed_in" ? { ...old, project } : old));
  }, []);

  const session = useMemo(
    () => ({ state, api, signIn, signOut, refresh, selectProject }),
    [state, api, signIn, signOut, refresh, selectProject],
  );
  const project = state.phase === "signed_in" ? state.project : null;
  return (
    <SessionContext value={session}>
      {project === null ? children : <ProjectScope key={project}>{children}</ProjectScope>}
    </SessionContext>
  );
}

/** A cache and component tree of one project of one sign-in. */
function ProjectScope({ children }: { children: ReactNode }) {
  const [cache] = useState(() => new QueryCache());
  useEffect(() => () => cache.clear(), [cache]);
  return <QueryContext value={cache}>{children}</QueryContext>;
}
