import { useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import type { AppSegment, HourRange, Screenshot } from "../../api/hindsight";
import { useCategories } from "../../state/categories";
import { useDurationFormatter } from "../../utils/duration";
import { hm, hoursOf, minutesOf, parseDay, segmentCategories, type Picks } from "./browse";
import { DayBar } from "./DayBar";
import { minuteOf, snapAt, stripWindow } from "./strip";
import styles from "./TimeStrip.module.css";

/** A pointer that moves less than this many pixels clicks instead of dragging. */
const DRAG_PX = 4;
const NO_CATEGORY_COLOR = "#a1a1aa";

interface TimeStripProps {
  /** "YYYY-MM-DD". */
  day: string;
  /** null while they load. */
  segments: AppSegment[] | null;
  /** All the screenshots of the day, also the ones that the filters leave out. */
  shots: Screenshot[];
  picks: Picks;
  onHours: (hours: HourRange | null) => void;
}

/**
 * The color bar of one day, with a title and a legend. Dragging across it picks some hours. A
 * click clears them.
 */
export function TimeStrip({ day, segments, shots, picks, onHours }: TimeStripProps) {
  const { t, i18n } = useTranslation();
  const { categories, getCategory } = useCategories();
  const fmtMin = useDurationFormatter();
  const barRef = useRef<HTMLDivElement>(null);
  const dragRef = useRef<{ x: number; minute: number } | null>(null);
  /** The minutes under the pointer while dragging. */
  const [drag, setDrag] = useState<[number, number] | null>(null);

  if (!segments) return <section className={`${styles.card} ${styles.loading}`} aria-busy />;

  const picked = picks.hours ? minutesOf(picks.hours) : null;
  const win = stripWindow(segments, day, picked);
  const pos = (m: number) => `${((m - win[0]) / (win[1] - win[0])) * 100}%`;
  const recorded = segments.reduce(
    (n, s) => n + minuteOf(s.endedAt, day) - minuteOf(s.startedAt, day),
    0,
  );

  const minuteAtX = (x: number): number => {
    const r = barRef.current?.getBoundingClientRect();
    return snapAt(r && r.width > 0 ? (x - r.left) / r.width : 0, win);
  };
  const selection = drag ?? picked;

  const dateLabel = new Intl.DateTimeFormat(i18n.language, {
    month: "long",
    day: "numeric",
    weekday: "short",
  }).format(parseDay(day));
  const legend = segmentCategories(
    segments,
    categories.map((c) => c.id),
  );

  return (
    <section className={styles.card} aria-label={t("search.strip.label")}>
      <div className={styles.head}>
        <h2 className={styles.title}>
          {dateLabel}
          {segments.length > 0 ? (
            <span className={styles.summary}>
              {t("search.strip.summary", { duration: fmtMin(recorded), count: shots.length })}
            </span>
          ) : null}
        </h2>
        <div className={styles.legend}>
          {legend.map((id) => (
            <span key={id} className={styles.legendItem}>
              <span
                className={styles.swatch}
                style={{ background: getCategory(id)?.color ?? NO_CATEGORY_COLOR }}
                aria-hidden
              />
              {getCategory(id)?.name ?? id}
            </span>
          ))}
        </div>
      </div>

      <DayBar
        day={day}
        segments={segments}
        shots={shots}
        win={win}
        picks={picks}
        icons
        barRef={barRef}
        className={styles.bar}
        role="presentation"
        onPointerDown={(e) => {
          if (e.button !== 0) return;
          e.currentTarget.setPointerCapture(e.pointerId);
          dragRef.current = { x: e.clientX, minute: minuteAtX(e.clientX) };
        }}
        onPointerMove={(e) => {
          const start = dragRef.current;
          if (!start || Math.abs(e.clientX - start.x) < DRAG_PX) return;
          const m = minuteAtX(e.clientX);
          setDrag([Math.min(start.minute, m), Math.max(start.minute, m)]);
        }}
        onPointerUp={(e) => {
          const start = dragRef.current;
          dragRef.current = null;
          setDrag(null);
          if (!start) return;
          if (Math.abs(e.clientX - start.x) < DRAG_PX) {
            if (picks.hours) onHours(null);
            return;
          }
          const m = minuteAtX(e.clientX);
          if (m === start.minute) return;
          onHours(hoursOf([Math.min(start.minute, m), Math.max(start.minute, m)]));
        }}
        onPointerCancel={() => {
          dragRef.current = null;
          setDrag(null);
        }}
      >
        {segments.length === 0 ? (
          <span className={styles.nothing}>{t("search.browse.noRecords")}</span>
        ) : null}
        {selection ? (
          <>
            <div className={styles.veil} style={{ left: 0, width: pos(selection[0]) }} />
            <div className={styles.veil} style={{ left: pos(selection[1]), right: 0 }} />
            <div
              className={`${styles.selection} ${drag ? styles.selecting : ""}`}
              style={{ left: pos(selection[0]), width: pos(win[0] + selection[1] - selection[0]) }}
            >
              {drag ? (
                <span className={styles.selectionLabel}>
                  {hm(drag[0])} – {hm(drag[1])}
                </span>
              ) : null}
            </div>
          </>
        ) : null}
      </DayBar>

      <p className={styles.hint}>
        {t(picks.hours ? "search.strip.hintPicked" : "search.strip.hint")}
      </p>
    </section>
  );
}
