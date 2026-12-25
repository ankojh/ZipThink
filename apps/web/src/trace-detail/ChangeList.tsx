import type { Change, ChangeRecord } from "../traces/types";

const OPERATIONS: Record<Change["operation"], string> = {
  repeat: "Repeated text replaced by a marker",
  omission: "Less relevant text left out",
  brief: "Text replaced by a short brief",
};

/** The edits of a run. Selecting one marks its places in the original. */
export function ChangeList({
  record,
  selected,
  select,
}: {
  record: ChangeRecord;
  selected: string | null;
  select: (id: string | null) => void;
}) {
  if (record.changes.length === 0) return <p>No edit was made.</p>;
  return (
    <>
      <ul className="changes" aria-label="Edits">
        {record.changes.map((change) => {
          const replaced = change.sources.filter((source) => source.role === "replaced");
          const bytes = replaced.reduce((sum, source) => sum + source.end - source.start, 0);
          return (
            <li key={change.id}>
              <button
                type="button"
                aria-pressed={selected === change.id}
                onClick={() => select(selected === change.id ? null : change.id)}
              >
                {OPERATIONS[change.operation]}: {bytes} bytes of {replaced[0]?.block}
                {change.restored && " (restored: the original was sent)"}
              </button>
            </li>
          );
        })}
      </ul>
      {record.notes.includes("changes_truncated") && (
        <p className="hint">Only the first {record.changes.length} edits are recorded.</p>
      )}
    </>
  );
}
