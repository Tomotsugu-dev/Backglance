import { useEffect, useLayoutEffect, useRef, useState, type ReactNode } from "react";
import { useTranslation } from "react-i18next";
import { ChevronLeft, ChevronRight } from "lucide-react";
import type { Screenshot } from "../../api/hindsight";
import { AppIcon } from "../../components/AppIcon/AppIcon";
import { useCategories } from "../../state/categories";
import { useDurationFormatter } from "../../utils/duration";
import { scrollParent } from "../../utils/scrollParent";
import { displayAppName } from "../../utils/displayName";
import { NO_CATEGORY_COLOR, clockOf, hm, secondsOf } from "./browse";
import { ShotImage } from "./ShotImage";
import { exactMinuteOf } from "./strip";
import {
  nearestShot,
  nearestStretch,
  stepLine,
  stepShot,
  titleOf,
  type Place,
  type Stretch,
} from "./stretches";
import { TimeBar } from "./TimeBar";
import { DayViewer } from "./Viewer";
import styles from "./DayCard.module.css";

/** A pause of this many minutes is written into the list. */
const GAP_MIN = 30;
/** Room kept between a row and the edges of what is visible, in pixels. */
const ROOM = 6;

/** A moment of a day. The filter can hide it, and then the closest one is shown. */
interface Moment {
  day: string;
  minute: number;
  shot: Screenshot | null;
}

function placeOf(stretches: Stretch[], moment: Moment | null, day: string): Place | null {
  if (!moment) {
    const stretch = stretches.find((s) => s.first) ?? stretches[0];
    return stretch ? { stretch, shot: stretch.first } : null;
  }
  const { minute, shot } = moment;
  const held = stretches.find((s) => (shot ? s.shots.includes(shot) : s.from === minute));
  if (held) return { stretch: held, shot };
  const near = nearestStretch(stretches, minute)?.stretch;
  return near ? { stretch: near, shot: nearestShot(near.shots, day, minute) } : null;
}

interface DayCardProps {
  /** "YYYY-MM-DD". */
  day: string;
  /** The minutes that the bar at the top spans. */
  win: [number, number];
  /** The day as far as it matches the app filter. */
  stretches: Stretch[];
  /** The name of the app that the filter shows alone. */
  onlyApp: string | null;
  /** The RFC 3339 time to open the day at. null is its start. */
  start: string | null;
  /** The date, the app filter and the device. */
  tools: ReactNode;
  /** Said where the picture would be when the whole day has no screenshots. */
  noShots: ReactNode;
  /** Shown when there are no stretches. */
  children: ReactNode;
}

/**
 * One day: what was done in each app from morning to night on the left, and the screenshot of the
 * picked moment on the right.
 */
