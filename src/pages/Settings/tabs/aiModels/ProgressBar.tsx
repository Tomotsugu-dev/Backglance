import { useRef } from "react";
import { useTranslation } from "react-i18next";
import { progressShare } from "./progress";
import s from "./aiModels.module.css";

/** The bar for every download on this page, with "label · 120.0 / 3200.0 MB".
 *  Without a total the bar slides and the total reads "?".
 *  The numbers only go up, because progress events sometimes arrive out of order:
 *  give the bar a new `key` when it starts showing another file. */
export function ProgressBar({
  label,
  downloaded,
  total,
}: {
  label: string;
  downloaded: number;
  total: number | null;
}) {
  const { t } = useTranslation();
  const maxRef = useRef(0);
  if (downloaded > maxRef.current) maxRef.current = downloaded;
  const share = progressShare(maxRef.current, total);
  const mb = (bytes: number) => (bytes / 1024 / 1024).toFixed(1);
  return (
    <div className={s.progress}>
      <div className={s.track}>
        <div
          className={`${s.fill} ${share === null ? s.fillUnknown : ""}`}
          style={share === null ? undefined : { width: `${share * 100}%` }}
        />
      </div>
      <span className={s.meta}>
        {label} · {mb(maxRef.current)} /{" "}
        {total ? mb(total) : t("aiSettings.models.card.progressUnknownTotal")}{" "}
        {t("aiSettings.models.card.progressUnit")}
      </span>
    </div>
  );
}
