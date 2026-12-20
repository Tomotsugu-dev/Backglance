import { useTranslation } from "react-i18next";
import { Globe } from "lucide-react";
import type { SiteBrowser } from "../../api/hindsight";
import { AppIcon } from "../../components/AppIcon/AppIcon";
import styles from "./BrowserTabs.module.css";

/** The tab for the settings that all browsers share. Same as the backend's `ALL_BROWSERS`. */
export const ALL_BROWSERS = "";

interface BrowserTabsProps {
  browsers: SiteBrowser[];
  /** App group id of the picked browser, or `ALL_BROWSERS` */
  value: string;
  onChange: (browser: string) => void;
}

/** Picks whose settings the website tab shows: those for all browsers, or one browser's own. */
export function BrowserTabs({ browsers, value, onChange }: BrowserTabsProps) {
  const { t } = useTranslation();
  const tab = (id: string, label: string, icon: React.ReactNode) => (
    <button
      key={id}
      type="button"
      // Without it, the name of the icon is read out too
      aria-label={label}
      aria-pressed={value === id}
      className={`${styles.tab} ${value === id ? styles.active : ""}`}
      onClick={() => onChange(id)}
    >
      {icon}
      <span className={styles.label}>{label}</span>
    </button>
  );
  return (
    <div className={styles.tabs} role="group" aria-label={t("categories.sites.browsersAria")}>
      {tab(
        ALL_BROWSERS,
        t("categories.sites.allBrowsers"),
        <Globe size={14} strokeWidth={2} aria-hidden />,
      )}
      {browsers.map((b) =>
        tab(
          b.id,
          b.name,
          <AppIcon processName={b.iconProcess} fallbackColor="var(--text-faint)" size={14} />,
        ),
      )}
    </div>
  );
}
