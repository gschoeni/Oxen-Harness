import type { ReactNode } from "react";
import { useStore } from "../../lib/store";
import type { SettingsPage } from "../../lib/types";
import "./pageNav.css";

export interface PageLink {
  page: SettingsPage;
  icon: ReactNode;
  label: string;
  /** One line on what the page is for, so the choice between them is legible. */
  is: string;
}

/** The row of cards shared by a set of sibling Settings pages: each names one
 *  page, the current one is marked, and the rest are a click away. */
export function PageNav({
  label,
  links,
  current,
}: {
  label: string;
  links: PageLink[];
  current: SettingsPage;
}) {
  const setPage = useStore((s) => s.setSettingsPage);
  return (
    <nav className="page-nav" aria-label={label}>
      {links.map((link) => {
        const here = link.page === current;
        return (
          <button
            key={link.page}
            type="button"
            className={`page-nav-link ${here ? "here" : ""}`}
            onClick={() => !here && setPage(link.page)}
            aria-current={here ? "page" : undefined}
          >
            <span className="page-nav-head">
              {link.icon}
              {link.label}
            </span>
            <span className="page-nav-is">{link.is}</span>
          </button>
        );
      })}
    </nav>
  );
}
