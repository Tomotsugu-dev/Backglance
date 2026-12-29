import { useRef, useState, type PointerEvent } from "react";
import { useTranslation } from "react-i18next";
import { useCategories } from "../../state/categories";
import { NO_CATEGORY_COLOR, hm } from "./browse";
import { exactMinuteOf, tickMinutes } from "./strip";
import { nearestShot, nearestStretch, type Place, type Stretch } from "./stretches";
import styles from "./TimeBar.module.css";

/** A click this many pixels next to a stretch still hits it: five minutes are only a few pixels. */
const REACH_PX = 8;

/** The day and what the page shows of it. The page and the enlarged view use the same bar. */
export interface TimeBarProps {
  /** "YYYY-MM-DD". */
  day: string;
  /** The minutes that the bar spans. */
  win: [number, number];
  stretches: Stretch[];
  place: Place;
  /** The name of the app that the filter shows alone. */
  onlyApp: string | null;
  onPlace: (place: Place) => void;
}

/** The day from left to right. A click or a drag goes to that time. */
export function TimeBar({
  day,
  win,
  stretches,
  place,
  onlyApp,
  onPlace,
  dark,
}: TimeBarProps & {
  /** For the dark background of the enlarged view. */
  dark?: boolean;
}) {
  const { t } = useTranslation();
  const { getCategory } = useCategories();
  const ref = useRef<HTMLDivElement>(null);
  const [dragging, setDragging] = useState(false);
  /** Where the pointer is, in pixels from the left end, and what is there. */
  const [note, setNote] = useState<{ x: number; minute: number; stretch: Stretch | null } | null>(
    null,
  );
  const pos = (minute: number) => ((minute - win[0]) / (win[1] - win[0])) * 100;

  const read = (e: PointerEvent) => {
    const r = ref.current!.getBoundingClientRect();
    const x = Math.min(r.width, Math.max(0, e.clientX - r.left));
    const minutes = (win[1] - win[0]) / Math.max(1, r.width);
    const minute = win[0] + x * minutes;
    const near = nearestStretch(stretches, minute);
    return { x, minute, stretch: near && near.away <= REACH_PX * minutes ? near.stretch : null };
  };
  const goTo = ({ minute, stretch }: { minute: number; stretch: Stretch | null }) => {
    if (!stretch) return;
    const own = stretch.shots.filter((s) => s.appId === stretch.appId);
    const shot = nearestShot(own, day, minute);
    if (stretch !== place.stretch || shot !== place.shot) onPlace({ stretch, shot });
  };

  const now = place.shot ? exactMinuteOf(place.shot.capturedAt, day) : place.stretch.from;
  return (
    <div className={dark ? styles.dark : undefined}>
      <div
        ref={ref}
        className={`${styles.bar} ${note && !note.stretch ? styles.nothing : ""}`}
        role="presentation"
        onPointerDown={(e) => {
          if (e.button !== 0) return;
          e.currentTarget.setPointerCapture(e.pointerId);
          setDragging(true);
          goTo(read(e));
        }}
        onPointerMove={(e) => {
          const at = read(e);
          setNote(at);
          if (dragging) goTo(at);
        }}
        onPointerUp={() => setDragging(false)}
        onPointerCancel={() => setDragging(false)}
        onPointerLeave={() => setNote(null)}
      >
        <div className={styles.track}>
          {stretches.map((s) => (
            <i
              key={s.key}
              style={{
                left: `${pos(s.from)}%`,
                width: `${pos(s.to) - pos(s.from)}%`,
                background: getCategory(s.categoryId)?.color ?? NO_CATEGORY_COLOR,
              }}
            />
          ))}
        </div>
        <div
          className={styles.here}
          style={{
            left: `${pos(place.stretch.from)}%`,
            width: `${pos(place.stretch.to) - pos(place.stretch.from)}%`,
            background: getCategory(place.stretch.categoryId)?.color ?? NO_CATEGORY_COLOR,
          }}
        />
        <div className={styles.now} style={{ left: `${pos(now)}%` }} />
        {note ? (
          <p
            className={styles.note}
            style={{ left: `clamp(70px, ${note.x}px, 100% - 70px)` }}
            aria-hidden
          >
            {hm(Math.floor(note.minute))}
            <span>
              {note.stretch?.appName ??
                (onlyApp
                  ? t("search.browse.notThen", { app: onlyApp })
                  : t("search.browse.nothingThen"))}
            </span>
          </p>
        ) : null}
      </div>
      <div className={styles.axis} aria-hidden>
        {tickMinutes(win).map((m) => (
          <span
            key={m}
            className={pos(m) < 2 ? styles.first : pos(m) > 98 ? styles.last : undefined}
            style={{ left: `${pos(m)}%` }}
          >
            {hm(m)}
          </span>
        ))}
      </div>
    </div>
  );
}
