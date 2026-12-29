import { useRef, useState, type PointerEvent } from "react";
import { useTranslation } from "react-i18next";
import { useCategories } from "../../state/categories";
import { NO_CATEGORY_COLOR, hm } from "./browse";
import { exactMinuteOf, tickMinutes } from "./strip";
import { nearestShot, nearestStretch, type Place, type Stretch } from "./stretches";
import styles from "./TimeBar.module.css";

/** A click this many pixels next to a stretch still hits it: five minutes are only a few pixels. */
const REACH_PX = 8;
/** Half the width of the dot of a search result. */
const DOT_PX = 6;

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

/** Where the pointer is on the bar, and what is there. */
interface Pointed {
  /** Pixels from the left end. */
  x: number;
  minute: number;
  stretch: Stretch | null;
  /** On the dot of the search result. */
  onHit: boolean;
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
  hit,
}: TimeBarProps & {
  /** For the dark background of the enlarged view. */
  dark?: boolean;
  /** The search result that was opened. It gets a dot, and a click on the dot goes back to it. */
  hit?: Place;
}) {
  const { t } = useTranslation();
  const { getCategory } = useCategories();
  const ref = useRef<HTMLDivElement>(null);
  const [dragging, setDragging] = useState(false);
  const [note, setNote] = useState<Pointed | null>(null);
  const pos = (minute: number) => ((minute - win[0]) / (win[1] - win[0])) * 100;
  const minuteOfPlace = ({ stretch, shot }: Place) =>
    shot ? exactMinuteOf(shot.capturedAt, day) : stretch.from;

  const read = (e: PointerEvent): Pointed => {
    const r = ref.current!.getBoundingClientRect();
    const x = Math.min(r.width, Math.max(0, e.clientX - r.left));
    const minutes = (win[1] - win[0]) / Math.max(1, r.width);
    const minute = win[0] + x * minutes;
    if (hit && Math.abs(minuteOfPlace(hit) - minute) <= DOT_PX * minutes) {
      return { x, minute, stretch: hit.stretch, onHit: true };
    }
    const near = nearestStretch(stretches, minute);
    const stretch = near && near.away <= REACH_PX * minutes ? near.stretch : null;
    return { x, minute, stretch, onHit: false };
  };
  const goTo = ({ minute, stretch, onHit }: Pointed) => {
    if (!stretch) return;
    const own = stretch.shots.filter((s) => s.appId === stretch.appId);
    const shot = hit && onHit ? hit.shot : nearestShot(own, day, minute);
    if (stretch !== place.stretch || shot !== place.shot) onPlace({ stretch, shot });
  };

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
        {hit ? (
          <div className={styles.hit} style={{ left: `${pos(minuteOfPlace(hit))}%` }} />
        ) : null}
        <div className={styles.now} style={{ left: `${pos(minuteOfPlace(place))}%` }} />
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
