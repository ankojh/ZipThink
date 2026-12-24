import type { Suite } from "./types";

export function SuitePicker({
  suites,
  value,
  onChange,
  problem,
}: {
  suites: Suite[];
  value: string;
  onChange: (digest: string) => void;
  problem?: string;
}) {
  return (
    <label className="field">
      Suite
      <select
        id="suite_digest"
        value={value}
        aria-invalid={problem ? true : undefined}
        aria-describedby={problem ? "suite_digest-problem" : undefined}
        onChange={(event) => onChange(event.target.value)}
      >
        {suites.map((suite) => (
          <option key={suite.digest} value={suite.digest}>
            {suite.suite_id}, revision {suite.revision}: {suite.case_count} cases
          </option>
        ))}
      </select>
    </label>
  );
}
