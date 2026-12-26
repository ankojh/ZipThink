import type { Mode, VariantInfo } from "./types";
import { ABOUT, why } from "./words";

/** Why a variant cannot be part of a job in this mode, if it cannot. */
export function blocked(variant: VariantInfo, all: VariantInfo[], mode: Mode): string | undefined {
  if (!variant.modes.includes(mode)) return `Cannot run ${mode}`;
  const main = all.find((other) => other.id === "direct")?.model;
  if (variant.group === "model_change" && (!variant.model || variant.model === main)) {
    return "No separate cheap model is configured";
  }
  if (mode === "paid" && variant.unavailable) return why(variant.unavailable);
  if (mode === "paid" && !variant.priced) return "No current price for its model";
  return undefined;
}

export const isTransfer = (id: string) => /^(compact|prose)_[135]$/.test(id);

const kind = (variant: VariantInfo) =>
  variant.id.startsWith("prose_") || variant.id === "direct"
    ? "Baseline"
    : variant.group === "model_change"
      ? "Model change"
      : "Compression";

function cacheDifference(variant: VariantInfo): string {
  if (isTransfer(variant.id)) {
    const [method, depth] = variant.id.split("_");
    return `${method === "prose" ? "Full prose" : "Compact JSON"} · depth ${depth} · same receiver`;
  }
  if (variant.id === "direct") return "Baseline: the original request, unchanged";
  return variant.group === "model_change"
    ? "Another model cannot reuse the direct arm's prompt cache"
    : "Same model, changed request: cache reuse can differ from direct";
}

export function VariantTable({
  variants,
  mode,
  chosen,
  onChange,
  problem,
}: {
  variants: VariantInfo[];
  mode: Mode;
  chosen: string[];
  onChange: (chosen: string[]) => void;
  problem?: string;
}) {
  return (
    <div className="table" role="region" aria-label="Variants" tabIndex={0}>
      <table>
        <caption>Variants, with their model and cache differences</caption>
        <thead>
          <tr>
            <th scope="col">Variant</th>
            <th scope="col">Model</th>
            <th scope="col">Cache difference</th>
          </tr>
        </thead>
        <tbody>
          {/* The baseline first. */}
          {[...variants]
            .sort((a, b) => Number(b.id === "direct") - Number(a.id === "direct"))
            .map((variant, index) => {
              const reason = blocked(variant, variants, mode);
              return (
                <tr key={variant.id}>
                  <th scope="row">
                    <label className="choice">
                      <input
                        type="checkbox"
                        id={index === 0 ? "variants" : undefined}
                        checked={!reason && chosen.includes(variant.id)}
                        disabled={!!reason}
                        aria-describedby={problem ? "variants-problem" : undefined}
                        onChange={(event) =>
                          onChange(
                            event.target.checked
                              ? [...chosen, variant.id]
                              : chosen.filter((id) => id !== variant.id),
                          )
                        }
                      />
                      {variant.id}
                    </label>
                    {ABOUT[variant.id] && <div className="hint">{ABOUT[variant.id]}</div>}
                    {reason && <div className="hint">{reason}</div>}
                  </th>
                  <td>
                    {variant.model ?? "None configured"}
                    <div className="hint">{kind(variant)}</div>
                  </td>
                  <td>{cacheDifference(variant)}</td>
                </tr>
              );
            })}
        </tbody>
      </table>
    </div>
  );
}
