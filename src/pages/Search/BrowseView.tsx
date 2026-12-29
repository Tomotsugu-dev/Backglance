import { useEffect, useMemo, useState, type ReactNode } from "react";
import { useTranslation } from "react-i18next";
import { Loader2 } from "lucide-react";
import { api, type AppSegment, type Screenshot } from "../../api/hindsight";
import { Button } from "../../components/Button/Button";
import { EmptyHint } from "../../components/EmptyHint/EmptyHint";
import { logError } from "../../lib/logger";
import { useDeviceFilter } from "../../state/deviceFilter";
import { displayAppName } from "../../utils/displayName";
import { NO_PICKS, segmentApps, type AppOption } from "./browse";
import { DayCard } from "./DayCard";
import { AppMenu, DayNav } from "./FilterBar";
import { stripWindow } from "./strip";
import { stretchesOf } from "./stretches";
import styles from "./BrowseView.module.css";

interface DayData {
  day: string;
  /** Which app was in use when, oldest first. */
  segments: AppSegment[];
  /** Oldest first. */
  shots: Screenshot[];
}

interface BrowseViewProps {
  /** "YYYY-MM-DD". */
  day: string;
  today: string;
  onDay: (day: string) => void;
  /** The app to show alone. */
  app: AppOption | null;
  onApp: (app: AppOption | null) => void;
  /** The RFC 3339 time to open the day at. null is its start. */
  start: string | null;
  /** The device to show. null is this one. */
  deviceId: string | null;
  /** At the end of the row with the date. */
  end: ReactNode;
}

/** The Search tab while the search box is empty: what was done on one day. */
export function BrowseView({
  day,
  today,
  onDay,
  app,
  onApp,
  start,
  deviceId,
  end,
}: BrowseViewProps) {
  const { t } = useTranslation();
  const { selfId } = useDeviceFilter();
  /** The last day stays while the next one loads. */
  const [data, setData] = useState<DayData | null>(null);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);
  /** Counts the presses of "Retry". */
  const [attempt, setAttempt] = useState(0);

  useEffect(() => {
    let alive = true;
    setLoading(true);
    const days = { from: day, to: day };
    Promise.all([
      api.getScreenshots({ ...NO_PICKS, days, deviceId }),
      // Without the apps the page still works, so it reads them from the screenshots instead
      api.getAppSegments(days, deviceId ?? undefined).catch((e) => {
        logError("search.segments", e);
        return null;
      }),
    ])
      .then(([shots, segments]) => {
        if (!alive) return;
        setData({ day, shots, segments: segments ?? shots.map(minuteOfUse) });
        setError(null);
      })
      .catch((e) => {
        if (!alive) return;
        logError("search.shots", e);
        setError(typeof e === "string" ? e : String(e));
      })
      .finally(() => {
        if (alive) setLoading(false);
      });
    return () => {
      alive = false;
    };
  }, [day, deviceId, attempt]);

  const shown = error ? null : data;
  const appId = app?.appId ?? null;
  const stretches = useMemo(
    () => (shown ? stretchesOf(shown.segments, shown.shots, shown.day, appId) : []),
    [shown, appId],
  );
  const otherDevice = deviceId !== null && selfId !== null && deviceId !== selfId;

  return (
    <div className={`${styles.day} ${shown && loading ? styles.stale : ""}`}>
      <DayCard
        day={shown?.day ?? day}
        win={stripWindow(shown?.segments ?? [], shown?.day ?? day, null)}
        stretches={stretches}
        onlyApp={app ? displayAppName(app.appName) : null}
        start={start}
        tools={
          <>
            <DayNav day={day} today={today} onDay={onDay} />
            <AppMenu apps={segmentApps(shown?.segments ?? [])} picked={app} onPick={onApp} />
            <div className={styles.end}>{end}</div>
          </>
        }
        noShots={
          shown?.shots.length === 0 ? (
            <>
              <strong>{t("search.browse.emptyDay")}</strong>
              {t(otherDevice ? "search.browse.otherDeviceHint" : "search.browse.emptyDayHint")}
            </>
          ) : null
        }
      >
        <div className={styles.empty}>
          {error ? (
            <>
              <EmptyHint message={t("search.browse.errorTitle")} />
              <p className={styles.emptyHint}>{error}</p>
              <Button variant="outline" size="sm" onClick={() => setAttempt((n) => n + 1)}>
                {t("search.browse.retry")}
              </Button>
            </>
          ) : !shown ? (
            <Loader2 size={18} strokeWidth={2} className={styles.spin} />
          ) : shown.segments.length === 0 || !app ? (
            <EmptyHint message={t("search.browse.noRecords")} />
          ) : (
            <>
              <EmptyHint
                message={t("search.browse.notThatDay", { app: displayAppName(app.appName) })}
              />
              <Button variant="outline" size="sm" onClick={() => onApp(null)}>
                {t("search.browse.showAllApps")}
              </Button>
            </>
          )}
        </div>
      </DayCard>
    </div>
  );
}

/** The minute after a screenshot, as if its app was used for all of it. */
function minuteOfUse(shot: Screenshot): AppSegment {
  return {
    startedAt: shot.capturedAt,
    endedAt: new Date(Date.parse(shot.capturedAt) + 60000).toISOString(),
    appId: shot.appId,
    appName: shot.appName,
    appProcess: shot.appProcess,
    categoryId: shot.categoryId,
  };
}
