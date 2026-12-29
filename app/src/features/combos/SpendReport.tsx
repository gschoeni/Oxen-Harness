import { useState } from "react";
import type { CSSProperties, ReactNode } from "react";
import { stageName, usdLabel } from "../../lib/combos";
import type { UsageReport, UsageReportRow } from "../../lib/types";
import { useModelName } from "../../lib/useModelName";
import { SpendTable, tokens } from "./SpendTable";

const used = (row: UsageReportRow) => row.prompt_tokens + row.completion_tokens;
const share = (part: number, whole: number) => (whole > 0 ? part / whole : 0);

/** The two measures a group is drawn by, and how each reads as a figure. */
const MEASURES = {
  cost: {
    label: "Cost",
    size: (row: UsageReportRow) => row.usd ?? 0,
    figure: (row: UsageReportRow) => usdLabel(row.usd, row.complete),
    unit: "",
  },
  tokens: {
    label: "Tokens",
    size: used,
    figure: (row: UsageReportRow) => tokens(used(row)),
    unit: " tokens",
  },
};
type Measure = keyof typeof MEASURES;

/** What a report's calls cost, at a glance: the total, then each group's
 *  share of the money and of the tokens. Both bars are shares, on one scale,
 *  so their lengths compare: more cost than tokens is a dear model, less a
 *  cheap one. The measure sorted by leads everywhere (the large total, the
 *  accent bar on top, the bright figure). The rest waits under Details. */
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
  const [sort, setSort] = useState<Measure>("cost");
  const { total } = report;
  const lead = MEASURES[sort];
  const rest = MEASURES[sort === "cost" ? "tokens" : "cost"];
  const rows = [...report.rows].sort((a, b) => lead.size(b) - lead.size(a));
  const shareOf = (measure: typeof lead, row: UsageReportRow) => share(measure.size(row), measure.size(total));
  const longest = Math.max(...rows.flatMap((row) => [shareOf(lead, row), shareOf(rest, row)]), 0);
  const named = (row: UsageReportRow) => {
    if (!row.key) return report.by === "stage" || report.by === "combo" ? "No combo" : "Other";
    if (report.by === "model") return modelName(row.key);
    return report.by === "stage" ? stageName(row.key) : row.key;
  };

  return (
    <div className="spend-report">
      <div className="spend-total">
        {[lead, rest].map((measure) => (
          <span key={measure.label} className={`spend-key ${measure === lead ? "lead" : "rest"}`}>
            {measure.figure(total)}
            {measure.unit}
          </span>
        ))}
        {rows.length > 1 && (
          <div className="spend-sort" role="group" aria-label="Sort by">
            {(Object.keys(MEASURES) as Measure[]).map((key) => (
              <button key={key} type="button" aria-pressed={key === sort} onClick={() => setSort(key)}>
                {MEASURES[key].label}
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
              <small>{rest.figure(row)}</small>
              <span>{lead.figure(row)}</span>
            </span>
            <span className="spend-pair" aria-hidden="true">
              <Bar kind="lead" of={share(shareOf(lead, row), longest)} />
              <Bar kind="rest" of={share(shareOf(rest, row), longest)} />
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

function Bar({ kind, of }: { kind: "lead" | "rest"; of: number }) {
  return <i className={kind} style={{ "--of": of } as CSSProperties} hidden={of <= 0} />;
}
