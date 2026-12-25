import { useState } from "react";

import { FIELDS, type Path } from "./fields";
import { keyOf, short, show, type Draft } from "./model";

export interface Theirs {
  revision: string;
  draft: Draft;
}

const same = (a: Draft, b: Draft, path: Path) => JSON.stringify(a[path]) === JSON.stringify(b[path]);

/**
 * Someone else activated another revision. Both stay on screen until the person
 * has chosen; nothing is written meanwhile.
 */
export function ConflictReview({
  base,
  mine,
  theirs,
  onReviewed,
}: {
  base: Draft;
  mine: Draft;
  theirs: Theirs;
  onReviewed(merged: Draft): void;
}) {
  // A field I did not touch follows them; one I changed stays mine.
  const fallback = (path: Path) => (same(mine, base, path) ? "theirs" : "mine");
  const [chosen, setChosen] = useState<Partial<Record<Path, "mine" | "theirs">>>({});
  const differing = FIELDS.filter((field) => !same(mine, theirs.draft, field.path));
  const merge = () => {
    const merged: Draft = { ...mine };
    for (const { path } of differing) {
      if ((chosen[path] ?? fallback(path)) === "mine") continue;
      if (theirs.draft[path] === undefined) delete merged[path];
      else merged[path] = theirs.draft[path];
    }
    onReviewed(merged);
  };
  return (
    <section aria-labelledby="conflict-title" className="notice error">
      <h2 id="conflict-title" tabIndex={-1}>
        Another revision is now active
      </h2>
      <p>
        Active revision <code>{short(theirs.revision)}</code> is not the one your draft started
        from. Your draft is kept and nothing was overwritten. Choose for each difference, then
        continue.
      </p>
      {differing.length === 0 && keyOf(mine) === keyOf(theirs.draft) && (
        <p>Your draft and the active revision are the same.</p>
      )}
      {differing.map(({ path, label }) => (
        <fieldset key={path}>
          <legend>{label}</legend>
          {(["mine", "theirs"] as const).map((side) => (
            <label key={side} className="choice">
              <input
                type="radio"
                name={`keep-${path}`}
                checked={(chosen[path] ?? fallback(path)) === side}
                onChange={() => setChosen({ ...chosen, [path]: side })}
              />
              {side === "mine"
                ? `Keep mine: ${show(mine[path])}`
                : `Take theirs: ${show(theirs.draft[path])}`}
            </label>
          ))}
        </fieldset>
      ))}
      <p>
        <button type="button" onClick={merge}>
          I reviewed these, continue
        </button>
      </p>
    </section>
  );
}
