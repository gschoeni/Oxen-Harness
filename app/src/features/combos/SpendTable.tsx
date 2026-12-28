import { usdLabel } from "../../lib/combos";
import type { UsageReport, UsageReportRow } from "../../lib/types";
import "./combos.css";

/** Token counts in the unit a person compares: `950`, `12.4K`, `1.2M`. */
export function tokens(n: number): string {
  if (n >= 1_000_000) return `${(n / 1_000_000).toFixed(1)}M`;
  if (n >= 1_000) return `${(n / 1_000).toFixed(1)}K`;
  return String(n);
}

/** What an empty group key means for each grouping. */
function keyLabel(by: string, key: string): string {
  if (key) return key;
  return by === "stage" || by === "combo" ? "(no combo)" : "—";
}

function cachedShare(row: UsageReportRow): string {
  if (!row.prompt_tokens) return "0%";
  return `${Math.round((row.cached_prompt_tokens / row.prompt_tokens) * 100)}%`;
}

/** A usage report as a table: one row per stage (or model, combo, day),
 *  costliest first, then the total the rows sum to. A figure with a `+` is
 *  a floor: some of its calls ran on a model with no rate on record. */
export function SpendTable({ report, caption }: { report: UsageReport; caption?: string }) {
  const showModels = report.by !== "model";
  const unpriced = report.total.unpriced_models;
  return (
    <>
      <table className="stage-spend">
        {caption && <caption className="sr-only">{caption}</caption>}
        <thead>
          <tr>
            <th scope="col">{report.by}</th>
            {showModels && <th scope="col">models</th>}
            <th scope="col">calls</th>
            <th scope="col">input</th>
            <th scope="col">cached</th>
            <th scope="col">output</th>
            <th scope="col">cost</th>
          </tr>
        </thead>
        <tbody>
          {report.rows.map((row) => (
            <tr key={row.key}>
              <td>{keyLabel(report.by, row.key)}</td>
              {showModels && (
                <td className="stage-spend-models" title={row.models.join(", ")}>
                  {row.models.join(", ")}
                </td>
              )}
              <td>{row.calls}</td>
              <td>{tokens(row.prompt_tokens)}</td>
              <td>{cachedShare(row)}</td>
              <td>{tokens(row.completion_tokens)}</td>
              <td>{usdLabel(row.usd, row.complete)}</td>
            </tr>
          ))}
        </tbody>
        <tfoot>
          <tr>
            <td>total</td>
            {showModels && <td />}
            <td>{report.total.calls}</td>
            <td>{tokens(report.total.prompt_tokens)}</td>
            <td>{cachedShare(report.total)}</td>
            <td>{tokens(report.total.completion_tokens)}</td>
            <td>{usdLabel(report.total.usd, report.total.complete)}</td>
          </tr>
        </tfoot>
      </table>
      {!report.total.complete && (
        <p className="stage-spend-note">
          {unpriced.length > 0
            ? `+ means at least this much: no rate is on record for ${unpriced.join(", ")}.`
            : "+ means at least this much: some usage could not be recorded."}
        </p>
      )}
    </>
  );
}
