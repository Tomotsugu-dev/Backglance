import { useEffect, useRef, useState } from "react";
import { createPortal } from "react-dom";
import { useTranslation } from "react-i18next";
import { convertFileSrc } from "@tauri-apps/api/core";
import { ImageOff, Loader2, Search, SearchX, ZoomIn, ZoomOut } from "lucide-react";
import {
  api,
  type DayStrip,
  type HistoryFilter,
  type HitMark,
  type MemorySearchHit,
  type Shot,
} from "../../api/hindsight";
import { Button } from "../../components/Button/Button";
import { EmptyHint } from "../../components/EmptyHint/EmptyHint";
import {
  MemoryOffState,
  MemoryUpgradingCard,
} from "../../components/MemoryStatusNotice/MemoryPageState";
import { TextInput } from "../../components/TextInput/TextInput";
import { logError } from "../../lib/logger";
import { useCategories } from "../../state/categories";
import { useMemoryStatus } from "../../state/memoryStatus";
import { displayAppName } from "../../utils/displayName";
import {
  NO_FILTER,
  aroundClock,
  dayOf,
  filterOptions,
  hitDays,
  isFiltered,
  isoDay,
  parseDay,
  type DayRange,
} from "./browse";
import { BrowseView } from "./BrowseView";
import { FilterBar, RangeMenu } from "./FilterBar";
import { HitMap } from "./HitMap";
import styles from "./SearchPage.module.css";

/** 每页条数；"加载更多"按此步长追加。 */
const PAGE_SIZE = 30;
/** 输入防抖:本地 FTS 毫秒级,300ms 足够把连续击键合并成一次查询。 */
const DEBOUNCE_MS = 300;

/** RFC3339 → "MM-DD HH:mm"(本地时区)。 */
function fmtTs(ts: string): string {
  const d = new Date(ts);
  if (Number.isNaN(d.getTime())) return ts;
  const p = (n: number): string => String(n).padStart(2, "0");
  return `${p(d.getMonth() + 1)}-${p(d.getDate())} ${p(d.getHours())}:${p(d.getMinutes())}`;
}

/** 只取 "HH:mm"(同日范围的结束端不重复日期)。 */
function fmtHm(ts: string): string {
  const d = new Date(ts);
  if (Number.isNaN(d.getTime())) return ts;
  const p = (n: number): string => String(n).padStart(2, "0");
  return `${p(d.getHours())}:${p(d.getMinutes())}`;
}

/** snippet 里把命中词标成 <mark>。多词 alternation 一次 split,奇数段即命中。 */
function Highlight({ text, words }: { text: string; words: string[] }) {
  const escaped = words
    .filter((w) => w.length > 0)
    .map((w) => w.replace(/[.*+?^${}()|[\]\\]/g, "\\$&"));
  if (escaped.length === 0) return <>{text}</>;
  const re = new RegExp(`(${escaped.join("|")})`, "gi");
  const parts = text.split(re);
  return (
    <>
      {parts.map((part, i) =>
        i % 2 === 1 ? (
          <mark key={i} className={styles.mark}>
            {part}
          </mark>
        ) : (
          <span key={i}>{part}</span>
        ),
      )}
    </>
  );
}

/**
 * 屏幕记忆搜索页:搜索截图 OCR 后的屏幕文字,命中定位到会话时间与具体截图。
 * 数据链路:text_sessions_fts(trigram)→ 会话时间范围 → session_lines 首现帧。
 * 截图受保留策略约束,文件可能已被清理——缩略图/大图都做缺图兜底。
 */
