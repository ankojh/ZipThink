import { Page } from "../app/Page";
import { Link } from "../app/router";

/** Placeholder home view until account connection and runs land in tickets 2–4. */
export function HomePage() {
  return (
    <Page title="ZipThink">
      <p className="muted">
        Connecting models comes next. Until then, you can send prompts in the existing playground.
      </p>
      <div>
        <Link href="/playground" className="btn primary">
          Open playground
        </Link>
      </div>
    </Page>
  );
}
