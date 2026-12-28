import { useEffect, useMemo, useState, type ReactNode } from "react";
import { useTranslation } from "react-i18next";
import { convertFileSrc } from "@tauri-apps/api/core";
import { ImageOff, Loader2 } from "lucide-react";
import { api, type AppSegment, type Screenshot } from "../../api/hindsight";
import { AppIcon } from "../../components/AppIcon/AppIcon";
import { Button } from "../../components/Button/Button";
import { EmptyHint } from "../../components/EmptyHint/EmptyHint";
import { logError } from "../../lib/logger";
import { useCategories } from "../../state/categories";
import { useDeviceFilter } from "../../state/deviceFilter";
import { displayAppName } from "../../utils/displayName";
import {
  NO_PICKS,
  byHour,
  clockOf,
  filterOptions,
  hm,
  hoursLabel,
  isFiltered,
  type Picks,
  type ShotHour,
} from "./browse";
import { DayNav, FilterBar } from "./FilterBar";
import { TimeStrip } from "./TimeStrip";
import styles from "./BrowseView.module.css";

/** An hour that is not expanded fills one row: this many cards, the last one counts the rest. */
const ROW = 5;

/** What the viewer needs to step through a day. */
export interface DayShots {
  day: string;
  /** The color bar of the day. */
  segments: AppSegment[];
  /** The screenshots that match the filters, oldest first. */
  shots: Screenshot[];
}

interface BrowseViewProps {
  /** "YYYY-MM-DD". */
  day: string;
  today: string;
  onDay: (day: string) => void;
  picks: Picks;
  onPicks: (picks: Picks) => void;
  /** The device to show. null is this one. */
  deviceId: string | null;
  onOpen: (shots: DayShots, index: number) => void;
  /** At the end of the filter row. */
  end: ReactNode;
}

/** The Search tab while the search box is empty: the screenshots of one day, by hour. */
export function BrowseView({
  day,
  today,
  onDay,
  picks,
  onPicks,
  deviceId,
  onOpen,
  end,
}: BrowseViewProps) {
  const { t } = useTranslation();
  const { categories } = useCategories();
  const { selfId } = useDeviceFilter();
  const [segments, setSegments] = useState<AppSegment[] | null>(null);
  const [barFailed, setBarFailed] = useState(false);
  /** All the screenshots of the day. */
  const [all, setAll] = useState<Screenshot[]>([]);
  /** The ones that match the filters; null before the first answer. */
  const [shots, setShots] = useState<Screenshot[] | null>(null);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);
  /** Counts the presses of "Retry". */
  const [attempt, setAttempt] = useState(0);
  /** The hours that show all their screenshots. */
  const [expanded, setExpanded] = useState<number[]>([]);

  useEffect(() => {
    let alive = true;
    api
      .getAppSegments({ from: day, to: day }, deviceId ?? undefined)
      .then((s) => {
        if (!alive) return;
        setSegments(s);
        setBarFailed(false);
      })
      .catch((e) => {
        if (!alive) return;
        // The screenshots below report the error; the bar just steps aside
        logError("search.colorBar", e);
        setBarFailed(true);
      });
    return () => {
      alive = false;
    };
  }, [day, deviceId, attempt]);

  useEffect(() => {
    let alive = true;
    setLoading(true);
    const days = { from: day, to: day };
    // The bar has a tick for every screenshot of the day, so all of them are loaded too
    const everything = api.getScreenshots({ ...NO_PICKS, days, deviceId });
    const matching = isFiltered(picks)
      ? api.getScreenshots({ ...picks, days, deviceId })
      : everything;
    Promise.all([everything, matching])
      .then(([a, m]) => {
        if (!alive) return;
        setAll(a);
        setShots(m);
        setError(null);
      })
      .catch((e) => {
        if (!alive) return;
        logError("search.shots", e);
        setAll([]);
        setShots([]);
        setError(typeof e === "string" ? e : String(e));
      })
      .finally(() => {
        if (alive) setLoading(false);
      });
    return () => {
      alive = false;
    };
  }, [day, picks, deviceId, attempt]);

  useEffect(() => setExpanded([]), [day, picks, deviceId]);

  const hours = useMemo(() => byHour(shots ?? []), [shots]);
  const { apps, categoryIds } = filterOptions(
    segments ?? [],
    picks,
    categories.map((c) => c.id),
  );
  const otherDevice = deviceId !== null && selfId !== null && deviceId !== selfId;
  const open = (shot: Screenshot) => {
    if (!shots) return;
    onOpen({ day, segments: segments ?? [], shots }, shots.indexOf(shot));
  };

  return (
    <>
      <FilterBar
        date={<DayNav day={day} today={today} onDay={onDay} />}
        picks={picks}
        onPicks={onPicks}
        apps={apps}
        categoryIds={categoryIds}
        end={end}
      />

      {barFailed ? null : (
        <TimeStrip
          day={day}
          segments={segments}
          shots={all}
          picks={picks}
          onHours={(h) => onPicks({ ...picks, hours: h })}
        />
      )}

      {shots === null ? (
        <Loader2 size={18} strokeWidth={2} className={`${styles.spin} ${styles.firstLoad}`} />
      ) : error ? (
        <div className={styles.empty}>
          <EmptyHint message={t("search.browse.errorTitle")} />
          <p className={styles.emptyHint}>{error}</p>
          <Button variant="outline" size="sm" onClick={() => setAttempt((n) => n + 1)}>
            {t("search.browse.retry")}
          </Button>
        </div>
      ) : hours.length === 0 ? (
        <NoShots
          recorded={segments !== null && segments.length > 0}
          filtered={all.length > 0}
          otherDevice={otherDevice}
          onClear={() => onPicks(NO_PICKS)}
        />
      ) : (
        <div className={`${styles.hours} ${loading ? styles.stale : ""}`}>
          <p className={styles.totalLine}>
            {picks.hours
              ? t("search.browse.totalIn", {
                  hours: hoursLabel(picks.hours),
                  count: shots.length,
                })
              : t("search.browse.total", { count: shots.length })}
          </p>
          {hours.map((h) => (
            <HourRow
              key={h.hour}
              hour={h}
              expanded={expanded.includes(h.hour)}
              onExpand={(on) =>
                setExpanded((prev) =>
                  on ? [...prev, h.hour] : prev.filter((hour) => hour !== h.hour),
                )
              }
              onOpen={open}
            />
          ))}
        </div>
      )}
    </>
  );
}

