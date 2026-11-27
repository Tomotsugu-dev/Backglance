import { useEffect, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { convertFileSrc } from "@tauri-apps/api/core";
import { ImageOff, Loader2 } from "lucide-react";
import {
  api,
  type DayStrip,
  type HistoryFilter,
  type Shot,
  type ShotHour,
} from "../../api/hindsight";
import { AppIcon } from "../../components/AppIcon/AppIcon";
import { Button } from "../../components/Button/Button";
import { EmptyHint } from "../../components/EmptyHint/EmptyHint";
import { logError } from "../../lib/logger";
import { useCategories } from "../../state/categories";
import { displayAppName } from "../../utils/displayName";
import {
  NO_FILTER,
  hm,
  hourClock,
  isFiltered,
  stripApps,
  stripCategories,
  type AppOption,
} from "./browse";
import { FilterBar } from "./FilterBar";
import { TimeStrip } from "./TimeStrip";
import styles from "./BrowseView.module.css";

/** Screenshots shown at first in each hour. */
const PER_HOUR = 8;
/** Screenshots shown in an hour the user expands. One every 15 seconds fills it. */
const EXPANDED_PER_HOUR = 240;

interface BrowseViewProps {
  /** "YYYY-MM-DD". */
  day: string;
  today: string;
  onDay: (day: string) => void;
  filter: HistoryFilter;
  onFilter: (filter: HistoryFilter) => void;
  onOpen: (shot: Shot) => void;
}

/** The search page while the search box is empty: the screenshots of one day, by hour. */
export function BrowseView({ day, today, onDay, filter, onFilter, onOpen }: BrowseViewProps) {
  const { t } = useTranslation();
  const { categories } = useCategories();
  const [strip, setStrip] = useState<DayStrip | null>(null);
  const [stripFailed, setStripFailed] = useState(false);
  /** Apps seen on earlier days, so a picked app keeps its name on a day without it. */
  const [seenApps, setSeenApps] = useState<Record<string, AppOption>>({});
  const [hours, setHours] = useState<ShotHour[] | null>(null);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);
  const [expanding, setExpanding] = useState<number | null>(null);
  /** Only the answer to the latest request is used. */
  const seqRef = useRef(0);

  useEffect(() => {
    let alive = true;
    api
      .getDayStrips(day, day)
      .then(([s]) => {
        if (!alive) return;
        const found = s ?? { date: day, segments: [] };
        setStrip(found);
        setStripFailed(false);
        setSeenApps((prev) => {
          const next = { ...prev };
          for (const a of stripApps(found)) next[a.groupId] = { ...a, minutes: 0 };
          return next;
        });
      })
      .catch((e) => {
        if (!alive) return;
        // The screenshots below report the error; the strip just steps aside
        logError("search.strip", e);
        setStripFailed(true);
      });
    return () => {
      alive = false;
    };
  }, [day]);

  useEffect(() => {
    const seq = ++seqRef.current;
    setLoading(true);
    setExpanding(null);
    api
      .getScreenshots(day, filter, PER_HOUR)
      .then((h) => {
        if (seqRef.current !== seq) return;
        setHours(h);
        setError(null);
      })
      .catch((e) => {
        if (seqRef.current !== seq) return;
        logError("search.shots", e);
        setHours([]);
        setError(typeof e === "string" ? e : String(e));
      })
      .finally(() => {
        if (seqRef.current === seq) setLoading(false);
      });
  }, [day, filter]);

  const expand = async (hour: number) => {
    const seq = seqRef.current;
    setExpanding(hour);
    try {
      const clock = hourClock(hour, filter.clock);
      const [full] = await api.getScreenshots(day, { ...filter, clock }, EXPANDED_PER_HOUR);
      if (seqRef.current !== seq || !full) return;
      setHours((prev) => prev?.map((h) => (h.hour === hour ? full : h)) ?? prev);
    } catch (e) {
      logError("search.expand", e);
    } finally {
      if (seqRef.current === seq) setExpanding(null);
    }
  };

  // The menus offer what the day has, and keep what is picked even when the day lacks it
  const dayApps = strip ? stripApps(strip) : [];
  const apps = [
    ...dayApps,
    ...filter.apps
      .filter((id) => !dayApps.some((a) => a.groupId === id))
      .map((id) => seenApps[id] ?? { groupId: id, displayName: id, iconProcess: id, minutes: 0 }),
  ];
  const dayCats = strip
    ? stripCategories(
        strip,
        categories.map((c) => c.id),
      )
    : [];
  const categoryIds = [...dayCats, ...filter.categories.filter((id) => !dayCats.includes(id))];

  const total = hours?.reduce((n, h) => n + h.total, 0) ?? 0;

  return (
    <>
      <FilterBar
        day={day}
        today={today}
        onDay={onDay}
        filter={filter}
        onFilter={onFilter}
        apps={apps}
        categoryIds={categoryIds}
      />

      {stripFailed ? null : (
        <TimeStrip
          strip={strip}
          filter={filter}
          onClock={(clock) => onFilter({ ...filter, clock })}
        />
      )}

      {error ? (
        <p className={styles.errorLine}>{t("search.browse.error", { message: error })}</p>
      ) : null}

      {hours === null ? (
        <Loader2 size={18} strokeWidth={2} className={`${styles.spin} ${styles.firstLoad}`} />
      ) : hours.length === 0 ? (
        error ? null : isFiltered(filter) ? (
          <div className={styles.empty}>
            <EmptyHint message={t("search.browse.noMatch")} />
            <Button variant="outline" size="sm" onClick={() => onFilter(NO_FILTER)}>
              {t("search.browse.clearAll")}
            </Button>
          </div>
        ) : (
          <div className={styles.empty}>
            <EmptyHint message={t("search.browse.emptyDay")} />
            <p className={styles.emptyHint}>{t("search.browse.emptyDayHint")}</p>
          </div>
        )
      ) : (
        <div className={`${styles.hours} ${loading ? styles.stale : ""}`}>
          <p className={styles.totalLine}>{t("search.browse.total", { count: total })}</p>
          {hours.map((h) => (
            <section key={h.hour} className={styles.hour}>
              <h3 className={styles.hourHead}>
                {hm(h.hour * 60)}
                <span className={styles.hourCount}>
                  {t("search.browse.hourCount", { count: h.total })}
                </span>
              </h3>
              <div className={styles.grid}>
                {h.shots.map((s) => (
                  <ShotCard key={`${s.ts}|${s.path}`} shot={s} onOpen={() => onOpen(s)} />
                ))}
              </div>
              {h.total > h.shots.length ? (
                <Button
                  variant="outline"
                  size="sm"
                  className={styles.expand}
                  loading={expanding === h.hour}
                  disabled={expanding !== null && expanding !== h.hour}
                  onClick={() => void expand(h.hour)}
                >
                  {t("search.browse.expand", { count: h.total - h.shots.length })}
                </Button>
              ) : null}
            </section>
          ))}
        </div>
      )}
    </>
  );
}

