import { Outlet, useNavigate } from "react-router-dom";
import { useTranslation } from "react-i18next";
import { type TabDef } from "../../components/TabNav/TabNav";
import { PageHeader } from "../../components/PageHeader/PageHeader";
import { IconButton } from "../../components/Button/IconButton";
import { AiSettingsIcon } from "../../components/icons/AiSettingsIcon";
import { ROUTES } from "../../config/nav";
import styles from "./AISummaryPage.module.css";

/** Tab 配置：日报 / 周报 / 月报。
 *  对话已提升为独立侧栏页面（/chat），搜索搬到了全部历史（/history/search）。
 */
const TAB_GROUPS: TabDef[][] = [
  [
    { to: "", labelKey: "aiSummary.tabs.daily", end: true },
    { to: "week", labelKey: "aiSummary.tabs.week" },
    { to: "month", labelKey: "aiSummary.tabs.month" },
  ],
];

/** The AI summary page: the title, three tabs, the gear that opens Settings → AI, and the open tab. */
export default function AISummaryPage() {
  const { t } = useTranslation();
  const navigate = useNavigate();

  return (
    <div className={styles.page}>
      {/* tab 条在标题行右边；滚出视口顶端时在视口顶部浮动居中显示（FloatingTabNav） */}
      <PageHeader
        title={t("aiSummary.title")}
        groups={TAB_GROUPS}
        actions={
          <IconButton
            icon={AiSettingsIcon}
            label={t("aiSettings.title")}
            size="lg"
            variant="soft"
            onClick={() => navigate(ROUTES.settingsAi)}
          />
        }
      />

      <section className={styles.tabContent}>
        <Outlet />
      </section>
    </div>
  );
}