export default function SearchPage() {
  const { t } = useTranslation();
  const memory = useMemoryStatus();
  const [query, setQuery] = useState("");
  const [hits, setHits] = useState<MemorySearchHit[]>([]);
  const [total, setTotal] = useState(0);
  const [searching, setSearching] = useState(false);
  const [loadingMore, setLoadingMore] = useState(false);
  const [error, setError] = useState<string | null>(null);
  /** The picture open in the viewer; null when it is closed. */
  const [viewer, setViewer] = useState<
    { kind: "hit"; hit: MemorySearchHit } | { kind: "shot"; shot: Shot } | null
  >(null);
  // Browsing by time. Kept here, so typing a word and clearing it comes back to the same day
  const today = isoDay(new Date());
  const [day, setDay] = useState(today);
  const [filter, setFilter] = useState<HistoryFilter>(NO_FILTER);
  // Keyword search: the days it looks in (null is every day), where all its hits are, and the
  // strips of the days that have them
  const [range, setRange] = useState<DayRange | null>(null);
  const [marks, setMarks] = useState<HitMark[]>([]);
  const [strips, setStrips] = useState<DayStrip[] | null>(null);
  /** The hit picked on the hit map, outlined in the list. */
  const [focused, setFocused] = useState<number | null>(null);
  /** The hit to scroll to once its card is in the list. */
  const [scrollTo, setScrollTo] = useState<number | null>(null);
  const { categories } = useCategories();
  /** 竞态防护:只采纳最后一次发出的查询的结果 */
  const seqRef = useRef(0);

  const words = query.trim().split(/\s+/).filter(Boolean);

  // 输入防抖自动搜;query 清空立即复位
  useEffect(() => {
    const trimmed = query.trim();
    const seq = ++seqRef.current;
    setFocused(null);
    if (trimmed.length === 0) {
      setHits([]);
      setTotal(0);
      setMarks([]);
      setSearching(false);
      setError(null);
      return;
    }
    setSearching(true);
    const timer = setTimeout(() => {
      api
        .memorySearch(trimmed, PAGE_SIZE, 0, range?.from, range?.to, filter)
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
  }, [query, range, filter]);

  // The strips under the hit dots. Only the days that have hits are drawn
  const stripDays = hitDays(marks).join(",");
  useEffect(() => {
    if (!stripDays) return;
    let alive = true;
    Promise.all(stripDays.split(",").map((d) => api.getDayStrips(d, d)))
      .then((found) => {
        if (alive) setStrips(found.flat());
      })
      .catch((e) => logError("search.hitStrips", e));
    return () => {
      alive = false;
    };
  }, [stripDays]);

  // Scrolls to a hit picked on the hit map once its card is drawn
  useEffect(() => {
    if (scrollTo === null) return;
    const card = document.querySelector(`[data-session="${scrollTo}"]`);
    if (!card) return;
    card.scrollIntoView({ behavior: "smooth", block: "center" });
    setScrollTo(null);
  }, [scrollTo, hits]);

  /** Adds `count` more hits to the list. */
  const loadMore = async (count = PAGE_SIZE) => {
    const seq = seqRef.current; // 不递增:追加页属于当前查询
    setLoadingMore(true);
    try {
      const resp = await api.memorySearch(
        query.trim(),
        count,
        hits.length,
        range?.from,
        range?.to,
        filter,
      );
      if (seqRef.current !== seq) return;
      // 常驻 OCR 在持续插入新会话,offset 窗口会漂移——按 sessionId 去重,
      // 防止"加载更多"重复条目(也避免 React key 冲突)
      setHits((prev) => {
        const seen = new Set(prev.map((h) => h.sessionId));
        return [...prev, ...resp.hits.filter((h) => !seen.has(h.sessionId))];
      });
      setTotal(resp.total);
    } catch (e) {
      if (seqRef.current === seq) logError("search.loadMore", e);
    } finally {
      if (seqRef.current === seq) setLoadingMore(false);
    }
  };

  /** Shows a hit picked on the hit map, loading the list down to it first. */
  const jumpTo = (sessionId: number) => {
    setFocused(sessionId);
    setScrollTo(sessionId);
    const index = marks.findIndex((m) => m.sessionId === sessionId);
    if (index >= hits.length) void loadMore(index + 1 - hits.length + PAGE_SIZE);
  };

  /** Leaves the keyword search for the screenshots around a hit. */
  const lookAround = (hit: MemorySearchHit) => {
    setDay(dayOf(hit.startedTs));
    setFilter({ ...filter, clock: aroundClock(hit.startedTs, hit.endedTs) });
    setQuery("");
  };

  const { apps, categoryIds } = filterOptions(
    strips ?? [],
    filter,
    categories.map((c) => c.id),
  );
  const rangeDays = range
    ? Math.round((parseDay(range.to).getTime() - parseDay(range.from).getTime()) / 86400000) + 1
    : null;

  // Esc 关闭大图
  useEffect(() => {
    if (!viewer) return;
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape") setViewer(null);
    };
    document.addEventListener("keydown", onKey);
    return () => document.removeEventListener("keydown", onKey);
  }, [viewer]);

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
          filter={filter}
          onFilter={setFilter}
          onOpen={(shot) => setViewer({ kind: "shot", shot })}
        />
      ) : (
        <>
          <FilterBar
            date={<RangeMenu range={range} today={today} onRange={setRange} />}
            filter={filter}
            onFilter={setFilter}
            apps={apps}
            categoryIds={categoryIds}
          />

          {marks.length > 0 && !error ? (
            <HitMap
              marks={marks}
              strips={strips}
              filter={filter}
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
          {showEmpty && (isFiltered(filter) || range) ? (
            <Button
              variant="outline"
              size="sm"
              className={styles.loadMoreBtn}
              onClick={() => {
                setFilter(NO_FILTER);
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
                onOpen={() => setViewer({ kind: "hit", hit: h })}
                onAround={() => lookAround(h)}
                onDay={
                  range && range.from === range.to
                    ? undefined
                    : () => {
                        const d = dayOf(h.startedTs);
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
        <Viewer
          path={viewer.hit.framePath}
          meta={[
            viewer.hit.app,
            viewer.hit.title,
            fmtTs(viewer.hit.frameTs ?? viewer.hit.startedTs),
          ]}
          hit={{ sessionId: viewer.hit.sessionId, words }}
          onClose={() => setViewer(null)}
        />
      )}
      {viewer?.kind === "shot" && (
        <Viewer
          path={viewer.shot.path}
          meta={[displayAppName(viewer.shot.displayName), viewer.shot.title, fmtTs(viewer.shot.ts)]}
          onClose={() => setViewer(null)}
        />
      )}
    </div>
  );
}

/** 缩放范围与步进(滚轮/按钮共用)。 */
const ZOOM_MIN = 1;
const ZOOM_MAX = 8;
const ZOOM_STEP = 1.25;

/**
 * 截图大图预览:滚轮/按钮缩放、拖拽平移、双击复位。
 * For a search hit it also OCRs the picture on opening and boxes the matched lines, and shows
 * the recognized text when the picture is gone. A screenshot from browsing shows only a notice
 * then.
 */
function Viewer({
  path,
  meta,
  hit,
  onClose,
}: {
  /** null when there is no picture. */
  path: string | null;
  /** App, window title and time. Empty parts are left out. */
  meta: string[];
  hit?: { sessionId: number; words: string[] };
  onClose: () => void;
}) {
  const { t } = useTranslation();
  const [zoom, setZoom] = useState(1);
  const [pan, setPan] = useState({ x: 0, y: 0 });
  const [boxes, setBoxes] = useState<[number, number, number, number][]>([]);
  const [locating, setLocating] = useState(false);
  const [dragging, setDragging] = useState(false);
  /** 大图加载失败(文件已被保留策略清理)→ 降级文字视图 */
  const [imgGone, setImgGone] = useState(false);
  const [sessionText, setSessionText] = useState<string | null>(null);
  const dragRef = useRef<{ x: number; y: number } | null>(null);
  const showText = !path || imgGone;
  const sessionId = hit?.sessionId;

  // 图不可用 → 拉会话 OCR 全文(图没了字还在)
  useEffect(() => {
    if (sessionId === undefined || !showText || sessionText !== null) return;
    let alive = true;
    api
      .memorySessionText(sessionId)
      .then((text) => {
        if (alive) setSessionText(text);
      })
      .catch((e) => logError("search.sessionText", e));
    return () => {
      alive = false;
    };
  }, [showText, sessionText, sessionId]);

  // 打开即定位命中行;组件卸载(关闭)后丢弃结果
  useEffect(() => {
    if (!hit || !path) return;
    let alive = true;
    setLocating(true);
    api
      .memoryLocate(path, hit.words)
      .then((b) => {
        if (alive) setBoxes(b);
      })
      .catch((e) => logError("search.locate", e))
      .finally(() => {
        if (alive) setLocating(false);
      });
    return () => {
      alive = false;
    };
    // words 随输入框变化,但 viewer 打开期间应按打开时的词定位——只跟 path
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [path]);

  const clampZoom = (z: number) => Math.min(ZOOM_MAX, Math.max(ZOOM_MIN, z));
  const applyZoom = (factor: number) => {
    setZoom((z) => {
      const next = clampZoom(z * factor);
      if (next === ZOOM_MIN) setPan({ x: 0, y: 0 });
      return next;
    });
  };
  const reset = () => {
    setZoom(1);
    setPan({ x: 0, y: 0 });
  };

  return createPortal(
    <div className={styles.viewerBackdrop} onMouseDown={onClose} role="presentation">
      <div
        className={styles.viewerBody}
        role="presentation"
        onMouseDown={(e) => e.stopPropagation()}
        onWheel={(e) => applyZoom(e.deltaY < 0 ? ZOOM_STEP : 1 / ZOOM_STEP)}
      >
        {!showText ? (
          <div
            className={`${styles.viewerCanvas} ${zoom > 1 ? styles.viewerCanvasPannable : ""}`}
            role="presentation"
            onPointerDown={(e) => {
              if (zoom <= 1) return;
              e.preventDefault();
              // 指针捕获:光标拖出画布甚至窗口,手势也不断
              e.currentTarget.setPointerCapture(e.pointerId);
              dragRef.current = { x: e.clientX - pan.x, y: e.clientY - pan.y };
              setDragging(true);
            }}
            onPointerMove={(e) => {
              if (!dragRef.current) return;
              setPan({ x: e.clientX - dragRef.current.x, y: e.clientY - dragRef.current.y });
            }}
            onPointerUp={(e) => {
              dragRef.current = null;
              setDragging(false);
              e.currentTarget.releasePointerCapture(e.pointerId);
            }}
            onPointerCancel={() => {
              dragRef.current = null;
              setDragging(false);
            }}
            onDoubleClick={reset}
          >
            <div
              className={styles.viewerTransform}
              style={
                {
                  transform: `translate(${pan.x}px, ${pan.y}px) scale(${zoom})`,
                  transition: dragging ? "none" : undefined,
                  // 高亮框线宽用它做反向补偿:图放大 8x 时线仍是视觉 1.5px
                  "--viewer-zoom": zoom,
                } as React.CSSProperties
              }
            >
              {/* onError 是缺图降级(文件被保留策略清理),不是交互事件 */}
              {/* eslint-disable-next-line jsx-a11y/no-noninteractive-element-interactions */}
              <img
                className={styles.viewerImg}
                src={convertFileSrc(path)}
                alt={t("search.viewerAlt")}
                draggable={false}
                onError={() => setImgGone(true)}
              />
              {boxes.map((b, i) => (
                <div
                  key={i}
                  className={styles.viewerMark}
                  style={{
                    left: `${b[0] * 100}%`,
                    top: `${b[1] * 100}%`,
                    width: `${b[2] * 100}%`,
                    height: `${b[3] * 100}%`,
                  }}
                />
              ))}
            </div>
          </div>
        ) : (
          <div className={styles.viewerText}>
            <p className={styles.viewerTextNotice}>
              <ImageOff size={13} strokeWidth={1.8} />
              {hit ? t("search.textFallbackNotice") : t("search.imageGone")}
            </p>
            {hit ? (
              <div className={styles.viewerTextBody}>
                {sessionText === null ? (
                  <Loader2 size={16} strokeWidth={2} className={styles.searchSpin} />
                ) : (
                  <Highlight text={sessionText} words={hit.words} />
                )}
              </div>
            ) : null}
          </div>
        )}
        <div className={styles.viewerBar}>
          <p className={styles.viewerMeta}>
            {meta.filter(Boolean).join(" · ")}
            {locating ? ` · ${t("search.locating")}` : ""}
          </p>
          {!showText ? (
            <div className={styles.viewerZoomCtl}>
              <button
                type="button"
                className={styles.viewerZoomBtn}
                onClick={() => applyZoom(1 / ZOOM_STEP)}
                aria-label={t("search.zoomOut")}
              >
                <ZoomOut size={14} strokeWidth={2} />
              </button>
              <button
                type="button"
                className={styles.viewerZoomBtn}
                onClick={reset}
                aria-label={t("search.zoomReset")}
              >
                {Math.round(zoom * 100)}%
              </button>
              <button
                type="button"
                className={styles.viewerZoomBtn}
                onClick={() => applyZoom(ZOOM_STEP)}
                aria-label={t("search.zoomIn")}
              >
                <ZoomIn size={14} strokeWidth={2} />
              </button>
            </div>
          ) : null}
        </div>
      </div>
    </div>,
    document.body,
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
  onAround: () => void;
  /** Left out when the search already looks at this day only. */
  onDay?: () => void;
}) {
  const { t } = useTranslation();
  const [imgFailed, setImgFailed] = useState(false);
  const hasImage = hit.framePath !== null && !imgFailed;

  return (
    <article
      className={`${styles.hit} ${focused ? styles.hitFocused : ""}`}
      data-session={hit.sessionId}
    >
      <button type="button" className={styles.hitMain} onClick={onOpen}>
        <div className={styles.hitThumbWrap}>
          {hasImage ? (
            // onError 是加载失败兜底(截图已被保留策略清理),不是交互事件
            // eslint-disable-next-line jsx-a11y/no-noninteractive-element-interactions
            <img
              className={styles.hitThumb}
              src={convertFileSrc(hit.framePath!)}
              alt=""
              loading="lazy"
              onError={() => setImgFailed(true)}
            />
          ) : (
            <div className={styles.hitThumbMissing} title={t("search.imageGone")}>
              <ImageOff size={18} strokeWidth={1.6} />
            </div>
          )}
        </div>
        <div className={styles.hitBody}>
          <div className={styles.hitHead}>
            <span className={styles.hitApp}>
              {hit.app}
              {hit.title ? ` · ${hit.title}` : ""}
            </span>
            <span className={styles.hitTime}>
              {fmtTs(hit.startedTs)} – {fmtHm(hit.endedTs)}
            </span>
          </div>
          <p className={styles.hitSnippet}>
            <Highlight text={hit.snippet} words={words} />
          </p>
        </div>
      </button>
      <div className={styles.hitActions}>
        <button type="button" className={styles.hitAction} onClick={onAround}>
          {t("search.hit.around")}
        </button>
        {onDay ? (
          <button type="button" className={styles.hitAction} onClick={onDay}>
            {t("search.hit.onlyDay")}
          </button>
        ) : null}
      </div>
    </article>
  );
}