/** Why the day shows no screenshots. */
function NoShots({
  recorded,
  filtered,
  otherDevice,
  onClear,
}: {
  /** Whether any app was recorded on this day. */
  recorded: boolean;
  /** Whether the day has screenshots that the filters leave out. */
  filtered: boolean;
  otherDevice: boolean;
  onClear: () => void;
}) {
  const { t } = useTranslation();
  if (filtered) {
    return (
      <div className={styles.empty}>
        <EmptyHint message={t("search.browse.noMatch")} />
        <Button variant="outline" size="sm" onClick={onClear}>
          {t("search.browse.clearAll")}
        </Button>
      </div>
    );
  }
  if (!recorded) {
    return (
      <div className={styles.empty}>
        <EmptyHint message={t("search.browse.noRecords")} />
      </div>
    );
  }
  return (
    <div className={styles.empty}>
      <EmptyHint message={t("search.browse.emptyDay")} />
      <p className={styles.emptyHint}>
        {t(otherDevice ? "search.browse.otherDeviceHint" : "search.browse.emptyDayHint")}
      </p>
    </div>
  );
}

/** One clock hour: its name and count on the left, its screenshots on the right. */
function HourRow({
  hour,
  expanded,
  onExpand,
  onOpen,
}: {
  hour: ShotHour;
  expanded: boolean;
  onExpand: (on: boolean) => void;
  onOpen: (shot: Screenshot) => void;
}) {
  const { t } = useTranslation();
  const { shots } = hour;
  const cut = shots.length > ROW;
  const shown = cut && !expanded ? shots.slice(0, ROW - 1) : shots;

  return (
    <section className={styles.hour}>
      <div className={styles.hourHead}>
        <h3 className={styles.hourName}>{hm(hour.hour * 60)}</h3>
        <span className={styles.hourCount}>
          {t("search.browse.hourCount", { count: shots.length })}
        </span>
        {cut && expanded ? (
          <button type="button" className={styles.collapse} onClick={() => onExpand(false)}>
            {t("search.browse.collapse")}
          </button>
        ) : null}
      </div>
      <div className={styles.grid}>
        {shown.map((s) => (
          <ShotCard key={`${s.capturedAt}|${s.screenshotPath}`} shot={s} onOpen={() => onOpen(s)} />
        ))}
        {shown.length < shots.length ? (
          <button type="button" className={styles.more} onClick={() => onExpand(true)}>
            {t("search.browse.more", { count: shots.length - shown.length })}
          </button>
        ) : null}
      </div>
    </section>
  );
}

/** One screenshot: the picture, then the app, the window title and the time. */
function ShotCard({ shot, onOpen }: { shot: Screenshot; onOpen: () => void }) {
  const { t } = useTranslation();
  const { getCategory } = useCategories();
  const [failed, setFailed] = useState(false);
  const name = displayAppName(shot.appName);

  return (
    <button
      type="button"
      className={styles.shot}
      onClick={onOpen}
      title={shot.windowTitle ? `${name} · ${shot.windowTitle}` : name}
    >
      <div className={styles.thumbWrap}>
        {failed ? (
          <div className={styles.thumbMissing}>
            <ImageOff size={18} strokeWidth={1.6} />
            {t("search.imageGone")}
          </div>
        ) : (
          // onError shows the placeholder when the file was cleaned up. It is not an interaction
          // eslint-disable-next-line jsx-a11y/no-noninteractive-element-interactions
          <img
            className={styles.thumb}
            src={convertFileSrc(shot.screenshotPath)}
            alt=""
            loading="lazy"
            onError={() => setFailed(true)}
          />
        )}
      </div>
      <div className={styles.shotMeta}>
        <AppIcon
          processName={shot.appProcess}
          fallbackColor={getCategory(shot.categoryId)?.color ?? "#8a8f98"}
          size={14}
        />
        <span className={styles.shotTitle}>{shot.windowTitle || name}</span>
        <span className={styles.shotTime}>{clockOf(shot.capturedAt)}</span>
      </div>
    </button>
  );
}
