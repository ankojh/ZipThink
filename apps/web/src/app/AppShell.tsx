import { useState, type ReactNode } from "react";

import { Mark } from "../home/Mark";
import { ObserveBanner } from "../setup/ObserveBanner";
import { ProjectPicker } from "../setup/ProjectPicker";
import { BypassLine } from "./bypass";
import { Link, usePath } from "./router";
import { useSession } from "./SessionProvider";
import "../home/home.css";
import "./desk.css";

const SECTIONS = [
  ["/setup", "Setup"],
  ["/playground", "Playground"],
  ["/sessions", "Sessions"],
  ["/experiments", "Experiments"],
  ["/review", "Review"],
  ["/policies", "Policies"],
  ["/operations", "Operations"],
  ["/settings", "Settings"],
] as const;

/** The frame of every signed-in view. */
export function AppShell({ project, children }: { project: string; children: ReactNode }) {
  const { state, signOut } = useSession();
  const path = usePath();
  const [failed, setFailed] = useState(false);
  // A local sign-in has no role. A remote viewer or reviewer may not read them.
  const role = state.phase === "signed_in" ? state.role : undefined;
  const operates = role === undefined || role === "operator" || role === "admin";
  const leave = () => {
    setFailed(false);
    signOut().catch(() => setFailed(true));
  };
  return (
    <div className="zt-desk">
      <header>
        <span className="brand">
          <Mark />
          ZipThink
        </span>
        <nav aria-label="Main">
          {SECTIONS.filter(([href]) => href !== "/operations" || operates).map(([href, label]) => {
            // A trace is reached from the sessions view.
            const current =
              path === href ||
              path.startsWith(`${href}/`) ||
              (href === "/sessions" && path.startsWith("/traces/"));
            return (
              <Link key={href} href={href} aria-current={current ? "page" : undefined}>
                {label}
              </Link>
            );
          })}
          {state.phase === "signed_in" && state.role === "admin" && (
            <Link href="/access" aria-current={path === "/access" ? "page" : undefined}>Access</Link>
          )}
        </nav>
        <ProjectPicker projects={[project]} />
        <Link className="home" href="/">
          Back to ZipThink
        </Link>
        <button type="button" onClick={leave}>
          Sign out
        </button>
      </header>
      <BypassLine />
      <ObserveBanner />
      {failed && (
        <p role="alert" className="notice error">
          Sign-out failed and the session is still open. Check the gateway and try again.
        </p>
      )}
      <main>{children}</main>
    </div>
  );
}