/** "HH:mm" of an RFC 3339 time, in this computer's time zone. */
function clockOf(ts: string): string {
  const d = new Date(ts);
  return Number.isNaN(d.getTime()) ? ts : hm(d.getHours() * 60 + d.getMinutes());
}

/** One screenshot: the picture, then the app, the window title and the time. */
function ShotCard({ shot, onOpen }: { shot: Shot; onOpen: () => void }) {
  const { t } = useTranslation();
  const { getCategory } = useCategories();
  const [failed, setFailed] = useState(false);
  const name = displayAppName(shot.displayName);

  return (
    <button
      type="button"
      className={styles.shot}
      onClick={onOpen}
      title={`${name} · ${shot.title}`}
    >
      <div className={styles.thumbWrap}>
        {failed ? (
          <div className={styles.thumbMissing} title={t("search.imageGone")}>
            <ImageOff size={18} strokeWidth={1.6} />
          </div>
        ) : (
          // onError shows the placeholder when the file was cleaned up. It is not an interaction
          // eslint-disable-next-line jsx-a11y/no-noninteractive-element-interactions
          <img
            className={styles.thumb}
            src={convertFileSrc(shot.path)}
            alt=""
            loading="lazy"
            onError={() => setFailed(true)}
          />
        )}
      </div>
      <div className={styles.shotMeta}>
        <AppIcon
          processName={shot.iconProcess}
          fallbackColor={getCategory(shot.categoryId)?.color ?? "#8a8f98"}
          size={14}
        />
        <span className={styles.shotTitle}>{shot.title || name}</span>
        <span className={styles.shotTime}>{clockOf(shot.ts)}</span>
      </div>
    </button>
  );
}
