import type { ReactNode } from "react";

import { Link } from "../app/router";
import { Mark } from "./Mark";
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
            <Mark />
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