export function DayCard({
  day,
  win,
  stretches,
  onlyApp,
  start,
  tools,
  noShots,
  children,
}: DayCardProps) {
  const { t } = useTranslation();
  const cardRef = useRef<HTMLElement>(null);
  const headRef = useRef<HTMLElement>(null);
  const [headHeight, setHeadHeight] = useState(0);
  const [enlarged, setEnlarged] = useState(false);
  const [picked, setPicked] = useState<Moment | null>(null);
  const moment =
    picked?.day === day
      ? picked
      : start !== null
        ? { day, minute: exactMinuteOf(start, day), shot: null }
        : null;
  const place = placeOf(stretches, moment, day);

  /** How the page scrolls after the next render. `top` is where the row was before it. */
  const move = useRef<{ jump: boolean; top: number | undefined } | null>(null);
  const rowOf = (stretch: Stretch) =>
    cardRef.current?.querySelector<HTMLElement>(`[data-key="${CSS.escape(stretch.key)}"]`);

  const go = (next: Place | null, jump = false) => {
    if (!next) return;
    const { stretch, shot } = next;
    move.current = { jump, top: jump ? undefined : rowOf(stretch)?.getBoundingClientRect().top };
    setPicked({ day, minute: shot ? exactMinuteOf(shot.capturedAt, day) : stretch.from, shot });
  };

  useLayoutEffect(() => {
    const head = headRef.current;
    if (!head) return;
    const measure = () => setHeadHeight(head.offsetHeight);
    measure();
    const observer = new ResizeObserver(measure);
    observer.observe(head);
    return () => observer.disconnect();
  }, []);

  /** The day and the filter that were on the page at the last render. */
  const shown = useRef<{ day: string; onlyApp: string | null } | null>(null);
  useLayoutEffect(() => {
    if (!place) return;
    const before = shown.current;
    shown.current = { day, onlyApp };
    const card = cardRef.current;
    const head = headRef.current;
    const scroller = scrollParent(card);
    const row = rowOf(place.stretch);
    if (!card || !head || !scroller || !row) return;
    const top = () => head.getBoundingClientRect().bottom + ROOM;
    const bottom = scroller.getBoundingClientRect().bottom - 2 * ROOM;

    if (before && before.day !== day && !moment) {
      // Another day begins at its start
      const list = row.closest("ol")!.getBoundingClientRect();
      scroller.scrollTop += Math.min(0, list.top - head.getBoundingClientRect().bottom);
      return;
    }
    const filtered = before !== null && before.onlyApp !== onlyApp;
    const planned = move.current;
    move.current = null;
    if (!planned && !filtered && (before || !start)) return;
    // The row stays under the pointer when a longer row above it closes
    if (planned?.top !== undefined) {
      scroller.scrollTop += row.getBoundingClientRect().top - planned.top;
    }
    const box = row.getBoundingClientRect();
    if (box.top < top()) scroller.scrollTop += box.top - top();
    else if (box.bottom > bottom) {
      const jump = planned?.jump ?? true;
      scroller.scrollTop += jump ? box.top - top() : Math.min(box.top - top(), box.bottom - bottom);
    }
    const line = row.querySelector('[aria-current="true"]')?.getBoundingClientRect();
    if (line && line.bottom > bottom) scroller.scrollTop += line.bottom - bottom;
    else if (line && line.top < top()) scroller.scrollTop += line.top - top();
    const focused = document.activeElement;
    if (focused?.closest("[data-key]") && !row.contains(focused)) {
      row.querySelector("button")?.focus({ preventScroll: true });
    }
  });

  const onKeyDown = useRef<(e: KeyboardEvent) => void>(() => {});
  useEffect(() => {
    onKeyDown.current = (e) => {
      if (!place || e.defaultPrevented || e.isComposing) return;
      if (e.altKey || e.ctrlKey || e.metaKey || e.shiftKey) return;
      const at = e.target;
      if (!(at instanceof HTMLElement)) return;
      // The empty search box has nothing to do with these keys
      const idle = at === document.body || (at instanceof HTMLInputElement && at.value === "");
      if (!enlarged) {
        if (!idle && !cardRef.current?.contains(at)) return;
        if (document.querySelector('[role="menu"], [role="listbox"], [role="dialog"]')) return;
      }
      if (e.key === "ArrowLeft") go(stepShot(stretches, place, -1));
      else if (e.key === "ArrowRight") go(stepShot(stretches, place, 1));
      else if (enlarged) return;
      else if (e.key === "ArrowUp") go(stepLine(stretches, place, -1));
      else if (e.key === "ArrowDown") go(stepLine(stretches, place, 1));
      else if (e.key === "Enter" && place.shot && !e.repeat && !at.closest("[data-own-enter]")) {
        setEnlarged(true);
      } else return;
      e.preventDefault();
    };
  });
  useEffect(() => {
    const listen = (e: KeyboardEvent) => onKeyDown.current(e);
    document.addEventListener("keydown", listen);
    return () => document.removeEventListener("keydown", listen);
  }, []);

  const bar = place
    ? {
        day,
        win,
        stretches,
        place,
        onlyApp,
        onPlace: (next: Place) => go(next, true),
      }
    : null;

  return (
    <section
      ref={cardRef}
      className={styles.card}
      data-part="card"
      aria-label={t("search.browse.day")}
      style={{ "--head": `${headHeight}px` } as React.CSSProperties}
    >
      <header ref={headRef} className={styles.head}>
        <div className={styles.tools} data-own-enter>
          {tools}
        </div>
        {bar ? <TimeBar {...bar} /> : null}
      </header>

      {place && bar ? (
        <div className={styles.columns}>
          <ol className={styles.list}>
            {stretches.map((s, i) => (
              <Row
                key={s.key}
                stretch={s}
                gap={i > 0 ? s.from - stretches[i - 1].to : 0}
                alone={onlyApp !== null}
                shot={s === place.stretch ? place.shot : undefined}
                onPick={(shot) => go({ stretch: s, shot })}
              />
            ))}
          </ol>
          <div className={styles.side}>
            <Picture
              place={place}
              noShots={noShots}
              onEnlarge={() => setEnlarged(true)}
              onPrev={stepOf(stretches, place, -1, go)}
              onNext={stepOf(stretches, place, 1, go)}
            />
          </div>
        </div>
      ) : (
        <div className={styles.empty}>{children}</div>
      )}

      {enlarged && bar ? <DayViewer {...bar} onClose={() => setEnlarged(false)} /> : null}
    </section>
  );
}

/** Goes one screenshot on. undefined at the end of the day. */
function stepOf(stretches: Stretch[], place: Place, step: 1 | -1, go: (place: Place) => void) {
  const next = stepShot(stretches, place, step);
  return next ? () => go(next) : undefined;
}

