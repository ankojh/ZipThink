import { useEffect, useRef, useState, type FormEvent } from "react";

import { ZipThinkError } from "@zipthink/client";
import { QueryStatus } from "../app/QueryStatus";
import { useSession } from "../app/SessionProvider";
import { useQuery } from "../app/query";
import { navigate } from "../app/router";
import { SuitePicker } from "./SuitePicker";
import type { Catalog, Mode } from "./types";
import { blocked, isTransfer, VariantTable } from "./VariantTable";

/** The form control of each field the server may reject. */
const CONTROLS = ["suite_digest", "variants", "repeats", "mode", "cap", "price_revision"];

const REASONS: Record<string, string> = {
  transfer_case_unavailable: "Select an approved suite containing the frozen hop-01 case.",
  mock_required: "Repeated handoffs require the mock connection.",
  required_for_paid: "A paid job needs this.",
  invalid_amount: "Write an amount in dollars, such as 1.50.",
  offline_jobs_spend_nothing: "An offline job takes no cap or price.",
  not_the_current_sheet: "The price sheet changed. Reload and check the new one.",
  model_not_priced: "The price sheet has no current price for a chosen model.",
  paid_not_available: "Paid jobs are not available on this installation.",
  local_connection_not_priced:
    "The selected connection is local and has no prices, so it runs no paid job.",
  paid_needs_durable_storage: "Paid jobs need stored history (privacy.storage).",
  paid_needs_run_permission: "You may not start paid jobs.",
  case_not_allowed_for_connection: "A case of this suite may not be sent to the connection.",
  not_an_approved_suite: "This suite is not approved any more.",
  too_many_cells: "The job has too many cells.",
  one_to_twenty: "Use a whole number from 1 to 20.",
  one_to_eight_distinct_names: "Choose one to eight variants.",
  unknown_variant: "A chosen variant does not exist.",
  mode_not_supported: "A chosen variant cannot run in this mode.",
  cheap_model_not_configured: "No cheap model is configured.",
  cheap_model_is_main_model: "The cheap model is the main model.",
  model_not_configured: "A chosen variant has no model.",
  helper_not_configured: "No helper model is configured.",
  renderer_not_configured: "No renderer model is configured.",
  policy_observes: "The policy mode is observe. Set it to compare to use a helper.",
  no_extra_calls: "The policy allows no extra calls, so no helper can run.",
  used_with_different_input: "This submission key was used before. Change the form and retry.",
  too_many_unfinished: "Too many jobs are unfinished. Cancel one or wait.",
};

interface Problem {
  /** Set when one control is at fault. */
  field?: string;
  text: string;
}

function problemOf(error: unknown): Problem {
  if (!(error instanceof ZipThinkError)) return { text: "The submission failed." };
  const { field, reason } = error;
  if (!field) {
    return {
      text:
        "No usable answer came back, so the job may or may not exist. Submit again without " +
        "changing the form: the same job will not be created twice.",
    };
  }
  const why = (reason && REASONS[reason]) || `Refused (${reason ?? "no reason"}).`;
  const control = CONTROLS.includes(field);
  return { field: control ? field : undefined, text: `${field}: ${why}` };
}

export function NewExperiment() {
  const { api } = useSession();
  const catalog = useQuery<Catalog>(
    "suites",
    (signal) => api.listSuites({ signal }),
    { fresh: true },
  );
  const capabilities = useQuery("capabilities", (signal) =>
    api.getCapabilities({ signal }),
  );
  if (catalog.status !== "ok") {
    return <QueryStatus error={catalog.error} retry={catalog.reload} />;
  }
  if (capabilities.status !== "ok") {
    return <QueryStatus error={capabilities.error} retry={capabilities.reload} />;
  }
  if (!catalog.data.suites.length) {
    return (
      <p role="status" className="notice">
        No suite is approved. Add one under <code>evaluation.suites</code> in the configuration and
        restart zipthink serve.
      </p>
    );
  }
  const connected = capabilities.data.protocols.some(
    (route) => route.protocol === "anthropic_messages" && route.status === "ready",
  );
  return <Form catalog={catalog.data} connected={connected} reload={catalog.reload} />;
}

