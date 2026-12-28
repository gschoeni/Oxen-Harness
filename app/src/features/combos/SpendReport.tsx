import type { CSSProperties, ReactNode } from "react";
import { stageName, usdLabel } from "../../lib/combos";
import type { UsageReport, UsageReportRow } from "../../lib/types";
import { useModelName } from "../../lib/useModelName";
import { SpendTable, tokens } from "./SpendTable";

const used = (row: UsageReportRow) => row.prompt_tokens + row.completion_tokens;
const share = (part: number, whole: number) => (whole > 0 ? part / whole : 0);

/** What a report's calls cost, at a glance: the total, then each group's
 *  share of the money over its share of the tokens. Both bars are shares, on
 *  one scale, so a cost bar longer than its token bar is a dear model and a
 *  shorter one a cheap one. Everything else waits under Details. */
export function SpendReport({
  report,
  caption,
  cuts,
  children,
}: {
  report: UsageReport;
  caption: string;
  /** Controls that change how the report is cut, set beside the total. */
  cuts?: ReactNode;
  /** Notes to go under the table. */
  children?: ReactNode;
}) {
  const modelName = useModelName();
  const { rows, total } = report;
  const shares = rows.map((row) => ({
    cost: share(row.usd ?? 0, total.usd ?? 0),
    tokens: share(used(row), used(total)),
  }));
  const longest = Math.max(...shares.flatMap((s) => [s.cost, s.tokens]), 0);
  const named = (row: UsageReportRow) => {
    if (!row.key) return report.by === "stage" || report.by === "combo" ? "No combo" : "Other";
    if (report.by === "model") return modelName(row.key);
    return report.by === "stage" ? stageName(row.key) : row.key;
  };

  return (
    <div className="spend-report">
      <div className="spend-total">
        <span className="spend-key cost">{usdLabel(total.usd, total.complete)}</span>
        <span className="spend-key used">{tokens(used(total))} tokens</span>
        {cuts}
      </div>
      <ul className="spend-rows">
        {rows.map((row, i) => (
          <li key={row.key} style={{ "--row": i } as CSSProperties}>
            <span className="spend-name">
              {named(row)}
              {report.by !== "model" && <small>{row.models.map(modelName).join(", ")}</small>}
            </span>
            <span className="spend-figures">
              <small>{tokens(used(row))}</small>
              {usdLabel(row.usd, row.complete)}
            </span>
            <span className="spend-pair" aria-hidden="true">
              <Bar kind="cost" of={share(shares[i].cost, longest)} />
              <Bar kind="used" of={share(shares[i].tokens, longest)} />
            </span>
          </li>
        ))}
      </ul>
      {/* A total that is only a floor says why without being asked. */}
      <details className="spend-details" open={!total.complete}>
        <summary>Details</summary>
        <SpendTable report={report} caption={caption} />
        {children}
      </details>
    </div>
  );
}

function Bar({ kind, of }: { kind: "cost" | "used"; of: number }) {
  return <i className={kind} style={{ "--of": of } as CSSProperties} hidden={of <= 0} />;
}
