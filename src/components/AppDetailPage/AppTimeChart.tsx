import { useState, type CSSProperties, type FocusEvent, type KeyboardEvent } from "react";
import { useTranslation } from "react-i18next";
import type { DetailBucket } from "../../api/hindsight";
import { formatAxisTick, useDurationFormatter } from "../../utils/duration";
import { dateKey, parseDateKey, type DateKey, type InsightScope } from "../../utils/insightWindows";
import { dateText, hourText, weekdayText } from "../InsightTiles/cardText";
import {
  barPercent,
  fullMinutes,
  isLowChart,
  isMonthTick,
  isTooSmall,
  shownMinutes,
} from "./chartScale";
import styles from "./AppTimeChart.module.css";

const HOUR_TICKS = [0, 6, 12, 18, 24];

/** 点中的窗口、网站或页面 */
export interface ChartPart {
  kind: "window" | "site" | "page";
  /** 它在每一格用了多久；没用过的格不在里面。null = 还没查到，不能当成 0 */
  secs: ReadonlyMap<string, number> | null;
}

/** 深色那一段：没点窗口时是整个应用。不超过应用的用时——两边是前后脚查的，可能差几秒 */
function deepSecs(part: ChartPart | null, b: DetailBucket): number {
  return part ? Math.min(part.secs?.get(b.key) ?? 0, b.secs) : b.secs;
}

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
  /** 点了一个窗口：它是深色，应用其余的时间是淡色，还是同一把尺子 */
  part: ChartPart | null;
}

/** 这个应用什么时候用的：日、月是竖着的柱子，周是一天一行。周、月里点一天就只看那天。 */
export function AppTimeChart(props: AppTimeChartProps) {
  return props.scope === "week" ? <WeekRows {...props} /> : <Columns {...props} />;
}

/** 停在某一格上时的读数：什么时候，窗口用了多久，应用用了多久 */
function useReadout(part: ChartPart | null) {
  const { t } = useTranslation();
  const fmtHM = useDurationFormatter();
  return (b: DetailBucket): [name: string, time: string][] => {
    const app = fmtHM(shownMinutes(b.secs));
    if (!part) return [["", app]];
    const mine: [string, string][] = part.secs
      ? [[t(`appDetail.chart.${part.kind}`), fmtHM(shownMinutes(deepSecs(part, b)))]]
      : [];
    return [...mine, [t("appDetail.chart.app"), app]];
  };
}

