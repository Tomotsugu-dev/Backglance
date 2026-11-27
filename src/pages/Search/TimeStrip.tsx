import { useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import type { DayStrip, HistoryFilter } from "../../api/hindsight";
import { AppIcon } from "../../components/AppIcon/AppIcon";
import { useCategories } from "../../state/categories";
import { displayAppName } from "../../utils/displayName";
import { useDurationFormatter } from "../../utils/duration";
import { hm, parseDay, stripCategories } from "./browse";
import { keeps, minuteOf, snapAt, stripWindow, tickMinutes } from "./strip";
import styles from "./TimeStrip.module.css";

/** A pointer that moves less than this many pixels clicks instead of dragging. */
const DRAG_PX = 4;
/** Segments get an app icon when they fill this share of the strip, and icons keep this far apart. */
const TILE_SHARE = 1 / 24;
const NO_CATEGORY_COLOR = "#a1a1aa";

interface TimeStripProps {
  /** null while it loads. */
  strip: DayStrip | null;
  filter: HistoryFilter;
  onClock: (clock: [number, number] | null) => void;
}

/**
 * One day as a bar: the apps in use, colored by category, and a tick for each screenshot.
 * Dragging across it picks a clock range. A click clears it.
 */
export function TimeStrip({ strip, filter, onClock }: TimeStripProps) {
  const { t, i18n } = useTranslation();
  const { categories, getCategory } = useCategories();
  const fmtMin = useDurationFormatter();
  const barRef = useRef<HTMLDivElement>(null);
  const dragRef = useRef<{ x: number; minute: number } | null>(null);
  /** The range under the pointer while dragging. */
  const [drag, setDrag] = useState<[number, number] | null>(null);

  if (!strip) return <section className={`${styles.card} ${styles.loading}`} aria-busy />;

  const win = stripWindow(strip, filter.clock);
  const span = win[1] - win[0];
  const pos = (m: number) => `${((m - win[0]) / span) * 100}%`;
  const colorOf = (id: string) => getCategory(id)?.color ?? NO_CATEGORY_COLOR;

  const segs = strip.segments.map((s) => ({
    seg: s,
    from: minuteOf(s.start, strip.date),
    to: minuteOf(s.end, strip.date),
    kept: keeps(s, filter),
  }));
  const recorded = segs.reduce((n, s) => n + s.to - s.from, 0);
  const shots = segs.reduce((n, s) => n + s.seg.shotTimes.length, 0);

  // Icons only on long segments, and never on top of each other
  const tileGap = span * TILE_SHARE;
  let lastTile = -Infinity;
  const tiles = segs.filter((s) => {
    const center = (s.from + s.to) / 2;
    if (s.to - s.from < tileGap || center - lastTile < tileGap) return false;
    lastTile = center;
    return true;
  });

  // One path per shade; a tick per minute is as fine as the strip can show
  const ticks = { kept: new Set<number>(), dim: new Set<number>() };
  for (const s of segs) {
    for (const ts of s.seg.shotTimes) {
      (s.kept ? ticks.kept : ticks.dim).add(minuteOf(ts, strip.date));
    }
  }
  const path = (set: Set<number>) => [...set].map((m) => `M${m} 0V1`).join("");

  const minuteAtX = (x: number): number => {
    const r = barRef.current?.getBoundingClientRect();
    return snapAt(r && r.width > 0 ? (x - r.left) / r.width : 0, win);
  };
  const selection = drag ?? filter.clock;

  const dateLabel = new Intl.DateTimeFormat(i18n.language, {
    month: "long",
    day: "numeric",
    weekday: "short",
  }).format(parseDay(strip.date));
  const legend = stripCategories(
    [strip],
    categories.map((c) => c.id),
  );

  return (
    <section className={styles.card} aria-label={t("search.strip.label")}>
      <div className={styles.head}>
        <h2 className={styles.title}>
          {dateLabel}
          {segs.length > 0 ? (
            <span className={styles.summary}>
              {t("search.strip.summary", { duration: fmtMin(recorded), count: shots })}
            </span>
          ) : null}
        </h2>
        <div className={styles.legend}>
          {legend.map((id) => (
            <span key={id} className={styles.legendItem}>
              <span className={styles.swatch} style={{ background: colorOf(id) }} aria-hidden />
              {getCategory(id)?.name ?? id}
            </span>
          ))}
        </div>
      </div>

      <div
        ref={barRef}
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
            if (filter.clock) onClock(null);
            return;
          }
          const m = minuteAtX(e.clientX);
          if (m !== start.minute) onClock([Math.min(start.minute, m), Math.max(start.minute, m)]);
        }}
        onPointerCancel={() => {
          dragRef.current = null;
          setDrag(null);
        }}
      >
        {segs.length === 0 ? (
          <span className={styles.nothing}>{t("search.browse.noRecords")}</span>
        ) : null}
        {segs.map(({ seg, from, to, kept }) => (
          <div
            key={`${seg.start}|${seg.groupId}`}
            className={`${styles.seg} ${kept ? "" : styles.dim}`}
            style={{
              left: pos(from),
              width: pos(win[0] + to - from),
              background: colorOf(seg.categoryId),
            }}
            title={`${displayAppName(seg.displayName)} · ${hm(from)} – ${hm(to)}`}
          />
        ))}
        {tiles.map(({ seg, from, to, kept }) => (
          <span
            key={`${seg.start}|${seg.groupId}`}
            className={`${styles.tile} ${kept ? "" : styles.dim}`}
            style={{ left: pos((from + to) / 2) }}
            aria-hidden
          >
            <AppIcon
              processName={seg.iconProcess}
              fallbackColor={colorOf(seg.categoryId)}
              size={16}
            />
          </span>
        ))}
        <svg
          className={styles.ticks}
          viewBox={`${win[0]} 0 ${span} 1`}
          preserveAspectRatio="none"
          aria-hidden
        >
          <path className={styles.tickDim} d={path(ticks.dim)} />
          <path className={styles.tickKept} d={path(ticks.kept)} />
        </svg>
        {selection ? (
          <div
            className={`${styles.selection} ${drag ? styles.selecting : ""}`}
            style={{ left: pos(selection[0]), width: pos(win[0] + selection[1] - selection[0]) }}
          >
            <span className={styles.selectionLabel}>
              {hm(selection[0])} – {hm(selection[1])}
            </span>
          </div>
        ) : null}
      </div>

      <div className={styles.axis} aria-hidden>
        {tickMinutes(win).map((m) => (
          <span key={m} className={styles.axisLabel} style={{ left: pos(m) }}>
            {hm(m)}
          </span>
        ))}
      </div>

      <p className={styles.hint}>{t("search.strip.hint")}</p>
    </section>
  );
}
