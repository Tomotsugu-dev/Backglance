import { useMemo, type CSSProperties } from "react";
import { useTranslation } from "react-i18next";
import { ChevronRight, X } from "lucide-react";
import { useSettings } from "../../state/settings";
import { useDurationFormatter } from "../../utils/duration";
import { splitTitle } from "../AppDetailDrawer/splitTitle";
import type { WindowPick } from "../AppDetailDrawer/windowPick";
import { IconButton } from "../Button/IconButton";
import { SiteIcon } from "../SiteIcon/SiteIcon";
import { useSiteIcons } from "../SiteIcon/useSiteIcons";
import type { ChartPart } from "./AppTimeChart";
import { shownMinutes } from "./chartScale";
import styles from "./AppDetailPage.module.css";

interface PickedLineProps {
  pick: WindowPick;
  kind: ChartPart["kind"];
  color: string;
  /** 它在正在看的这段时间里用了多久 */
  secs: number;
  /** 应用在这段时间里用了多久；null = 还没查到 */
  appSecs: number | null;
  onPick: (pick: WindowPick | null) => void;
}

/** 时间图上面那一行：点中的是哪个窗口、用了多久、占应用几成。也是图例：深色是它，淡色是应用其余的时间。 */
export function PickedLine({ pick, kind, color, secs, appSecs, onPick }: PickedLineProps) {
  const { t } = useTranslation();
  const fmtHM = useDurationFormatter();
  const { settings } = useSettings();
  const { host } = pick;
  const hosts = useMemo(() => (host === null ? null : [host]), [host]);
  const { icons } = useSiteIcons(hosts, settings?.downloadSiteIcons === true);
  const siteName = host ?? t("appDetail.sites.unknown");

  const title = pick.title === undefined ? siteName : pick.title || t("appDetail.untitledWindows");
  const [head, tail] = pick.title === undefined ? [title, ""] : splitTitle(title);
  // 比应用多一点点：两边是前后脚查的，算 100%。多得多就是两边算的范围不一样（隐藏的网站），不写
  const share = appSecs !== null && appSecs > 0 ? (secs / appSecs) * 100 : null;
  const percent =
    share === null || share > 110 ? null : share < 1 ? "<1" : Math.min(Math.round(share), 100);

  return (
    <div
      className={styles.picked}
      style={{ "--bar": color } as CSSProperties}
      data-part="picked-line"
    >
      <span className={styles.swatch} aria-hidden />
      {kind === "page" && (
        <>
          <button
            type="button"
            className={styles.pickedSite}
            aria-label={siteName}
            onClick={() => onPick({ host })}
          >
            <SiteIcon path={host === null ? undefined : icons[host]} />
            <span>{siteName}</span>
          </button>
          <ChevronRight size={12} strokeWidth={2} className={styles.pickedSep} aria-hidden />
        </>
      )}
      <span className={styles.pickedTitle} title={title}>
        {head}
        {tail && <span>{tail}</span>}
      </span>
      <span className={styles.pickedTime}>{fmtHM(shownMinutes(secs))}</span>
      {percent !== null && (
        <span className={styles.pickedShare}>{t("appDetail.share", { percent })}</span>
      )}
      <span className={styles.pickedRest}>
        <span className={styles.swatch} data-rest aria-hidden />
        {t("appDetail.rest")}
      </span>
      <IconButton
        size="sm"
        icon={X}
        label={t("appDetail.wholeApp")}
        className={styles.pickedClose}
        onClick={() => onPick(null)}
      />
    </div>
  );
}