function Readout({
  when,
  times,
  className = "",
  style,
}: {
  when: string;
  times: [name: string, time: string][];
  className?: string;
  style?: CSSProperties;
}) {
  return (
    <span className={`${styles.readout} ${className}`} style={style} data-part="readout">
      <span className={styles.when}>{when}</span>
      {times.map(([name, time]) => (
        <span key={name}>
          {name} <b>{time}</b>
        </span>
      ))}
    </span>
  );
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
  part,
}: AppTimeChartProps) {
  const { t } = useTranslation();
  const timesOf = useReadout(part);
  // 鼠标和键盘各停在第几格。分开记：鼠标路过再移开，键盘还在原来那一格
  const [mouseAt, setMouseAt] = useState<number | null>(null);
  const [keyAt, setKeyAt] = useState<number | null>(null);
  const full = fullMinutes(scope, busiest);
  const byHour = scope === "today";
  const low =
    byHour &&
    isLowChart(
      buckets.map((b) => b.secs),
      full,
    );
  const today = dateKey(new Date());
  const whenOf = (key: string) => {
    if (!byHour) return `${dateText(t, key)} ${weekdayText(t, key)}`;
    const hour = parseInt(key, 10);
    return `${hourText(hour)} – ${hourText(hour + 1)}`;
  };
  const isFuture = (b: DetailBucket) => !byHour && b.key > today;
  const readoutOf = (b: DetailBucket) =>
    `${whenOf(b.key)} ${timesOf(b)
      .map((pair) => pair.join(" "))
      .join(", ")}`;

  const marked = buckets.findIndex((b) => b.key === String(markedHour));
  const shown = loading ? -1 : (mouseAt ?? keyAt ?? -1);
  const current = buckets[shown];

  // 小时柱点不了：整张图占一个 Tab 位，左右键一格一格看。从进来之前选中的那个小时开始，没有就从最后用的那一格
  const lastUsed = buckets.reduce((last, b, i) => (b.secs > 0 ? i : last), 0);
  const start = marked < 0 ? lastUsed : marked;
  const onKeyDown = (e: KeyboardEvent) => {
    const from = keyAt ?? start;
    const to = { ArrowLeft: from - 1, ArrowRight: from + 1, Home: 0, End: buckets.length - 1 }[
      e.key
    ];
    if (to === undefined) return;
    e.preventDefault();
    // 鼠标还停在图上时按了键，看键盘的
    setMouseAt(null);
    if (buckets[to]) setKeyAt(to);
  };
  // 用鼠标点出来的焦点不算停在这一格，不然移开以后读数还留着
  const keyFocus = (i: number) => ({
    onFocus: (e: FocusEvent<HTMLElement>) => {
      if (e.currentTarget.matches(":focus-visible")) setKeyAt(i);
    },
    onBlur: () => setKeyAt(null),
  });
  const browse = byHour && {
    role: "slider",
    tabIndex: 0,
    "aria-label": t("appDetail.chart.hours"),
    "aria-valuemin": 0,
    "aria-valuemax": buckets.length - 1,
    "aria-valuenow": keyAt ?? start,
    "aria-valuetext": buckets[keyAt ?? start] && readoutOf(buckets[keyAt ?? start]),
    onKeyDown,
    ...keyFocus(start),
  };

  // 读数跟着那一格走，靠边的往里对齐
  const x = ((shown + 0.5) / buckets.length) * 100;
  const align = x < 24 ? "start" : x > 76 ? "end" : undefined;

  return (
    <div
      className={styles.columns}
      data-part="chart"
      data-split={part !== null || undefined}
      style={{ "--bar": color } as CSSProperties}
    >
      <div className={styles.plot} {...browse}>
        {[full / 2, full].map((m) => (
          <div key={m} className={styles.grid} style={{ bottom: `${(m / full) * 100}%` }}>
            <span className={styles.yTick}>{formatAxisTick(m)}</span>
          </div>
        ))}
        <div className={styles.bars}>
          {buckets.map((b, i) => {
            const minutes = shownMinutes(b.secs);
            const mine = deepSecs(part, b);
            const height = barPercent(b.secs, full);
            const deep = barPercent(mine, full);
            // 短得看不见的，在底线下面画一道，说明这一格用过
            const trace = isTooSmall(mine > 0 ? mine : b.secs, full);
            const hover = {
              onMouseEnter: () => setMouseAt(i),
              onMouseLeave: () => setMouseAt(null),
            };
            const inner = (
              <>
                {part && (
                  <span
                    className={styles.rest}
                    style={{ bottom: `${deep}%`, height: `${height - deep}%` }}
                  />
                )}
                <span
                  className={styles.bar}
                  style={{ height: `${deep}%` }}
                  data-empty={mine === 0 || trace || undefined}
                />
                {trace && <span className={styles.trace} data-rest={mine === 0 || undefined} />}
                {low && minutes > 0 && !part && (
                  <span className={styles.value} style={{ bottom: `${height}%` }}>
                    {formatAxisTick(minutes)}
                  </span>
                )}
              </>
            );
            if (byHour) {
              return (
                <div
                  key={b.key}
                  className={styles.column}
                  data-marked={i === marked || undefined}
                  data-at={i === shown || undefined}
                  {...hover}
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
                disabled={isFuture(b)}
                aria-pressed={selectedKey === b.key}
                aria-label={readoutOf(b)}
                data-dimmed={
                  (part === null && selectedKey !== null && selectedKey !== b.key) || undefined
                }
                onClick={() => onSelectDay(b.key)}
                {...keyFocus(i)}
                {...hover}
              >
                {inner}
              </button>
            );
          })}
        </div>
      </div>
      <div className={byHour ? styles.hourAxis : styles.dayAxis} aria-hidden>
        {current && !isFuture(current) ? (
          <Readout
            when={whenOf(current.key)}
            times={timesOf(current)}
            className={styles[align ?? "middle"]}
            style={align ? undefined : { left: `${x}%` }}
          />
        ) : byHour ? (
          HOUR_TICKS.map((h) => (
            <span key={h} className={styles.hourTick} style={{ left: `${(h / 24) * 100}%` }}>
              {String(h).padStart(2, "0")}
            </span>
          ))
        ) : (
          buckets.map((b) => {
            const day = parseDateKey(b.key).getDate();
            return (
              <span key={b.key} className={styles.daySlot}>
                {isMonthTick(day, buckets.length) && <span className={styles.dayTick}>{day}</span>}
              </span>
            );
          })
        )}
      </div>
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
  part,
}: AppTimeChartProps) {
  const { t } = useTranslation();
  const fmtHM = useDurationFormatter();
  const timesOf = useReadout(part);
  const [at, setAt] = useState<string | null>(null);
  const full = fullMinutes("week", busiest);
  const today = dateKey(new Date());
  const shortDate = (key: DateKey) => {
    const date = parseDateKey(key);
    return t("week.shortDate", { month: date.getMonth() + 1, day: date.getDate() });
  };
  // 没点窗口时每行已经写着应用的用时，不用再读一遍
  const current = part && !loading ? buckets.find((b) => b.key === at) : undefined;

  return (
    <div
      className={styles.week}
      data-part="chart"
      data-split={part !== null || undefined}
      style={{ "--bar": color } as CSSProperties}
    >
      {/* 这一行一直占着位置：右边写下面那一列是谁的用时，左边是停在某天时的读数 */}
      <div className={styles.weekHead} aria-hidden>
        {current && (
          <Readout
            when={`${weekdayText(t, current.key)} ${shortDate(current.key)}`}
            times={timesOf(current)}
          />
        )}
        <span className={styles.weekOf}>{t(`appDetail.chart.${part?.kind ?? "app"}Time`)}</span>
      </div>
      {buckets.map((b) => {
        const mine = deepSecs(part, b);
        const deep = barPercent(mine, full);
        const used = b.secs > 0;
        const unknown = loading || (part !== null && part.secs === null);
        return (
          <button
            key={b.key}
            type="button"
            className={styles.day}
            disabled={b.key > today}
            aria-pressed={selectedKey === b.key}
            data-dimmed={
              (part === null && selectedKey !== null && selectedKey !== b.key) || undefined
            }
            data-zero={mine === 0 || undefined}
            onClick={() => onSelectDay(b.key)}
            onMouseEnter={() => setAt(b.key)}
            onMouseLeave={() => setAt(null)}
            onFocus={() => setAt(b.key)}
            onBlur={() => setAt(null)}
          >
            <span className={styles.dayLabel}>
              <span className={styles.dow}>{weekdayText(t, b.key)}</span>
              <span className={styles.date}>{shortDate(b.key)}</span>
            </span>
            <span className={styles.track}>
              <span className={styles.fill} style={{ width: `${deep}%` }} />
              {part && (
                <span
                  className={styles.restFill}
                  style={{ left: `${deep}%`, width: `${barPercent(b.secs, full) - deep}%` }}
                />
              )}
            </span>
            <span className={styles.dayTotal}>
              {/* 应用用过、这个窗口没用过，写 0；应用也没用过才写「—」 */}
              {unknown ? "" : used ? fmtHM(shownMinutes(mine)) : "—"}
            </span>
          </button>
        );
      })}
    </div>
  );
}
