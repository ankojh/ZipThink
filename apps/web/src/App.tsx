import { AppShell } from "./app/AppShell";
import { Page } from "./app/Page";
import { Link, usePath } from "./app/router";
import { SessionProvider, useSession } from "./app/SessionProvider";
import { SessionList } from "./sessions/SessionList";
import { ConnectionSetup } from "./setup/ConnectionSetup";
import { LoginView } from "./setup/LoginView";
import { TraceView } from "./traces/TraceView";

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
  if (state.phase === "signed_in") {
    return (
      <AppShell project={state.project}>
        <Routes />
      </AppShell>
    );
  }
  if (state.phase === "signed_out") return <LoginView notice={state.notice} />;
  return (
    <main>
      {state.phase === "loading" ? (
        <>
          <h1>ZipThink</h1>
          <p role="status">Loading…</p>
        </>
      ) : (
        <Page title="ZipThink is unavailable">
          <p role="alert" className="notice error">
            {PROBLEMS[state.phase]}
          </p>
          <button type="button" onClick={() => void refresh()}>
            Try again
          </button>
        </Page>
      )}
    </main>
  );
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
  switch (path) {
    case "/":
    case "/setup":
      return (
        <Page key="setup" title="Set up a connection">
          <ConnectionSetup />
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
          <p>Comparisons are not available in this version yet.</p>
        </Page>
      );
    case "/settings":
      return <Settings />;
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
    </Page>
  );
}
