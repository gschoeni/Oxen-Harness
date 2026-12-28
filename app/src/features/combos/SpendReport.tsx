import { useState } from "react";
import type { CSSProperties, ReactNode } from "react";
import { stageName, usdLabel } from "../../lib/combos";
import type { UsageReport, UsageReportRow } from "../../lib/types";
import { useModelName } from "../../lib/useModelName";
import { SpendTable, tokens } from "./SpendTable";

const used = (row: UsageReportRow) => row.prompt_tokens + row.completion_tokens;
const share = (part: number, whole: number) => (whole > 0 ? part / whole : 0);

const SORTS = {
  cost: { label: "Cost", size: (row: UsageReportRow) => row.usd ?? 0 },
  tokens: { label: "Tokens", size: used },
};
type Sort = keyof typeof SORTS;

/** What a report's calls cost, at a glance: the total, then each group's
 *  share of the money over its share of the tokens. Both bars are shares, on
 *  one scale, so a cost bar longer than its token bar is a dear model and a
 *  shorter one a cheap one. Everything else waits under Details. */
export function SpendReport({
  report,
  caption,
  children,
}: {
  report: UsageReport;
  caption: string;
  /** Notes to go under the table. */
  children?: ReactNode;
}) {
  const modelName = useModelName();
  const [sort, setSort] = useState<Sort>("cost");
  const { total } = report;
  const { size } = SORTS[sort];
  const rows = [...report.rows].sort((a, b) => size(b) - size(a));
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
        {rows.length > 1 && (
          <div className="spend-sort" role="group" aria-label="Sort by">
            {(Object.keys(SORTS) as Sort[]).map((key) => (
              <button key={key} type="button" aria-pressed={key === sort} onClick={() => setSort(key)}>
                {SORTS[key].label}
              </button>
            ))}
          </div>
        )}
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
        <SpendTable report={{ ...report, rows }} caption={caption} />
        {children}
      </details>
    </div>
  );
}

function Bar({ kind, of }: { kind: "cost" | "used"; of: number }) {
  return <i className={kind} style={{ "--of": of } as CSSProperties} hidden={of <= 0} />;
}
