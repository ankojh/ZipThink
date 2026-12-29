import type { ReactNode } from "react";

import { Link } from "../app/router";
import "./home.css";

/** The calm frame for `/`, `/advanced`, and sign-in. */
export function HomeShell({
  children,
  headerRight,
  footer,
}: {
  children: ReactNode;
  headerRight?: ReactNode;
  footer?: ReactNode;
}) {
  return (
    <div className="zt-home">
      <div className="frame">
        <header>
          <Link className="brand" href="/">
            ZipThink
          </Link>
          {headerRight}
        </header>
        <main>{children}</main>
        {footer !== undefined && <footer>{footer}</footer>}
      </div>
    </div>
  );
}