/** One stretch in the list. The open one lists what was open in it. */
function Row({
  stretch,
  gap,
  alone,
  shot,
  onPick,
}: {
  stretch: Stretch;
  /** Minutes since the stretch before it. */
  gap: number;
  /** Whether the list shows only this app, so that its name says nothing. */
  alone: boolean;
  /** The screenshot that is shown, or null if there is none. undefined if this row is closed. */
  shot: Screenshot | null | undefined;
  onPick: (shot: Screenshot | null) => void;
}) {
  const { t } = useTranslation();
  const { getCategory } = useCategories();
  const fmtMin = useDurationFormatter();
  const { first, lines, minutes, appName } = stretch;
  const open = shot !== undefined;
  const brief = minutes < 1 && lines.length < 2;
  const title = first ? titleOf(first) : t("search.browse.noShots");
  const windows = new Set(lines.map((l) => `${l.appId}\n${l.title}`)).size;
  const more =
    first && windows > 1
      ? title
        ? t("search.browse.andMore", { count: windows - 1, total: windows })
        : t("search.browse.windows", { count: windows })
      : null;
  const about =
    title || more ? (
      <span className={styles.about}>
        {title ? <span className={styles.cut}>{title}</span> : null}
        {more ? <span className={styles.more}>{more}</span> : null}
      </span>
    ) : null;
  const colorOf = (categoryId: string) => getCategory(categoryId)?.color ?? NO_CATEGORY_COLOR;
  const icon = (app: { appProcess: string; categoryId: string }, size: number) => (
    <AppIcon processName={app.appProcess} fallbackColor={colorOf(app.categoryId)} size={size} />
  );

  return (
    <li>
      {gap >= GAP_MIN ? (
        <p className={`${styles.gap} ${alone ? styles.alone : ""}`}>
          {t("search.browse.gap", { time: fmtMin(Math.round(gap)) })}
        </p>
      ) : null}
      <div
        className={[
          styles.row,
          open ? styles.open : "",
          brief ? styles.brief : "",
          alone ? styles.alone : "",
          first ? "" : styles.bare,
        ].join(" ")}
        data-key={stretch.key}
        style={{ "--color": colorOf(stretch.categoryId) } as React.CSSProperties}
      >
        <button
          type="button"
          className={styles.rowHead}
          tabIndex={open ? 0 : -1}
          aria-expanded={lines.length > 1 ? open : undefined}
          onClick={() => onPick(first)}
        >
          <time>{hm(Math.floor(stretch.from))}</time>
          {alone ? null : <span className={styles.icon}>{icon(stretch, brief ? 15 : 22)}</span>}
          <span className={styles.name}>
            <strong className={styles.cut}>{alone ? title || appName : appName}</strong>
            {alone ? <span className={styles.more}>{more}</span> : brief ? about : null}
          </span>
          <span className={styles.minutes}>
            {minutes < 1 ? t("search.browse.underMinute") : fmtMin(Math.round(minutes))}
          </span>
          {alone || brief ? null : about}
        </button>
        {open && lines.length > 1 ? (
          <ul className={styles.lines}>
            {lines.map((line, i) => (
              <li key={line.key}>
                <button
                  type="button"
                  tabIndex={-1}
                  disabled={line.shots.length === 0}
                  aria-current={shot !== null && line.shots.includes(shot)}
                  onClick={() => onPick(line.shots[0])}
                >
                  <time
                    className={
                      i > 0 && Math.floor(lines[i - 1].at) === Math.floor(line.at)
                        ? styles.again
                        : undefined
                    }
                  >
                    {hm(Math.floor(line.at))}
                  </time>
                  {alone ? null : (
                    <span className={styles.icon}>
                      {line.appId === stretch.appId ? null : icon(line, 14)}
                    </span>
                  )}
                  <span className={styles.cut}>{line.title || line.appName}</span>
                </button>
              </li>
            ))}
          </ul>
        ) : null}
      </div>
    </li>
  );
}

/** The screenshot of the picked moment, and what it shows. */
function Picture({
  place: { stretch, shot },
  noShots,
  onEnlarge,
  onPrev,
  onNext,
}: {
  place: Place;
  noShots: ReactNode;
  onEnlarge: () => void;
  onPrev?: () => void;
  onNext?: () => void;
}) {
  const { t } = useTranslation();
  return (
    <div className={styles.picture}>
      {shot ? (
        <button
          type="button"
          tabIndex={-1}
          className={styles.shot}
          onClick={onEnlarge}
          aria-label={t("search.browse.enlarge")}
        >
          <ShotImage path={shot.screenshotPath} whole />
          <span className={styles.enlarge}>{t("search.browse.enlarge")} ⏎</span>
        </button>
      ) : (
        <div className={styles.none}>{noShots ?? t("search.browse.noShotsHere")}</div>
      )}
      <div className={styles.caption}>
        <span className={styles.clock}>
          {shot ? clockOf(shot.capturedAt) : hm(Math.floor(stretch.from))}
          {shot ? <small>:{secondsOf(shot.capturedAt)}</small> : null}
        </span>
        <strong className={styles.cut}>
          {shot ? displayAppName(shot.appName) : stretch.appName}
        </strong>
        <span className={styles.turn} data-own-enter>
          <button
            type="button"
            onClick={onPrev}
            disabled={!onPrev}
            aria-label={t("search.viewer.prev")}
            title={`${t("search.viewer.prev")} (←)`}
          >
            <ChevronLeft size={16} strokeWidth={2} />
          </button>
          <button
            type="button"
            onClick={onNext}
            disabled={!onNext}
            aria-label={t("search.viewer.next")}
            title={`${t("search.viewer.next")} (→)`}
          >
            <ChevronRight size={16} strokeWidth={2} />
          </button>
        </span>
      </div>
      <p className={styles.title}>{shot ? titleOf(shot) : ""}</p>
    </div>
  );
}
