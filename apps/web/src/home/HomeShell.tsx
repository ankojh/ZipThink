import type { ReactNode } from "react";

import { Link } from "../app/router";
import "./home.css";

/** The calm frame for `/`, `/advanced`, and sign-in. */
export function HomeShell({
  children,
  headerRight,
  footer,
  centered = false,
}: {
  children: ReactNode;
  headerRight?: ReactNode;
  footer?: ReactNode;
  centered?: boolean;
}) {
  return (
    <div className="zt-home">
      <div className="page">
        <header className="top">
          <Link className="brand" href="/">
            <svg viewBox="0 0 20 26" aria-hidden="true">
              <path d="M0 3a3 3 0 0 1 3-3h14a3 3 0 0 1 3 3v2c0 5-6 4-6 8s6 3 6 8v2a3 3 0 0 1-3 3H3a3 3 0 0 1-3-3v-2c0-5 6-4 6-8S0 10 0 5z" />
            </svg>
            ZipThink
          </Link>
          {headerRight}
        </header>
        <main className={centered ? "stage mid" : "stage"}>{children}</main>
        {footer !== undefined && <footer className="foot">{footer}</footer>}
      </div>
    </div>
  );
}
