import { Outlet } from "react-router-dom";
import { useTranslation } from "react-i18next";
import { TabNav, type TabDef } from "../../../components/TabNav/TabNav";

const SUB_TABS: TabDef[] = [
  { to: "", labelKey: "settings.ai.tabs.models", end: true },
  { to: "summary", labelKey: "settings.ai.tabs.summary" },
  { to: "prompt", labelKey: "settings.ai.tabs.prompt" },
];

/** Settings → AI: three sub-tabs for the models, the summaries and the prompt. */
export default function AiTab() {
  const { t } = useTranslation();
  // A block, not a flex box: the sub-tab bar keeps its own space below it
  return (
    <div>
      <TabNav tabs={SUB_TABS} ariaLabel={t("settings.tabs.ai")} />
      <Outlet />
    </div>
  );
}
