import type { CSSProperties, ReactNode } from "react";
import { stageName, usdLabel } from "../../lib/combos";
import type { UsageReport, UsageReportRow } from "../../lib/types";
import { useModelName } from "../../lib/useModelName";
import { tokens } from "./SpendTable";

const allTokens = (row: UsageReportRow) => row.prompt_tokens + row.completion_tokens;

/** `part` as a percentage of `whole`, never rounding something to nothing. */
function share(part: number, whole: number): string {
  if (!whole || !part) return "0%";
  const pct = (part / whole) * 100;
  return pct < 1 ? "<1%" : `${Math.round(pct)}%`;
}

/** Where the tokens went against where the money went: one row per group,
 *  its tokens and its cost each drawn on their own scale, so a row that is
 *  short on one side and long on the other is a model priced unlike the rest.
 *  Tokens are split by whether the provider had them cached, which is most of
 *  why a long bar can be cheap. `SpendTable` holds the same figures. */
export function SpendBars({ report }: { report: UsageReport }) {
  const modelName = useModelName();
  const { rows, total } = report;
  // One group is all of both: nothing to compare.
  if (rows.length < 2) return null;

  const mostTokens = Math.max(...rows.map(allTokens));
  const mostUsd = Math.max(...rows.map((row) => row.usd ?? 0));
  const named = (row: UsageReportRow) => {
    if (!row.key) return report.by === "stage" || report.by === "combo" ? "No combo" : "Other";
    if (report.by === "model") return modelName(row.key);
    return report.by === "stage" ? stageName(row.key) : row.key;
  };
  const top = rows.reduce((a, b) => ((b.usd ?? 0) > (a.usd ?? 0) ? b : a));
  // A share of a floor would be a guess, so say nothing about one.
  const headline =
    total.complete && total.usd && top.usd
      ? { cost: share(top.usd, total.usd), tokens: share(allTokens(top), allTokens(total)) }
      : null;

  return (
    <figure className="spend-bars" aria-label="Tokens used against cost">
      {headline && (
        <figcaption className="spend-bars-headline">
          <strong>{named(top)}</strong> was {headline.cost} of the cost on {headline.tokens} of the tokens.
        </figcaption>
      )}
      <div className="spend-bars-head" aria-hidden="true">
        <span />
        <span>
          Tokens
          <i className="spend-key cached" /> cached
          <i className="spend-key fresh" /> new
        </span>
        <span>Cost</span>
      </div>
      <ul>
        {rows.map((row, i) => {
          const used = allTokens(row);
          const fresh = used - row.cached_prompt_tokens;
          const cost = usdLabel(row.usd, row.complete);
          return (
            <li
              key={row.key}
              tabIndex={0}
              style={{ "--row": i } as CSSProperties}
              aria-label={`${named(row)}: ${tokens(used)} tokens, ${cost}`}
            >
              <span className="spend-bars-name">
                {named(row)}
                {report.by !== "model" && <small>{row.models.map(modelName).join(", ")}</small>}
              </span>
              <Bar of={used / mostTokens} label={tokens(used)}>
                {row.cached_prompt_tokens > 0 && <i className="cached" style={{ flexGrow: row.cached_prompt_tokens }} />}
                {fresh > 0 && <i className="fresh" style={{ flexGrow: fresh }} />}
              </Bar>
              <Bar of={mostUsd ? (row.usd ?? 0) / mostUsd : 0} label={cost}>
                <i className="cost" />
              </Bar>
              <span className="spend-bars-tip" role="tooltip">
                <b>{tokens(row.cached_prompt_tokens)}</b> cached input
                <b>{tokens(row.prompt_tokens - row.cached_prompt_tokens)}</b> new input
                <b>{tokens(row.completion_tokens)}</b> output
                <b>{row.calls}</b> {row.calls === 1 ? "call" : "calls"}
                <b>{share(used, allTokens(total))}</b> of all tokens
                {total.complete && row.usd != null && (
                  <>
                    <b>{share(row.usd, total.usd ?? 0)}</b> of the cost
                  </>
                )}
              </span>
            </li>
          );
        })}
      </ul>
    </figure>
  );
}

/** One bar, `of` its column's longest, with its figure at the tip. */
function Bar({ of, label, children }: { of: number; label: string; children: ReactNode }) {
  return (
    <span className="spend-bar">
      {of > 0 && (
        <span className="spend-bar-fill" style={{ "--of": of } as CSSProperties}>
          {children}
        </span>
      )}
      <span className="spend-bar-value">{label}</span>
    </span>
  );
}
