import type { Field } from "./fields";
import { show, type Sourced, type Value } from "./model";

interface Props {
  field: Field;
  value: Value | undefined;
  installation: Sourced | undefined;
  /** From the last check of this very draft. */
  effective: Sourced | undefined;
  error: string | undefined;
  connections: string[];
  disabled: boolean;
  onChange(value: Value | undefined): void;
}

/** What "set here" starts from: the installation's value, else nothing typed. */
function initial(field: Field, installation: unknown): Value {
  if (field.kind === "enumList" || field.kind === "aliasList") {
    const items = Array.isArray(installation) ? installation.map(String) : [];
    return field.kind === "aliasList" && items.length ? items.join(", ") : items;
  }
  if (field.kind === "bool") return installation === true;
  return installation === undefined || installation === null ? "" : String(installation);
}

/** One field: inherited, or set here with its own control. */
export function FieldRow(props: Props) {
  const { field, value, installation, effective, error, disabled, onChange } = props;
  const id = `field-${field.path}`;
  const describedBy = error ? `${id}-problem ${id}-help` : `${id}-help`;
  const control = {
    id,
    "aria-label": field.label,
    "aria-describedby": describedBy,
    "aria-invalid": error ? true : undefined,
    disabled: disabled || Boolean(field.fixed),
  };
  let input = null;
  if (value !== undefined) {
    if (field.kind === "bool") {
      input = (
        <label className="choice">
          <input
            {...control}
            type="checkbox"
            checked={value === true}
            onChange={(event) => onChange(event.target.checked)}
          />
          {value ? "Yes" : "No"}
        </label>
      );
    } else if (field.kind === "enum") {
      input = (
        <select {...control} value={String(value)} onChange={(e) => onChange(e.target.value)}>
          {value === "" && <option value="">Choose…</option>}
          {field.options.map((option) => (
            <option key={option}>{option}</option>
          ))}
        </select>
      );
    } else if (field.kind === "enumList" || field.path === "privacy.allowed_connections") {
      const chosen = Array.isArray(value) ? value : String(value).split(/,\s*/).filter(Boolean);
      const options = field.kind === "enumList" ? field.options : props.connections;
      input = (
        <div className="actions">
          {[...new Set([...options, ...chosen])].map((option, at) => (
            <label key={option} className="choice">
              <input
                {...control}
                id={at === 0 ? id : `${id}-${at}`}
                aria-label={`${field.label}: ${option}`}
                type="checkbox"
                checked={chosen.includes(option)}
                onChange={(event) => {
                  const next = event.target.checked
                    ? [...chosen, option]
                    : chosen.filter((item) => item !== option);
                  onChange(field.kind === "aliasList" && next.length ? next.join(", ") : next);
                }}
              />
              {option}
            </label>
          ))}
          {chosen.length === 0 && <span className="hint">Set to an empty list: allows none.</span>}
        </div>
      );
    } else if (field.kind === "aliasList") {
      const none = Array.isArray(value);
      input = (
        <>
          <label className="choice">
            <input
              type="checkbox"
              checked={none}
              disabled={control.disabled}
              onChange={(event) => onChange(event.target.checked ? [] : "")}
            />
            Allow none (empty list)
          </label>
          {!none && <input {...control} value={String(value)} onChange={(e) => onChange(e.target.value)} />}
        </>
      );
    } else {
      input = (
        <input
          {...control}
          inputMode={field.kind === "integer" ? "numeric" : field.kind === "decimal" ? "decimal" : undefined}
          value={String(value)}
          onChange={(event) => onChange(event.target.value)}
        />
      );
    }
  }
  return (
    <div className="policy-field">
      <label className="choice">
        <input
          id={`set-${field.path}`}
          type="checkbox"
          checked={value !== undefined}
          aria-describedby={describedBy}
          disabled={control.disabled}
          onChange={(event) =>
            onChange(event.target.checked ? initial(field, installation?.value) : undefined)
          }
        />
        <span>
          Set <strong>{field.label}</strong> here
        </span>
      </label>
      {input}
      {error && (
        <p id={`${id}-problem`} role="alert" className="notice error">
          {field.label}: {error}
        </p>
      )}
      <p id={`${id}-help`} className="hint">
        {field.help} {field.fixed} Installation: {show(installation?.value ?? "none")}.
        {effective && ` In effect: ${show(effective.value)} (set by ${effective.layer}).`}
      </p>
    </div>
  );
}
