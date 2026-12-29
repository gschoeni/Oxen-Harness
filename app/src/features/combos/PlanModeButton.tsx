import { useState } from "react";
import { Map as MapIcon } from "lucide-react";
import { Button } from "../../components/ui";
import { useStore } from "../../lib/store";

/** Single-model entry point. The plan card owns the read-only state and exit. */
export function PlanModeButton({ disabled }: { disabled: boolean }) {
  const session = useStore((s) => s.session?.session_id);
  const changePlanMode = useStore((s) => s.changePlanMode);
  const ingestNotice = useStore((s) => s.ingestNotice);
  const [busy, setBusy] = useState(false);

  async function enter() {
    if (!session) return;
    setBusy(true);
    try {
      await changePlanMode(true);
    } catch (e) {
      ingestNotice({ session, kind: "plan_mode", text: `Couldn't start planning: ${String(e)}` });
    } finally {
      setBusy(false);
    }
  }

  return (
    <Button
      type="button"
      size="sm"
      variant="ghost"
      className="picker-btn"
      onClick={enter}
      disabled={!session || disabled || busy}
      title="Research read-only and propose a plan for your approval"
    >
      <MapIcon size={13} />
      Plan first
    </Button>
  );
}
