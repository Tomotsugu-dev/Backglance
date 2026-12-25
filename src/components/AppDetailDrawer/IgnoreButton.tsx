import { useLayoutEffect, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import type { TitleUsage } from "../../api/hindsight";
import { useDurationFormatter } from "../../utils/duration";
import { ignoreKeywordFromTitle } from "../../utils/ignoreKeyword";
import { IconButton } from "../Button/IconButton";
import { ChartOffIcon } from "../icons/ChartOffIcon";
import { ignoreImpact } from "./windowPick";
import styles from "./WindowTitlesPage.module.css";

interface IgnoreButtonProps {
  title: string;
  titles: readonly TitleUsage[];
  appName: string;
  disabled: boolean;
  onIgnore: () => void;
}

/**
 * 应用页里一行末尾的「忽略」。规则按关键词匹配，常常不止去掉这一行，
 * 所以停上去就先写清楚：关键词是什么，这里会少多少，以前和以后也算。
 */
export function IgnoreButton({ title, titles, appName, disabled, onIgnore }: IgnoreButtonProps) {
  const { t } = useTranslation();
  const [open, setOpen] = useState(false);
  return (
    <span className={styles.ignoreSlot}>
      <IconButton
        onMouseEnter={() => setOpen(true)}
        onMouseLeave={() => setOpen(false)}
        onFocus={() => setOpen(true)}
        onBlur={() => setOpen(false)}
        size="sm"
        icon={ChartOffIcon}
        // 每一行都有这个按钮，读屏时要听得出是哪个窗口
        label={`${t("appDetail.ignore.button")} · ${title}`}
        title=""
        className={styles.ignoreBtn}
        disabled={disabled}
        onClick={onIgnore}
      />
      {open && !disabled && (
        <IgnoreTip keyword={ignoreKeywordFromTitle(title)} titles={titles} appName={appName} />
      )}
    </span>
  );
}

function IgnoreTip({
  keyword,
  titles,
  appName,
}: {
  keyword: string;
  titles: readonly TitleUsage[];
  appName: string;
}) {
  const { t } = useTranslation();
  const fmtHM = useDurationFormatter();
  const ref = useRef<HTMLSpanElement>(null);
  const [above, setAbove] = useState(false);
  // 下面放不下就翻到这一行上面，免得被滚动区切掉
  useLayoutEffect(() => {
    const tip = ref.current;
    const box = tip?.closest("[data-scroll-box]");
    if (!tip || !box) return;
    setAbove(tip.getBoundingClientRect().bottom > box.getBoundingClientRect().bottom);
  }, []);

  const { secs, rows } = ignoreImpact(titles, keyword, appName);
  return (
    <span ref={ref} role="tooltip" className={styles.ignoreTip} data-above={above || undefined}>
      <span>{t("appDetail.ignore.what", { keyword })}</span>
      <span>
        {t("appDetail.ignore.here", {
          time: fmtHM(Math.max(1, Math.round(secs / 60))),
          count: rows,
        })}
      </span>
      <span>{t("appDetail.ignore.always")}</span>
    </span>
  );
}
