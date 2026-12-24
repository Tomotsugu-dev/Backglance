import type { CSSProperties } from "react";
import { useTranslation } from "react-i18next";
import type { DetailBucket } from "../../api/hindsight";
import { formatAxisTick, useDurationFormatter } from "../../utils/duration";
import { dateKey, parseDateKey, type DateKey, type InsightScope } from "../../utils/insightWindows";
import { dateText, hourText, weekdayText } from "../InsightTiles/cardText";
import { barPercent, fullMinutes, isLowChart, isMonthTick } from "./chartScale";
import styles from "./AppTimeChart.module.css";

const HOUR_TICKS = [0, 6, 12, 18, 24];

interface AppTimeChartProps {
  scope: InsightScope;
  /** 日统计每小时一格，周、月统计每天一格；还没查到时是空的 */
  buckets: DetailBucket[];
  color: string;
  /** 这段时间里所有应用合计最多的一天有多少分钟 */
  busiestDay: number;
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
  color,
  busiestDay,
  selectedKey,
  onSelectDay,
}: AppTimeChartProps) {
  const { t } = useTranslation();
  const fmtHM = useDurationFormatter();
  const full = fullMinutes(scope, busiestDay);
  const byHour = scope === "today";
  const low =
    byHour &&
    isLowChart(
      buckets.map((b) => b.secs),
      full,
    );
  const today = dateKey(new Date());

  return (
    <div className={styles.columns} data-part="chart" style={{ "--bar": color } as CSSProperties}>
      <div className={styles.plot}>
        {[full / 2, full].map((m) => (
          <div key={m} className={styles.grid} style={{ bottom: `${(m / full) * 100}%` }}>
            <span className={styles.yTick}>{formatAxisTick(m)}</span>
          </div>
        ))}
        <div className={styles.bars}>
          {buckets.map((b, i) => {
            const minutes = b.secs > 0 ? Math.max(1, Math.round(b.secs / 60)) : 0;
            const height = barPercent(b.secs, full);
            const when = byHour
              ? hourText(parseInt(b.key, 10))
              : `${dateText(t, b.key)} ${weekdayText(t, b.key)}`;
            const inner = (
              <>
                <span
                  className={styles.bar}
                  style={{ height: `${height}%` }}
                  data-empty={minutes === 0 || undefined}
                />
                {low && minutes > 0 && (
                  <span className={styles.value} style={{ bottom: `${height}%` }}>
                    {t("common.duration.tickMinutes", { count: minutes })}
                  </span>
                )}
                {minutes > 0 && (
                  <span
                    className={styles.tip}
                    style={{ bottom: `${height}%` }}
                    // 靠边的几格，提示往里对齐，免得被卡片切掉
                    data-align={i < 4 ? "start" : i >= buckets.length - 4 ? "end" : undefined}
                  >
                    {when} · {fmtHM(minutes)}
                  </span>
                )}
              </>
            );
            if (byHour) {
              return (
                <div key={b.key} className={styles.column}>
                  {inner}
                </div>
              );
            }
            return (
              <button
                key={b.key}
                type="button"
                className={styles.column}
                disabled={b.key > today}
                aria-pressed={selectedKey === b.key}
                aria-label={`${when} ${fmtHM(minutes)}`}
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

function WeekRows({ buckets, color, busiestDay, selectedKey, onSelectDay }: AppTimeChartProps) {
  const { t } = useTranslation();
  const fmtHM = useDurationFormatter();
  const full = fullMinutes("week", busiestDay);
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
              {b.secs > 0 ? fmtHM(Math.max(1, Math.round(b.secs / 60))) : "—"}
            </span>
          </button>
        );
      })}
    </div>
  );
}