function Form({
  catalog,
  connected,
  reload,
}: {
  catalog: Catalog;
  connected: boolean;
  reload: () => void;
}) {
  const { api } = useSession();
  const { suites, variants, price_revision: revision } = catalog;
  const [digest, setDigest] = useState(suites[0]!.digest);
  const [regular, setRegular] = useState(["direct", "brevity"]);
  const [transferArms, setTransferArms] = useState(() =>
    variants.filter((v) => isTransfer(v.id)).map((v) => v.id),
  );
  const [handoffs, setHandoffs] = useState(false);
  const chosen = handoffs ? transferArms : regular;
  const [repeats, setRepeats] = useState("1");
  const [mode, setMode] = useState<Mode>("offline");
  const [cap, setCap] = useState("");
  const [agreed, setAgreed] = useState(false);
  const [busy, setBusy] = useState(false);
  const [problem, setProblem] = useState<Problem>();
  // One key for one frozen submission. A change of the form drops it.
  const key = useRef<string | null>(null);
  const sending = useRef(false);
  const shown = useRef(true);
  useEffect(() => {
    shown.current = true;
    return () => void (shown.current = false);
  }, []);
  useEffect(() => {
    if (problem?.field) document.getElementById(problem.field)?.focus();
  }, [problem]);

  const suite = suites.find((item) => item.digest === digest) ?? suites[0]!;
  const selected = variants
    .filter((variant) => chosen.includes(variant.id) && !blocked(variant, variants, mode))
    .map((variant) => variant.id);
  const times = /^\d+$/.test(repeats) ? Number(repeats) : 0;
  const repeatable = times >= 1 && times <= catalog.max_repeats;
  // The only arithmetic here: the size of the grid.
  const cases = handoffs ? 1 : suite.case_count;
  const cells = cases * selected.length * (repeatable ? times : 0);
  const paidPossible = !!revision && connected;
  const capped = /^\d+(\.\d{1,9})?$/.test(cap) && /[1-9]/.test(cap);
  const ready =
    cells > 0 &&
    cells <= catalog.max_cells &&
    (mode === "offline" || (paidPossible && capped && agreed));

  const changed = () => {
    key.current = null;
    setProblem(undefined);
  };
  const pick = (next: Mode) => {
    setMode(next);
    setAgreed(false);
  };

  const submit = async (event: FormEvent) => {
    event.preventDefault();
    if (!ready || sending.current) return;
    sending.current = true;
    setBusy(true);
    setProblem(undefined);
    key.current ??= crypto.randomUUID();
    try {
      const created = await api.createComparison(
        {
          suite_digest: suite.digest,
          variants: selected,
          repeats: times,
          mode,
          ...(mode === "paid" && { cap, price_revision: revision }),
        },
        { idempotencyKey: key.current },
      );
      if (shown.current) navigate(`/experiments/${encodeURIComponent(created.job_id)}`);
    } catch (error) {
      if (shown.current) setProblem(problemOf(error));
    } finally {
      sending.current = false;
      if (shown.current) setBusy(false);
    }
  };

  const at = (field: string) =>
    problem?.field === field ? (
      <p id={`${field}-problem`} role="alert" className="notice error">
        {problem.text}
      </p>
    ) : null;
  const invalid = (field: string) =>
    problem?.field === field
      ? { "aria-invalid": true, "aria-describedby": `${field}-problem` }
      : {};

  return (
    <form onSubmit={submit} onChange={changed} noValidate>
      <SuitePicker
        suites={suites}
        value={suite.digest}
        onChange={(next) => {
          setDigest(next);
          if (!suites.find((s) => s.digest === next)?.cases.includes("hop-01")) {
            setHandoffs(false);
          }
          setAgreed(false);
        }}
        problem={problem?.field === "suite_digest" ? problem.text : undefined}
      />
      {at("suite_digest")}
      {variants.some((v) => isTransfer(v.id)) && suite.cases.includes("hop-01") && (
        <label className="choice">
          <input
            type="checkbox"
            checked={handoffs}
            onChange={(event) => {
              setHandoffs(event.target.checked);
              setAgreed(false);
            }}
          />
          Compare repeated handoffs on hop-01 (mock only)
        </label>
      )}
      <VariantTable
        variants={variants.filter((v) => isTransfer(v.id) === handoffs)}
        mode={mode}
        chosen={chosen}
        onChange={handoffs ? setTransferArms : setRegular}
        problem={problem?.field === "variants" ? problem.text : undefined}
      />
      {at("variants")}
      <label className="field">
        Repeats (1 to {catalog.max_repeats})
        <input
          id="repeats"
          type="number"
          min={1}
          max={catalog.max_repeats}
          value={repeats}
          {...invalid("repeats")}
          onChange={(event) => setRepeats(event.target.value)}
        />
      </label>
      {at("repeats")}
      <p role="status">
        {cases} {cases === 1 ? "case" : "cases"} × {selected.length} variants ×{" "}
        {repeatable ? times : 0} repeats = <strong>{cells} cells</strong>
        {cells > catalog.max_cells && `: more than the limit of ${catalog.max_cells}`}. Each cell is
        meant to run with a cold cache.
      </p>

      <fieldset>
        <legend>Mode</legend>
        <label className="choice">
          <input
            id="mode"
            type="radio"
            name="mode"
            checked={mode === "offline"}
            onChange={() => pick("offline")}
          />
          Offline: no provider call, no spend, measures no savings
        </label>
        <label className="choice">
          <input
            type="radio"
            name="mode"
            checked={mode === "paid"}
            disabled={!paidPossible}
            onChange={() => pick("paid")}
          />
          Paid: calls the provider and spends money
        </label>
        {!paidPossible && (
          <p className="hint">
            Paid is unavailable: {revision ? "no connection is ready" : "there is no price revision"}
            . Offline jobs and their reports still work.
          </p>
        )}
        {at("mode")}
        {mode === "paid" && (
          <>
            <p>
              Currency: <strong>USD</strong>. Price revision: <strong>{revision}</strong>.
            </p>
            <label className="field">
              Spending cap (USD)
              <input
                id="cap"
                inputMode="decimal"
                autoComplete="off"
                value={cap}
                {...invalid("cap")}
                onChange={(event) => setCap(event.target.value)}
              />
            </label>
            {at("cap")}
            <label className="choice">
              <input
                id="price_revision"
                type="checkbox"
                checked={agreed}
                {...invalid("price_revision")}
                onChange={(event) => setAgreed(event.target.checked)}
              />
              Spend real money in USD, up to this cap, at price revision {revision}
            </label>
            {at("price_revision")}
          </>
        )}
      </fieldset>

      {problem && !problem.field && (
        <p role="alert" className="notice error">
          {problem.text}
        </p>
      )}
      {problem?.field === "price_revision" && (
        <button type="button" onClick={reload}>
          Reload prices
        </button>
      )}
      <button type="submit" disabled={!ready || busy}>
        {mode === "paid" ? "Start paid comparison" : "Start offline comparison"}
      </button>
    </form>
  );
}
