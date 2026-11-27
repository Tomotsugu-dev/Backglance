import { useTranslation } from "react-i18next";
import type { DayStrip, HistoryFilter, HitMark } from "../../api/hindsight";
import { useCategories } from "../../state/categories";
import { MAX_HIT_DAYS, dayOf, hitDays, hm, parseDay } from "./browse";
import { keeps, minuteOf, stripWindow, tickMinutes } from "./strip";
import styles from "./HitMap.module.css";

interface HitMapProps {
  /** Every hit, newest first. */
  marks: HitMark[];
  /** The strips of the drawn days; null while they load. */
  strips: DayStrip[] | null;
  filter: HistoryFilter;
  /** How many days the search looks in; null for every day. */
  rangeDays: number | null;
  /** The hit shown in the list just now. */
  focused: number | null;
  onDay: (day: string) => void;
  onMark: (sessionId: number) => void;
}

/**
 * Where the hits of a keyword search are: one row a day with the apps in use, and an orange dot
 * for each hit.
 */
export function HitMap({ marks, strips, filter, rangeDays, focused, onDay, onMark }: HitMapProps) {
  const { t, i18n } = useTranslation();
  const { getCategory } = useCategories();
  const allDays = new Set(marks.map((m) => dayOf(m.startedTs))).size;
  const days = hitDays(marks);

  const rows = days.map((day) => {
    const dayMarks = marks.filter((m) => dayOf(m.startedTs) === day);
    const minutes = dayMarks.map((m) => minuteOf(m.startedTs, day));
    const strip = strips?.find((s) => s.date === day) ?? { date: day, segments: [] };
    const clock: [number, number] = [Math.min(...minutes), Math.max(...minutes) + 1];
    return { day, dayMarks, strip, window: stripWindow(strip, clock) };
  });
  // One time scale for every row, so the same hour lines up
  const win: [number, number] = [
    Math.min(...rows.map((r) => r.window[0])),
    Math.max(...rows.map((r) => r.window[1])),
  ];
  const span = win[1] - win[0];
  const pos = (m: number) => `${((Math.min(win[1], Math.max(win[0], m)) - win[0]) / span) * 100}%`;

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
              ? t("search.hitMap.summaryIn", {
                  total: rangeDays,
                  days: allDays,
                  count: marks.length,
                })
              : t("search.hitMap.summary", { days: allDays, count: marks.length })}
          </span>
        </h2>
        <span className={styles.legend}>
          <span className={styles.legendDot} aria-hidden />
          {t("search.hitMap.hit")}
        </span>
      </div>

      <div className={styles.rows}>
        {rows.map(({ day, dayMarks, strip }) => (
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
              {strip.segments.map((seg) => {
                const from = minuteOf(seg.start, day);
                const to = minuteOf(seg.end, day);
                const kept = keeps(seg, filter);
                return (
                  <div
                    key={`${seg.start}|${seg.groupId}`}
                    className={`${styles.seg} ${kept ? "" : styles.dim}`}
                    style={{
                      left: pos(from),
                      width: pos(win[0] + to - from),
                      background: kept ? getCategory(seg.categoryId)?.color : undefined,
                    }}
                  />
                );
              })}
              {dayMarks.map((m) => {
                const time = hm(minuteOf(m.startedTs, day));
                return (
                  <button
                    key={m.sessionId}
                    type="button"
                    className={`${styles.dot} ${focused === m.sessionId ? styles.dotFocused : ""}`}
                    style={{ left: pos(minuteOf(m.startedTs, day)) }}
                    title={time}
                    aria-label={t("search.hitMap.dotLabel", { time })}
                    onClick={() => onMark(m.sessionId)}
                  />
                );
              })}
            </div>
            <span className={styles.count}>
              {t("search.hitMap.count", { count: dayMarks.length })}
            </span>
          </div>
        ))}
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
        {allDays > days.length
          ? t("search.hitMap.hintCut", { count: MAX_HIT_DAYS })
          : t("search.hitMap.hint")}
      </p>
    </section>
  );
}
