import { Cloud, Cpu, Layers } from "lucide-react";
import type { SettingsPage } from "../../lib/types";
import { PageNav, type PageLink } from "./PageNav";

const KINDS: PageLink[] = [
  { page: "cloud-models", icon: <Cloud size={14} />, label: "Cloud models", is: "hosted, priced by the token" },
  { page: "local-models", icon: <Cpu size={14} />, label: "Local models", is: "run on this machine, free" },
  { page: "combos", icon: <Layers size={14} />, label: "Model combos", is: "one model per stage" },
];

/** The Settings pages that make up "Models": one entry in the rail, and where
 *  the model picker's "Manage models…" leads. */
export const MODEL_PAGES: SettingsPage[] = KINDS.map((kind) => kind.page);

export function ModelsNav({ current }: { current: SettingsPage }) {
  return <PageNav label="Kinds of models" links={KINDS} current={current} />;
}
