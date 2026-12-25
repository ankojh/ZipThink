import { WORDS, type Path } from "./fields";
import { show, type Sourced } from "./model";

/** Effective values side by side, as the server merged them. Changes first. */
export function DiffTable({
  caption,
  before,
  after,
  heads,
}: {
  caption: string;
  before: Sourced[];
  after: Sourced[];
  heads: [string, string];
}) {
  const old = new Map(before.map((item) => [item.field, item]));
  const text = (item?: Sourced) => (item ? `${show(item.value)} (${item.layer})` : "unknown");
  const rows = after.map((item) => ({
    item,
    previous: old.get(item.field),
    changed: show(item.value) !== show(old.get(item.field)?.value),
  }));
  rows.sort((a, b) => Number(b.changed) - Number(a.changed));
  return (
    <div className="table">
      <table>
        <caption>{caption}</caption>
        <thead>
          <tr>
            <th scope="col">Setting</th>
            <th scope="col">{heads[0]}</th>
            <th scope="col">{heads[1]}</th>
            <th scope="col">Change</th>
          </tr>
        </thead>
        <tbody>
          {rows.map(({ item, previous, changed }) => (
            <tr key={item.field}>
              <th scope="row">{WORDS[item.field as Path]?.label ?? item.field}</th>
              <td>{text(previous)}</td>
              <td>{text(item)}</td>
              <td>{changed ? "changed" : "same"}</td>
            </tr>
          ))}
        </tbody>
      </table>
    </div>
  );
}
