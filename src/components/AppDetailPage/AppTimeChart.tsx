import type { CSSProperties } from "react";
import { useTranslation } from "react-i18next";
import type { DetailBucket } from "../../api/hindsight";
import { formatAxisTick, useDurationFormatter } from "../../utils/duration";
import { dateKey, parseDateKey, type DateKey, type InsightScope } from "../../utils/insightWindows";
import { dateText, hourText, weekdayText } from "../InsightTiles/cardText";
import { barPercent, fullMinutes, isLowChart, isMonthTick, shownMinutes } from "./chartScale";
import styles from "./AppTimeChart.module.css";

const HOUR_TICKS = [0, 6, 12, 18, 24];

interface AppTimeChartProps {
  scope: InsightScope;
  /** 日统计每小时一格，周、月统计每天一格 */
  buckets: DetailBucket[];
  /** 还没查到：格子照画，不写用时 */
  loading: boolean;
  color: string;
  /** 这段时间里所有应用合计最多的一格（日统计是小时，周、月是天）有多少分钟 */
  busiest: number;
  /** 日统计：从选中的某个小时进来时标出那一格，刚才点的数字在这里能找到 */
  markedHour?: number | null;
  /** 选中的那天；null = 看整段 */
  selectedKey: DateKey | null;
  onSelectDay: (key: DateKey) => void;
}

/** 这个应用什么时候用的：日、月是竖着的柱子，周是一天一行。周、月里点一天就只看那天。 */
export function AppTimeChart(props: AppTimeChartProps) {
  return props.scope === "week" ? <WeekRows {...props} /> : <Columns {...props} />;
}

function Columns({
  scope,
  buckets,
  loading,
  color,
  busiest,
  markedHour = null,
  selectedKey,
  onSelectDay,
}: AppTimeChartProps) {
  const { t } = useTranslation();
  const fmtHM = useDurationFormatter();
  const full = fullMinutes(scope, busiest);
  const byHour = scope === "today";
  const low =
    byHour &&
    isLowChart(
      buckets.map((b) => b.secs),
      full,
    );
  const today = dateKey(new Date());
  const whenOf = (key: string) =>
    byHour ? hourText(parseInt(key, 10)) : `${dateText(t, key)} ${weekdayText(t, key)}`;
  // 小时柱点不了，读屏时整张图读成一句
  const summary = byHour
    ? buckets
        .filter((b) => b.secs > 0)
        .map((b) => `${whenOf(b.key)} ${fmtHM(shownMinutes(b.secs))}`)
        .join(", ")
    : undefined;

  return (
    <div className={styles.columns} data-part="chart" style={{ "--bar": color } as CSSProperties}>
      <div className={styles.plot} role={byHour ? "img" : undefined} aria-label={summary}>
        {[full / 2, full].map((m) => (
          <div key={m} className={styles.grid} style={{ bottom: `${(m / full) * 100}%` }}>
            <span className={styles.yTick}>{formatAxisTick(m)}</span>
          </div>
        ))}
        <div className={styles.bars}>
          {buckets.map((b, i) => {
            const minutes = shownMinutes(b.secs);
            const height = barPercent(b.secs, full);
            const future = !byHour && b.key > today;
            const inner = (
              <>
                <span
                  className={styles.bar}
                  style={{ height: `${height}%` }}
                  data-empty={minutes === 0 || undefined}
                />
                {low && minutes > 0 && (
                  <span className={styles.value} style={{ bottom: `${height}%` }}>
                    {formatAxisTick(minutes)}
                  </span>
                )}
                {!loading && !future && (
                  <span
                    className={styles.tip}
                    // 靠边的几格，提示往里对齐，免得被卡片切掉
                    data-align={i < 5 ? "start" : i >= buckets.length - 5 ? "end" : undefined}
                  >
                    {whenOf(b.key)} · {fmtHM(minutes)}
                  </span>
                )}
              </>
            );
            if (byHour) {
              return (
                <div
                  key={b.key}
                  className={styles.column}
                  data-marked={String(markedHour) === b.key || undefined}
                >
                  {inner}
                </div>
              );
            }
            return (
              <button
                key={b.key}
                type="button"
                className={styles.column}
                disabled={future}
                aria-pressed={selectedKey === b.key}
                aria-label={`${whenOf(b.key)} ${fmtHM(minutes)}`}
                data-dimmed={(selectedKey !== null && selectedKey !== b.key) || undefined}
                onClick={() => onSelectDay(b.key)}
              >
                {inner}
              </button>
            );
          })}
        </div>
      </div>
      {byHour ? (
        <div className={styles.hourAxis} aria-hidden>
          {HOUR_TICKS.map((h) => (
            <span key={h} style={{ left: `${(h / 24) * 100}%` }}>
              {String(h).padStart(2, "0")}
            </span>
          ))}
        </div>
      ) : (
        <div className={styles.dayAxis} aria-hidden>
          {buckets.map((b) => {
            const day = parseDateKey(b.key).getDate();
            return (
              <span key={b.key}>
                {isMonthTick(day, buckets.length) && <span className={styles.dayTick}>{day}</span>}
              </span>
            );
          })}
        </div>
      )}
    </div>
  );
}

function WeekRows({
  buckets,
  loading,
  color,
  busiest,
  selectedKey,
  onSelectDay,
}: AppTimeChartProps) {
  const { t } = useTranslation();
  const fmtHM = useDurationFormatter();
  const full = fullMinutes("week", busiest);
  const today = dateKey(new Date());

  return (
    <div className={styles.week} data-part="chart" style={{ "--bar": color } as CSSProperties}>
      {buckets.map((b) => {
        const date = parseDateKey(b.key);
        return (
          <button
            key={b.key}
            type="button"
            className={styles.day}
            disabled={b.key > today}
            aria-pressed={selectedKey === b.key}
            data-dimmed={(selectedKey !== null && selectedKey !== b.key) || undefined}
            onClick={() => onSelectDay(b.key)}
          >
            <span className={styles.dayLabel}>
              <span className={styles.dow}>{weekdayText(t, b.key)}</span>
              <span className={styles.date}>
                {t("week.shortDate", { month: date.getMonth() + 1, day: date.getDate() })}
              </span>
            </span>
            <span className={styles.track}>
              <span className={styles.fill} style={{ width: `${barPercent(b.secs, full)}%` }} />
            </span>
            <span className={styles.dayTotal}>
              {loading ? "" : b.secs > 0 ? fmtHM(shownMinutes(b.secs)) : "—"}
            </span>
          </button>
        );
      })}
    </div>
  );
}
