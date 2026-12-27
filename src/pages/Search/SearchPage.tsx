import { useEffect, useMemo, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { convertFileSrc } from "@tauri-apps/api/core";
import { ImageOff, Loader2, MonitorSmartphone, Search, SearchX } from "lucide-react";
import {
  api,
  type AppSegment,
  type DayRange,
  type HistoryFilter,
  type HitMark,
  type MemorySearchHit,
} from "../../api/hindsight";
import { AppIcon } from "../../components/AppIcon/AppIcon";
import { Button } from "../../components/Button/Button";
import { DevicePicker } from "../../components/DevicePicker/DevicePicker";
import { EmptyHint } from "../../components/EmptyHint/EmptyHint";
import {
  MemoryOffState,
  MemoryUpgradingCard,
} from "../../components/MemoryStatusNotice/MemoryPageState";
import { TextInput } from "../../components/TextInput/TextInput";
import { logError } from "../../lib/logger";
import { useCategories } from "../../state/categories";
import { useDeviceFilter } from "../../state/deviceFilter";
import { useMemoryStatus } from "../../state/memoryStatus";
import { displayAppName } from "../../utils/displayName";
import {
  MAX_HIT_DAYS,
  NO_PICKS,
  barRanges,
  clockOf,
  dayOf,
  filterOptions,
  hitsByDay,
  hoursAround,
  isFiltered,
  isoDay,
  parseDay,
  type Picks,
} from "./browse";
import { BrowseView, type DayShots } from "./BrowseView";
import { FilterBar, RangeMenu } from "./FilterBar";
import { Highlight } from "./Highlight";
import { HitMap } from "./HitMap";
import { DayViewer, HitViewer } from "./Viewer";
import styles from "./SearchPage.module.css";

/** 每页条数；"加载更多"按此步长追加。 */
const PAGE_SIZE = 30;
/** The most hits that one call returns. */
const MAX_PAGE = 200;
/** 输入防抖:本地 FTS 毫秒级,300ms 足够把连续击键合并成一次查询。 */
const DEBOUNCE_MS = 300;

/** RFC3339 → "MM-DD HH:mm"(本地时区)。 */
function fmtTs(ts: string): string {
  const d = new Date(ts);
  return Number.isNaN(d.getTime()) ? ts : `${isoDay(d).slice(5)} ${clockOf(ts)}`;
}

/**
 * The Search tab of the All time page. With an empty box it shows the screenshots of a day, by
 * hour. With words it searches the text that was on the screen, and shows when each hit was.
 * 截图受保留策略约束,文件可能已被清理——缩略图/大图都做缺图兜底。
 */
export default function SearchPage() {
  const { t } = useTranslation();
  const memory = useMemoryStatus();
  const { selectedDeviceId } = useDeviceFilter();
  const deviceId = selectedDeviceId ?? null;
  const [query, setQuery] = useState("");
  const [hits, setHits] = useState<MemorySearchHit[]>([]);
  const [total, setTotal] = useState(0);
  const [searching, setSearching] = useState(false);
  const [loadingMore, setLoadingMore] = useState(false);
  const [error, setError] = useState<string | null>(null);
  /** The picture open in the viewer; null when it is closed. */
  const [viewer, setViewer] = useState<
    | { kind: "hit"; hit: MemorySearchHit; words: string[] }
    | { kind: "day"; day: DayShots; index: number }
    | null
  >(null);
  // Browsing by time. Kept here, so typing a word and clearing it comes back to the same day
  const today = isoDay(new Date());
  const [day, setDay] = useState(today);
  const [picks, setPicks] = useState<Picks>(NO_PICKS);
  // Keyword search: the days it looks in (null is every day), where all its hits are, and the
  // color bars of the days that have them
  const [range, setRange] = useState<DayRange | null>(null);
  const [marks, setMarks] = useState<HitMark[]>([]);
  const [segments, setSegments] = useState<AppSegment[]>([]);
  /** The hit picked on the hit map, outlined in the list. */
  const [focused, setFocused] = useState<number | null>(null);
  /** The hit to scroll to once its card is in the list. */
  const [scrollTo, setScrollTo] = useState<number | null>(null);
  const { categories } = useCategories();
  /** 竞态防护:只采纳最后一次发出的查询的结果 */
  const seqRef = useRef(0);

  const words = query.trim().split(/\s+/).filter(Boolean);
  const filter = useMemo<HistoryFilter>(
    () => ({ ...picks, days: range, deviceId }),
    [picks, range, deviceId],
  );

  // 输入防抖自动搜;query 清空立即复位
  useEffect(() => {
    const trimmed = query.trim();
    const seq = ++seqRef.current;
    if (trimmed.length === 0) {
      setHits([]);
      setTotal(0);
      setMarks([]);
      setSearching(false);
      setError(null);
      setFocused(null);
      setScrollTo(null);
      return;
    }
    setSearching(true);
    const timer = setTimeout(() => {
      api
        .memorySearch(trimmed, PAGE_SIZE, 0, filter)
        .then((resp) => {
          if (seqRef.current !== seq) return; // 已有更新的查询在途
          setHits(resp.hits);
          setTotal(resp.total);
          setMarks(resp.marks);
          setError(null);
        })
        .catch((e) => {
          if (seqRef.current !== seq) return;
          logError("search.query", e);
          setHits([]);
          setTotal(0);
          setMarks([]);
          setError(typeof e === "string" ? e : String(e));
        })
        .finally(() => {
          if (seqRef.current === seq) setSearching(false);
        });
    }, DEBOUNCE_MS);
    return () => clearTimeout(timer);
  }, [query, filter]);

  // The color bars under the dots. Only the days that have hits are drawn
  const hitDays = useMemo(() => hitsByDay(marks), [marks]);
  const barDays = [...hitDays.keys()].slice(0, MAX_HIT_DAYS).join(",");
  useEffect(() => {
    setSegments([]);
    if (!barDays) return;
    let alive = true;
    Promise.all(
      barRanges(barDays.split(",")).map((r) => api.getAppSegments(r, deviceId ?? undefined)),
    )
      .then((found) => {
        if (alive) setSegments(found.flat());
      })
      .catch((e) => logError("search.hitBars", e));
    return () => {
      alive = false;
    };
  }, [barDays, deviceId]);

  /** Adds `count` more hits to the list. */
  const loadMore = async (count = PAGE_SIZE) => {
    const seq = seqRef.current; // 不递增:追加页属于当前查询
    setLoadingMore(true);
    try {
      const resp = await api.memorySearch(query.trim(), count, hits.length, filter);
      if (seqRef.current !== seq) return;
      // 常驻 OCR 在持续插入新会话,offset 窗口会漂移——按 sessionId 去重,
      // 防止"加载更多"重复条目(也避免 React key 冲突)
      setHits((prev) => {
        const seen = new Set(prev.map((h) => h.sessionId));
        return [...prev, ...resp.hits.filter((h) => !seen.has(h.sessionId))];
      });
      setTotal(resp.total);
      // Nothing new came, so the hit to scroll to is not coming either
      if (resp.hits.length === 0) setScrollTo(null);
    } catch (e) {
      if (seqRef.current !== seq) return;
      logError("search.loadMore", e);
      setScrollTo(null);
    } finally {
      if (seqRef.current === seq) setLoadingMore(false);
    }
  };

  // Scrolls to a hit picked on the hit map. When its card is not in the list yet, loads the list
  // down to it first
  useEffect(() => {
    if (scrollTo === null || searching || loadingMore) return;
    const card = document.querySelector(`[data-session="${scrollTo}"]`);
    if (card) {
      card.scrollIntoView({ behavior: "smooth", block: "center" });
      setScrollTo(null);
      return;
    }
    const index = marks.findIndex((m) => m.sessionId === scrollTo);
    if (index < 0) setScrollTo(null);
    else void loadMore(Math.min(MAX_PAGE, Math.max(1, index + 1 - hits.length) + PAGE_SIZE));
    // loadMore is new on every render, and reads what is listed here
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [scrollTo, hits, marks, searching, loadingMore]);

  /** Shows a hit picked on the hit map. One that is far down the list is looked for in its day. */
  const jumpTo = (mark: HitMark) => {
    setFocused(mark.sessionId);
    setScrollTo(mark.sessionId);
    const index = marks.findIndex((m) => m.sessionId === mark.sessionId);
    const d = dayOf(mark.startedAt);
    if (index >= hits.length + MAX_PAGE && !(range?.from === d && range.to === d)) {
      setSearching(true);
      setRange({ from: d, to: d });
    }
  };

  /** Leaves the keyword search for the screenshots around a hit. */
  const lookAround = (hit: MemorySearchHit) => {
    setDay(dayOf(hit.startedAt));
    setPicks({ ...picks, hours: hoursAround(hit.startedAt, hit.endedAt) });
    setQuery("");
  };

  const { apps, categoryIds } = filterOptions(
    segments,
    picks,
    categories.map((c) => c.id),
  );
  const rangeDays = range
    ? Math.round((parseDay(range.to).getTime() - parseDay(range.from).getTime()) / 86400000) + 1
    : null;

  // Search reads the screen memory database: while it is upgrading or off, the page says so above
  // the screenshots, and the box takes no input. Browsing by time reads only the main database
  const upgrading = memory?.state === "upgrading";
  const off = memory?.state === "off";
  const browsing = query.trim().length === 0 || upgrading || off;
  const showEmpty = !browsing && !searching && !error && hits.length === 0;

  return (
    <div className={styles.page}>
      <p className={styles.subtitle}>{t("search.subtitle")}</p>

      <div className={styles.searchBox}>
        <TextInput
          size="lg"
          icon={Search}
          className={searching ? `${styles.searchField} ${styles.searching}` : styles.searchField}
          value={query}
          onChange={(e) => setQuery(e.target.value)}
          disabled={upgrading || off}
          placeholder={t(
            upgrading
              ? "search.upgradingPlaceholder"
              : off
                ? "search.offPlaceholder"
                : "search.placeholder",
          )}
          autoComplete="off"
          autoCorrect="off"
          spellCheck={false}
          // eslint-disable-next-line jsx-a11y/no-autofocus
          autoFocus
        />
        {searching && (
          <Loader2
            size={14}
            strokeWidth={2.25}
            className={`${styles.searchSpin} ${styles.searchBusy}`}
          />
        )}
      </div>

      {upgrading ? (
        <div className={styles.memoryState}>
          <MemoryUpgradingCard body={t("components.memoryStatus.upgradingSearch")} />
        </div>
      ) : off ? (
        <MemoryOffState icon={SearchX} title={t("search.offTitle")} />
      ) : null}

      {browsing ? (
        <BrowseView
          day={day}
          today={today}
          onDay={setDay}
          picks={picks}
          onPicks={setPicks}
          deviceId={deviceId}
          onOpen={(shots, index) => setViewer({ kind: "day", day: shots, index })}
          end={<DevicePicker />}
        />
      ) : (
        <>
          <FilterBar
            date={<RangeMenu range={range} today={today} onRange={setRange} />}
            picks={picks}
            onPicks={setPicks}
            apps={apps}
            categoryIds={categoryIds}
            end={<DevicePicker />}
          />

          {marks.length > 0 && !error ? (
            <HitMap
              hits={hitDays}
              total={marks.length}
              segments={segments}
              picks={picks}
              rangeDays={rangeDays}
              focused={focused}
              onDay={(d) => setRange({ from: d, to: d })}
              onMark={jumpTo}
            />
          ) : null}

          {!searching && !error && hits.length > 0 && (
            <p className={styles.totalLine}>{t("search.total", { count: total })}</p>
          )}
          {error && (
            <p className={styles.errorLine}>{t("search.unavailable", { message: error })}</p>
          )}

          {showEmpty && <EmptyHint message={t("search.empty")} />}
          {showEmpty && <p className={styles.emptyHint}>{t("search.emptyHint")}</p>}
          {showEmpty && (isFiltered(picks) || range) ? (
            <Button
              variant="outline"
              size="sm"
              className={styles.loadMoreBtn}
              onClick={() => {
                setPicks(NO_PICKS);
                setRange(null);
              }}
            >
              {t("search.browse.clearAll")}
            </Button>
          ) : null}

          <div className={styles.hitList}>
            {hits.map((h) => (
              <HitCard
                key={h.sessionId}
                hit={h}
                words={words}
                focused={focused === h.sessionId}
                onOpen={() => setViewer({ kind: "hit", hit: h, words })}
                onAround={h.fromThisDevice ? () => lookAround(h) : undefined}
                onDay={
                  range && range.from === range.to
                    ? undefined
                    : () => {
                        const d = dayOf(h.startedAt);
                        setRange({ from: d, to: d });
                      }
                }
              />
            ))}
          </div>

          {hits.length < total && (
            <Button
              variant="outline"
              className={styles.loadMoreBtn}
              loading={loadingMore}
              onClick={() => void loadMore()}
            >
              {t("search.loadMore", { count: total - hits.length })}
            </Button>
          )}
        </>
      )}

      {viewer?.kind === "hit" && (
        <HitViewer hit={viewer.hit} words={viewer.words} onClose={() => setViewer(null)} />
      )}
      {viewer?.kind === "day" && (
        <DayViewer
          day={viewer.day}
          index={viewer.index}
          onIndex={(index) => setViewer({ ...viewer, index })}
          onClose={() => setViewer(null)}
        />
      )}
    </div>
  );
}

/**
 * 一条命中:缩略图 + 时间/应用/命中片段。缩略图加载失败(截图已清理)显示占位。
 * Under it, two ways to look further: the screenshots around it, and only its day.
 */
function HitCard({
  hit,
  words,
  focused,
  onOpen,
  onAround,
  onDay,
}: {
  hit: MemorySearchHit;
  words: string[];
  /** Picked on the hit map. */
  focused: boolean;
  onOpen: () => void;
  /** Left out for a hit from another device: its screenshots are not here. */
  onAround?: () => void;
  /** Left out when the search already looks at this day only. */
  onDay?: () => void;
}) {
  const { t } = useTranslation();
  const [imgFailed, setImgFailed] = useState(false);
  const { screenshotPath, fromThisDevice } = hit;

  return (
    <article
      className={`${styles.hit} ${focused ? styles.hitFocused : ""}`}
      data-session={hit.sessionId}
    >
      <button type="button" className={styles.hitMain} onClick={onOpen}>
        <div className={styles.hitThumbWrap}>
          {screenshotPath !== null && !imgFailed ? (
            // onError 是加载失败兜底(截图已被保留策略清理),不是交互事件
            // eslint-disable-next-line jsx-a11y/no-noninteractive-element-interactions
            <img
              className={styles.hitThumb}
              src={convertFileSrc(screenshotPath)}
              alt=""
              loading="lazy"
              onError={() => setImgFailed(true)}
            />
          ) : (
            <div
              className={styles.hitThumbMissing}
              title={t(fromThisDevice ? "search.imageGone" : "search.otherDevice.label")}
            >
              {fromThisDevice ? (
                <ImageOff size={18} strokeWidth={1.6} />
              ) : (
                <MonitorSmartphone size={18} strokeWidth={1.6} />
              )}
            </div>
          )}
        </div>
        <div className={styles.hitBody}>
          <div className={styles.hitHead}>
            <AppIcon processName={hit.appProcess} fallbackColor="#8a8f98" size={16} />
            <span className={styles.hitApp}>
              {displayAppName(hit.appProcess)}
              {hit.windowTitle ? ` · ${hit.windowTitle}` : ""}
            </span>
            {fromThisDevice ? null : (
              <span className={styles.hitDevice}>{t("search.otherDevice.label")}</span>
            )}
            <span className={styles.hitTime}>
              {fmtTs(hit.startedAt)} – {clockOf(hit.endedAt)}
            </span>
          </div>
          <p className={styles.hitSnippet}>
            <Highlight text={hit.snippet} words={words} />
          </p>
        </div>
      </button>
      {onAround || onDay ? (
        <div className={styles.hitActions}>
          {onAround ? (
            <button type="button" className={styles.hitAction} onClick={onAround}>
              {t("search.hit.around")}
            </button>
          ) : null}
          {onDay ? (
            <button type="button" className={styles.hitAction} onClick={onDay}>
              {t("search.hit.onlyDay")}
            </button>
          ) : null}
        </div>
      ) : null}
    </article>
  );
}
