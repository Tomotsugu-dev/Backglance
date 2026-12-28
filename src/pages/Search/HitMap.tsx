import { useTranslation } from "react-i18next";
import type { AppSegment, HitMark } from "../../api/hindsight";
import { useCategories } from "../../state/categories";
import { MAX_HIT_DAYS, dayOf, hitDots, hm, parseDay, type Picks } from "./browse";
import { boxesPath, keeps, minuteOf, stripWindow, tickMinutes } from "./strip";
import styles from "./HitMap.module.css";

/** Dots closer than this share of the row are drawn as one. */
const DOT_SHARE = 1 / 70;

interface HitMapProps {
  /** The hits of each day, the newest day first. */
  hits: Map<string, HitMark[]>;
  total: number;
  /** The color bars of the drawn days; empty while they load. */
  segments: AppSegment[];
  picks: Picks;
  /** How many days the search looks in; null for every day. */
  rangeDays: number | null;
  /** The hit shown in the list just now. */
  focused: number | null;
  onDay: (day: string) => void;
  onMark: (mark: HitMark) => void;
}

/**
 * Where the hits of a keyword search are: one row a day with the apps in use, and an orange dot
 * for each hit.
 */
export function HitMap({
  hits,
  total,
  segments,
  picks,
  rangeDays,
  focused,
  onDay,
  onMark,
}: HitMapProps) {
  const { t, i18n } = useTranslation();
  const { getCategory } = useCategories();

  const barOf = new Map<string, AppSegment[]>();
  for (const s of segments) {
    const day = dayOf(s.startedAt);
    const bar = barOf.get(day);
    if (bar) bar.push(s);
    else barOf.set(day, [s]);
  }

  const days = [...hits.keys()].slice(0, MAX_HIT_DAYS);
  const windows = days.map((day) => {
    const marks = hits.get(day) ?? [];
    // The newest hit is first
    const last = minuteOf(marks[0].startedAt, day);
    const first = minuteOf(marks[marks.length - 1].startedAt, day);
    return stripWindow(barOf.get(day) ?? [], day, [first, last + 1]);
  });
  // One time scale for every row, so the same hour lines up
  const win: [number, number] = [
    Math.min(...windows.map((w) => w[0])),
    Math.max(...windows.map((w) => w[1])),
  ];
  const span = win[1] - win[0];
  const pos = (m: number) => `${((m - win[0]) / span) * 100}%`;

  const dayFmt = new Intl.DateTimeFormat(i18n.language, {
    month: "numeric",
    day: "numeric",
    weekday: "short",
  });

  return (
    <section className={styles.card} aria-label={t("search.hitMap.title")}>
      <div className={styles.head}>
        <h2 className={styles.title}>
          {t("search.hitMap.title")}
          <span className={styles.summary}>
            {rangeDays !== null
              ? t("search.hitMap.summaryIn", { total: rangeDays, days: hits.size, count: total })
              : t("search.hitMap.summary", { days: hits.size, count: total })}
          </span>
        </h2>
        <span className={styles.legend}>
          <span className={styles.legendDot} aria-hidden />
          {t("search.hitMap.hit")}
        </span>
      </div>

      <div className={styles.rows}>
        {days.map((day) => {
          const marks = hits.get(day) ?? [];
          return (
            <div key={day} className={styles.row}>
              <button
                type="button"
                className={styles.dayBtn}
                onClick={() => onDay(day)}
                title={t("search.hitMap.onlyDay")}
              >
                {dayFmt.format(parseDay(day))}
              </button>
              <div className={styles.track}>
                <svg
                  className={styles.bar}
                  viewBox={`${win[0]} 0 ${span} 1`}
                  preserveAspectRatio="none"
                  aria-hidden
                >
                  {barPaths(barOf.get(day) ?? [], day, picks).map(({ categoryId, d }) => (
                    <path
                      key={categoryId ?? ""}
                      className={categoryId === null ? styles.dim : styles.seg}
                      style={
                        categoryId === null ? undefined : { fill: getCategory(categoryId)?.color }
                      }
                      d={d}
                    />
                  ))}
                </svg>
                {hitDots(marks, day, span * DOT_SHARE).map((dot) => {
                  const time = hm(dot.minute);
                  const on = dot.hits.some((h) => h.sessionId === focused);
                  const label =
                    dot.hits.length > 1
                      ? t("search.hitMap.dotsLabel", { time, count: dot.hits.length })
                      : t("search.hitMap.dotLabel", { time });
                  return (
                    <button
                      key={dot.hits[0].sessionId}
                      type="button"
                      className={`${styles.dot} ${on ? styles.dotFocused : ""}`}
                      style={{ left: pos(dot.minute) }}
                      title={label}
                      aria-label={label}
                      onClick={() => onMark(dot.hits[0])}
                    />
                  );
                })}
              </div>
              <span className={styles.count}>
                {t("search.hitMap.count", { count: marks.length })}
              </span>
            </div>
          );
        })}
      </div>

      <div className={styles.axisRow} aria-hidden>
        <span />
        <div className={styles.axis}>
          {tickMinutes(win).map((m) => (
            <span key={m} className={styles.axisLabel} style={{ left: pos(m) }}>
              {hm(m)}
            </span>
          ))}
        </div>
        <span />
      </div>

      <p className={styles.hint}>
        {hits.size > days.length
          ? t("search.hitMap.hintCut", { count: MAX_HIT_DAYS })
          : t("search.hitMap.hint")}
      </p>
    </section>
  );
}

/** One path for each category on the bar of `day`, and one (with a null id) for the segments that
 * do not match the filters. A day can have over a thousand segments, too many for one element each. */
function barPaths(
  segments: AppSegment[],
  day: string,
  picks: Picks,
): { categoryId: string | null; d: string }[] {
  const spans = new Map<string | null, [number, number][]>();
  for (const s of segments) {
    const id = keeps(s, picks) ? s.categoryId : null;
    const span: [number, number] = [minuteOf(s.startedAt, day), minuteOf(s.endedAt, day)];
    if (span[1] <= span[0]) continue;
    const list = spans.get(id);
    if (list) list.push(span);
    else spans.set(id, [span]);
  }
  return [...spans].map(([categoryId, list]) => ({ categoryId, d: boxesPath(list) }));
}
