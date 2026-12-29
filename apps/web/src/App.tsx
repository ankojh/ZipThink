import { Access } from "./projects/Access";
import type { ReactNode } from "react";

import { AppShell } from "./app/AppShell";
import { BypassProvider } from "./app/bypass";
import { Page } from "./app/Page";
import { Link, usePath } from "./app/router";
import { AdvancedPage } from "./home/AdvancedPage";
import { HomePage } from "./home/HomePage";
import { HomeShell } from "./home/HomeShell";
import { Playground } from "./playground/Playground";
import { JobProgress } from "./experiments/JobProgress";
import { NewExperiment } from "./experiments/NewExperiment";
import { ReviewPage } from "./review/ReviewPage";
import { SessionProvider, useSession } from "./app/SessionProvider";
import { SessionList } from "./sessions/SessionList";
import { OperationsPage } from "./operations/OperationsPage";
import { ConnectionSetup } from "./setup/ConnectionSetup";
import { LoginView } from "./setup/LoginView";
import { TraceView } from "./traces/TraceView";
import { PolicyEditor } from "./policies/PolicyEditor";
import { PolicyList } from "./policies/PolicyList";
import { Revisions } from "./policies/Revisions";
import { useDeletedListener } from "./privacy/deleted";
import { PrivacyPage } from "./privacy/PrivacyPage";

export function App() {
  return (
    <SessionProvider>
      <Root />
    </SessionProvider>
  );
}

const PROBLEMS = {
  offline: "The gateway cannot be reached. Check that zipthink serve is running.",
  denied: "The gateway refused this page. Open the exact address it printed.",
  failed: "The gateway could not answer.",
};

function Root() {
  const { state, refresh } = useSession();
  const path = usePath().replace(/(.)\/$/, "$1");
  if (state.phase === "signed_in") {
    const remote = location.protocol === "https:" || state.role !== undefined;
    return (
      <SignedIn project={state.project}>
        {/* Blind review has a layout of its own, with nothing about any experiment. */}
        {path === "/review" ? (
          <ReviewPage />
        ) : !remote && path === "/" ? (
          <HomeShell
            footer={
              <>
                <span>Nothing is saved. Close the tab and it is gone.</span>
                <Link href="/advanced">Advanced</Link>
              </>
            }
          >
            <HomePage />
          </HomeShell>
        ) : path === "/advanced" ? (
          <HomeShell>
            <AdvancedPage />
          </HomeShell>
        ) : (
          <AppShell project={state.project}>
            {path === "/access" && state.role === "admin" ? <Access /> : <Routes />}
          </AppShell>
        )}
      </SignedIn>
    );
  }
  if (state.phase === "signed_out") {
    return <LoginView notice={state.notice} initialError={state.loginError} />;
  }
  return (
    <HomeShell>
      {state.phase === "loading" ? (
        <>
          <h1>ZipThink</h1>
          <p role="status" className="muted">
            Loading…
          </p>
        </>
      ) : (
        <Page title="ZipThink is unavailable">
          <p role="alert" className="error">
            {PROBLEMS[state.phase]}
          </p>
          <div>
            <button className="btn" type="button" onClick={() => void refresh()}>
              Try again
            </button>
          </div>
        </Page>
      )}
    </HomeShell>
  );
}

function SignedIn({ project, children }: { project: string; children: ReactNode }) {
  useDeletedListener(project);
  return <BypassProvider>{children}</BypassProvider>;
}

/** The signed-in views. The server answers the same first segments with the app. */
function Routes() {
  const path = usePath().replace(/(.)\/$/, "$1");
  const trace = /^\/traces\/([A-Za-z0-9._:-]{1,128})$/.exec(path)?.[1];
  if (trace) {
    return (
      <Page key={path} title="Trace">
        <TraceView id={trace} />
      </Page>
    );
  }
  const job = /^\/experiments\/([A-Za-z0-9._:-]{1,128})$/.exec(path)?.[1];
  if (job && job !== "new") {
    return (
      <Page key={path} title="Experiment">
        <JobProgress id={job} />
      </Page>
    );
  }
  const [, policy, revisions] = /^\/policies\/([a-z0-9_-]{1,64})(\/revisions)?$/.exec(path) ?? [];
  if (policy) {
    return (
      <Page key={path} title={`${revisions ? "Revisions of" : "Policy"} ${policy}`}>
        {revisions ? <Revisions id={policy} /> : <PolicyEditor id={policy} />}
      </Page>
    );
  }
  switch (path) {
    case "/":
    case "/setup":
      return (
        <Page key="setup" title="Set up a connection">
          <ConnectionSetup />
        </Page>
      );
    case "/playground":
      return (
        <Page key="playground" title="Playground">
          <Playground />
        </Page>
      );
    case "/sessions":
      return (
        <Page key="sessions" title="Sessions">
          <SessionList />
        </Page>
      );
    case "/experiments":
      return (
        <Page key="experiments" title="Experiments">
          <p>
            A comparison runs a frozen suite of cases under several policies. Its address is the job:
            open it again to resume watching.
          </p>
          <p>
            <Link href="/experiments/new">New comparison</Link>
          </p>
        </Page>
      );
    case "/experiments/new":
      return (
        <Page key="new-experiment" title="New comparison">
          <NewExperiment />
        </Page>
      );
    case "/policies":
      return (
        <Page key="policies" title="Policies">
          <PolicyList />
        </Page>
      );
    case "/operations":
      return (
        <Page key="operations" title="Operations">
          <OperationsPage />
        </Page>
      );
    case "/settings":
      return <Settings />;
    case "/settings/privacy":
      return (
        <Page key="privacy" title="Privacy">
          <PrivacyPage />
        </Page>
      );
    default:
      return (
        <Page key="missing" title="Page not found">
          <p>
            <Link href="/setup">Go to setup</Link>
          </p>
        </Page>
      );
  }
}

function Settings() {
  const { state } = useSession();
  return (
    <Page title="Settings">
      {state.phase === "signed_in" && (
        <p>
          Project <code>{state.project}</code>. Settings are read from the configuration file when
          zipthink serve starts; restart it after a change.
        </p>
      )}
      <p>
        <Link href="/settings/privacy">Privacy: what is stored, and deleting content</Link>
      </p>
    </Page>
  );
}
