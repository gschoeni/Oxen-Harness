import { Fragment } from "react";
import { stageName } from "../../lib/combos";
import { useModelName } from "../../lib/useModelName";
import type { Item } from "./thread";

/** The line where a combo chat changes hands: which stage starts here, and
 *  which model did the work below it. */
export function StageMark({ item }: { item: Extract<Item, { kind: "stage" }> }) {
  const modelName = useModelName();
  return (
    <div className="stage-mark" title={item.steps.map((s) => s.model).join(", ")}>
      {item.steps.map(({ stage, model }) => (
        <Fragment key={`${stage}/${model}`}>
          <span className="stage-mark-stage">{stage ? stageName(stage) : "No combo"}</span>
          <span className="stage-mark-model">{modelName(model)}</span>
        </Fragment>
      ))}
      <span className="stage-mark-rule" aria-hidden />
      {item.reason && <span className="stage-mark-reason">{item.reason}</span>}
    </div>
  );
}
