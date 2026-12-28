import type { HTMLAttributes, ReactNode, Ref } from "react";
import type { AppSegment, Screenshot } from "../../api/hindsight";
import { AppIcon } from "../../components/AppIcon/AppIcon";
import { useCategories } from "../../state/categories";
import { displayAppName } from "../../utils/displayName";
import { hm, type Picks } from "./browse";
import { keeps, minuteOf, tickMinutes } from "./strip";
import styles from "./DayBar.module.css";

/** Segments get an app icon when they fill this share of the bar, and icons keep this far apart. */
const TILE_SHARE = 1 / 24;
const NO_CATEGORY_COLOR = "#a1a1aa";

interface DayBarProps extends HTMLAttributes<HTMLDivElement> {
  /** "YYYY-MM-DD". */
  day: string;
  segments: AppSegment[];
  /** Each one gets a tick under the bar. */
  shots: Screenshot[];
  /** The minutes that the bar spans. */
  win: [number, number];
  /** Segments and ticks that do not match are dimmed. */
  picks: Pick<Picks, "apps" | "categories">;
  /** Whether long segments show the icon of their app above the bar. */
  icons?: boolean;
  /** For the dark background of the viewer. */
  dark?: boolean;
  barRef?: Ref<HTMLDivElement>;
  /** Drawn over the bar. */
  children?: ReactNode;
}

/** One day as a bar: the apps in use, colored by category, a tick for each screenshot, and the
 * hours. */
export function DayBar({
  day,
  segments,
  shots,
  win,
  picks,
  icons,
  dark,
  barRef,
  children,
  className,
  ...rest
}: DayBarProps) {
  const { getCategory } = useCategories();
  const span = win[1] - win[0];
  const pos = (m: number) => `${((m - win[0]) / span) * 100}%`;
  const colorOf = (id: string) => getCategory(id)?.color ?? NO_CATEGORY_COLOR;

  // A segment shorter than a minute is thinner than a pixel, so it is not drawn
  const segs = segments
    .map((seg) => ({
      seg,
      from: minuteOf(seg.startedAt, day),
      to: minuteOf(seg.endedAt, day),
      kept: keeps(seg, picks),
    }))
    .filter((s) => s.to > s.from);

  // Icons only on long segments, and never on top of each other
  const tileGap = span * TILE_SHARE;
  let lastTile = -Infinity;
  const tiles = icons
    ? segs.filter((s) => {
        const center = (s.from + s.to) / 2;
        if (s.to - s.from < tileGap || center - lastTile < tileGap) return false;
        lastTile = center;
        return true;
      })
    : [];

  // One path per shade; a tick per minute is as fine as the bar can show
  const ticks = { kept: new Set<number>(), dim: new Set<number>() };
  for (const s of shots) {
    (keeps(s, picks) ? ticks.kept : ticks.dim).add(minuteOf(s.capturedAt, day));
  }
  const path = (set: Set<number>) => [...set].map((m) => `M${m} 0V1`).join("");

  return (
    <div className={dark ? styles.dark : undefined}>
      <div
        ref={barRef}
        className={`${styles.bar} ${icons ? styles.withIcons : ""} ${className ?? ""}`}
        {...rest}
      >
        {segs.map(({ seg, from, to, kept }) => (
          <div
            key={`${seg.startedAt}|${seg.appId}`}
            className={`${styles.seg} ${kept ? "" : styles.dim}`}
            style={{
              left: pos(from),
              width: pos(win[0] + to - from),
              background: colorOf(seg.categoryId),
            }}
            title={`${displayAppName(seg.appName)} · ${hm(from)} – ${hm(to)}`}
          />
        ))}
        {tiles.map(({ seg, from, to, kept }) => (
          <span
            key={`${seg.startedAt}|${seg.appId}`}
            className={`${styles.tile} ${kept ? "" : styles.dim}`}
            style={{ left: pos((from + to) / 2) }}
            aria-hidden
          >
            <AppIcon
              processName={seg.appProcess}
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
        {children}
      </div>

      <div className={styles.axis} aria-hidden>
        {tickMinutes(win).map((m) => (
          <span key={m} className={styles.axisLabel} style={{ left: pos(m) }}>
            {hm(m)}
          </span>
        ))}
      </div>
    </div>
  );
}
