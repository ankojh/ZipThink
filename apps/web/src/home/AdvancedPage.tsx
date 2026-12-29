import { useState } from "react";

import { Page } from "../app/Page";
import { Link } from "../app/router";
import { useSession } from "../app/SessionProvider";

const PAGES = [
  ["/setup", "Setup", "Check connections and copy the address for API clients."],
  ["/playground", "Playground", "Draft, preview, and run prompts on a configured connection."],
  ["/sessions", "Sessions", "Browse recorded runs, task groups, and individual traces."],
  ["/experiments", "Experiments", "Run and inspect comparisons across suites and policies."],
  ["/review", "Review", "Score blind comparison outputs without seeing policy labels."],
  ["/policies", "Policies", "Edit, preview, import, and activate routing and spending policies."],
  ["/operations", "Operations", "View live gateway health, alerts, and operational figures."],
  ["/settings", "Settings", "Inspect project settings, privacy, and content deletion."],
] as const;

/** Directory of the existing gateway pages, plus sign-out. */
export function AdvancedPage() {
  const { state, signOut } = useSession();
  const [failed, setFailed] = useState(false);
  const role = state.phase === "signed_in" ? state.role : undefined;
  const operates = role === undefined || role === "operator" || role === "admin";
  const leave = () => {
    setFailed(false);
    signOut().catch(() => setFailed(true));
  };

  return (
    <Page title="Advanced">
      <p className="lede">The existing gateway pages stay at their addresses below.</p>
      <div className="flow advanced-flow">
        <section className="sheet sheet-ways">
          <ul className="advanced-list">
            {PAGES.filter(([href]) => href !== "/operations" || operates).map(
              ([href, label, description]) => (
                <li key={href}>
                  <Link href={href}>{label}</Link>
                  <span>{description}</span>
                </li>
              ),
            )}
            {role === "admin" && (
              <li>
                <Link href="/access">Access</Link>
                <span>Manage remote workspace members and project keys.</span>
              </li>
            )}
          </ul>
          {failed && (
            <p role="alert" className="trouble ways-error">
              Sign-out failed and the session is still open. Check the gateway and try again.
            </p>
          )}
          <div className="row after">
            <Link className="go" href="/">
              Back to ZipThink
            </Link>
            <button className="go quiet end" type="button" onClick={leave}>
              Sign out
            </button>
          </div>
        </section>
      </div>
    </Page>
  );
}
