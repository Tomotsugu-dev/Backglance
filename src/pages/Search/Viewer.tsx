import { useEffect, useMemo, useRef, useState, type ReactNode } from "react";
import { createPortal } from "react-dom";
import { useTranslation } from "react-i18next";
import type { TFunction } from "i18next";
import { convertFileSrc } from "@tauri-apps/api/core";
import { ChevronLeft, ChevronRight, ImageOff, Loader2, X, ZoomIn, ZoomOut } from "lucide-react";
import { api, type MemorySearchHit } from "../../api/hindsight";
import { AppIcon } from "../../components/AppIcon/AppIcon";
import { logError } from "../../lib/logger";
import { displayAppName } from "../../utils/displayName";
import { clockOf, dayOf, parseDay, secondsOf } from "./browse";
import { loadDay, type DayData } from "./dayData";
import { Highlight } from "./Highlight";
import { hitDayOf, timeOfHit } from "./hitDay";
import { stepShot, titleOf, type Place } from "./stretches";
import { TimeBar, type TimeBarProps } from "./TimeBar";
import styles from "./Viewer.module.css";

/** 缩放范围与步进(滚轮/按钮共用)。 */
const ZOOM_MIN = 1;
const ZOOM_MAX = 8;
const ZOOM_STEP = 1.25;

/** Calls `onKey` for each key that is pressed while the component is shown. */
function useKeys(onKey: (e: KeyboardEvent) => void) {
  const latest = useRef(onKey);
  useEffect(() => {
    latest.current = onKey;
  });
  useEffect(() => {
    const listen = (e: KeyboardEvent) => latest.current(e);
    document.addEventListener("keydown", listen);
    return () => document.removeEventListener("keydown", listen);
  }, []);
}

/** What the enlarged view says about `place`, and the picture it shows. */
function describe(day: string, { stretch, shot }: Place, t: TFunction) {
  const [y, m, d] = day.split("-").map((s) => parseInt(s, 10));
  return {
    ts: shot?.capturedAt ?? new Date(y, m - 1, d, 0, 0, stretch.from * 60).toISOString(),
    process: shot?.appProcess ?? stretch.appProcess,
    name: shot ? displayAppName(shot.appName) : stretch.appName,
    title: shot ? titleOf(shot) : "",
    path: shot?.screenshotPath ?? null,
    gone: (
      <p className={styles.notice}>{t(shot ? "search.imageGone" : "search.browse.noShotsHere")}</p>
    ),
  };
}

/**
 * The screenshot of the page in the whole window, with the same bar of the day under it. The page
 * handles the arrow keys, here too.
 */
export function DayViewer({ onClose, ...bar }: TimeBarProps & { onClose: () => void }) {
  const { t } = useTranslation();
  const { day, stretches, place, onlyApp, onPlace } = bar;
  const prev = stepShot(stretches, place, -1);
  const next = stepShot(stretches, place, 1);

  return (
    <Frame
      {...describe(day, place, t)}
      note={onlyApp ? t("search.browse.onlyApp", { app: onlyApp }) : ""}
      onPrev={prev ? () => onPlace(prev) : undefined}
      onNext={next ? () => onPlace(next) : undefined}
      onClose={onClose}
    >
      <div className={styles.bar}>
        <TimeBar {...bar} dark />
      </div>
    </Frame>
  );
}

/** The day of a search hit, and the place of the hit in it. null until it is loaded, and for a hit
 * from another device: its screenshots are not here. */
function useHitDay(hit: MemorySearchHit) {
  const { fromThisDevice } = hit;
  const day = dayOf(timeOfHit(hit));
  const [data, setData] = useState<DayData | null>(null);

  useEffect(() => {
    if (!fromThisDevice) return;
    let alive = true;
    loadDay(day)
      .then((found) => {
        if (alive) setData(found);
      })
      .catch((e) => logError("search.hitDay", e));
    return () => {
      alive = false;
    };
  }, [day, fromThisDevice]);

  return useMemo(() => (data ? hitDayOf(data, hit) : null), [data, hit]);
}

/**
 * The screenshot of a search hit, with the bar of its day under it. It is read again on opening, to
 * box the lines that match. When there is no picture, the recognized text is shown. From here the
 * user can go through the other screenshots of the day.
 */
export function HitViewer({
  hit,
  words,
  onClose,
}: {
  hit: MemorySearchHit;
  /** The words that were searched for. */
  words: string[];
  onClose: () => void;
}) {
  const { t } = useTranslation();
  const [boxes, setBoxes] = useState<[number, number, number, number][]>([]);
  const [locating, setLocating] = useState(false);
  const path = hit.screenshotPath;
  const around = useHitDay(hit);
  /** Where the user went from the hit. */
  const [moved, setMoved] = useState<Place | null>(null);
  const place = moved ?? around?.hit ?? null;
  const prev = around && place ? stepShot(around.stretches, place, -1) : null;
  const next = around && place ? stepShot(around.stretches, place, 1) : null;
  const elsewhere = around && place && place.shot !== around.hit.shot ? place : null;

  useKeys((e) => {
    if (e.altKey || e.ctrlKey || e.metaKey || e.shiftKey) return;
    const to = e.key === "ArrowLeft" ? prev : e.key === "ArrowRight" ? next : null;
    if (!to) return;
    e.preventDefault();
    setMoved(to);
  });

  // 打开即定位命中行;组件卸载(关闭)后丢弃结果
  useEffect(() => {
    if (!path) return;
    let alive = true;
    setLocating(true);
    api
      .memoryLocate(path, words)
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

  const shown =
    around && elsewhere
      ? { ...describe(around.day, elsewhere, t), note: "" }
      : {
          ts: timeOfHit(hit),
          process: hit.appProcess,
          name: displayAppName(hit.appProcess),
          title: hit.windowTitle,
          note: locating ? t("search.locating") : "",
          path,
          boxes,
          gone: <HitText hit={hit} words={words} />,
        };
  return (
    <Frame
      {...shown}
      onPrev={prev ? () => setMoved(prev) : undefined}
      onNext={next ? () => setMoved(next) : undefined}
      onClose={onClose}
    >
      {hit.fromThisDevice ? (
        <div className={styles.bar}>
          {around && place ? (
            <TimeBar {...around} place={place} onlyApp={null} onPlace={setMoved} dark />
          ) : null}
        </div>
      ) : null}
    </Frame>
  );
}

/** What was recognized on the screen, for a hit without a picture. */
function HitText({ hit, words }: { hit: MemorySearchHit; words: string[] }) {
  const { t } = useTranslation();
  const [text, setText] = useState<string | null>(null);

  useEffect(() => {
    let alive = true;
    api
      .memorySessionText(hit.sessionId)
      .then((found) => {
        if (alive) setText(found);
      })
      .catch((e) => logError("search.sessionText", e));
    return () => {
      alive = false;
    };
  }, [hit.sessionId]);

  return (
    <div className={styles.text}>
      <p className={styles.textNotice}>
        <ImageOff size={13} strokeWidth={1.8} />
        {t(hit.fromThisDevice ? "search.textFallbackNotice" : "search.otherDevice.notice")}
      </p>
      <div className={styles.textBody}>
        {text === null ? (
          <Loader2 size={16} strokeWidth={2} className={styles.spin} />
        ) : (
          <Highlight text={text} words={words} />
        )}
      </div>
    </div>
  );
}

/**
 * The dark screen around one screenshot: its time and a close button on top, the picture in the
 * middle, and the app, the window title and the zoom under it. 滚轮/按钮缩放、拖拽平移、双击复位。
 */
function Frame({
  ts,
  process,
  name,
  title,
  note,
  path,
  boxes = [],
  gone,
  onPrev,
  onNext,
  onClose,
  children,
}: {
  ts: string;
  process: string;
  name: string;
  title: string;
  /** Next to the title. */
  note: string;
  /** null when there is no picture. */
  path: string | null;
  /** Boxes to draw on the picture, as shares of its size: x, y, width, height. */
  boxes?: [number, number, number, number][];
  /** Shown when there is no picture, or its file is gone. */
  gone: ReactNode;
  onPrev?: () => void;
  onNext?: () => void;
  onClose: () => void;
  /** At the bottom. */
  children?: ReactNode;
}) {
  const { t, i18n } = useTranslation();
  const [zoom, setZoom] = useState(1);
  const [pan, setPan] = useState({ x: 0, y: 0 });
  const [dragging, setDragging] = useState(false);
  /** The path whose file could not be loaded: it was cleaned up. */
  const [missing, setMissing] = useState<string | null>(null);
  const dragRef = useRef<{ x: number; y: number } | null>(null);
  const showImage = path !== null && missing !== path;

  const reset = () => {
    setZoom(1);
    setPan({ x: 0, y: 0 });
  };
  useEffect(reset, [path]);

  useKeys((e) => {
    if (e.key === "Escape") onClose();
  });

  const applyZoom = (factor: number) => {
    const next = Math.min(ZOOM_MAX, Math.max(ZOOM_MIN, zoom * factor));
    setZoom(next);
    if (next === ZOOM_MIN) setPan({ x: 0, y: 0 });
  };

  const dayLabel = new Intl.DateTimeFormat(i18n.language, {
    month: "long",
    day: "numeric",
    weekday: "short",
  }).format(parseDay(dayOf(ts)));

  return createPortal(
    <div className={styles.screen} role="dialog" aria-modal aria-label={t("search.viewerAlt")}>
      <div className={styles.top} data-tauri-drag-region="deep">
        <p className={styles.when}>
          {dayLabel} · {clockOf(ts)}
          <small>:{secondsOf(ts)}</small>
        </p>
        <button
          type="button"
          className={styles.round}
          onClick={onClose}
          aria-label={t("common.close")}
        >
          <X size={18} strokeWidth={2} />
        </button>
      </div>

      <div className={styles.middle}>
        <button
          type="button"
          className={`${styles.round} ${onPrev ? "" : styles.off}`}
          onClick={onPrev}
          disabled={!onPrev}
          aria-label={t("search.viewer.prev")}
        >
          <ChevronLeft size={20} strokeWidth={2} />
        </button>
        <div className={styles.stage}>
          {showImage ? (
            <div
              className={`${styles.canvas} ${zoom > 1 ? styles.pannable : ""}`}
              role="presentation"
              onWheel={(e) => applyZoom(e.deltaY < 0 ? ZOOM_STEP : 1 / ZOOM_STEP)}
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
              onPointerUp={() => {
                dragRef.current = null;
                setDragging(false);
              }}
              onPointerCancel={() => {
                dragRef.current = null;
                setDragging(false);
              }}
              onDoubleClick={reset}
            >
              <div
                className={styles.transform}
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
                  className={styles.img}
                  src={convertFileSrc(path)}
                  alt={t("search.viewerAlt")}
                  draggable={false}
                  onError={() => setMissing(path)}
                />
                {boxes.map((b, i) => (
                  <div
                    key={i}
                    className={styles.box}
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
            gone
          )}
        </div>
        <button
          type="button"
          className={`${styles.round} ${onNext ? "" : styles.off}`}
          onClick={onNext}
          disabled={!onNext}
          aria-label={t("search.viewer.next")}
        >
          <ChevronRight size={20} strokeWidth={2} />
        </button>
      </div>

      <div className={styles.info}>
        <AppIcon processName={process} fallbackColor="#8a8f98" size={20} />
        <p className={styles.title}>{[name, title].filter(Boolean).join(" · ")}</p>
        {note ? <span className={styles.note}>{note}</span> : null}
        {showImage ? (
          <div className={styles.zoom}>
            <button
              type="button"
              className={styles.zoomBtn}
              onClick={() => applyZoom(1 / ZOOM_STEP)}
              aria-label={t("search.zoomOut")}
            >
              <ZoomOut size={14} strokeWidth={2} />
            </button>
            <button
              type="button"
              className={styles.zoomBtn}
              onClick={reset}
              aria-label={t("search.zoomReset")}
            >
              {Math.round(zoom * 100)}%
            </button>
            <button
              type="button"
              className={styles.zoomBtn}
              onClick={() => applyZoom(ZOOM_STEP)}
              aria-label={t("search.zoomIn")}
            >
              <ZoomIn size={14} strokeWidth={2} />
            </button>
          </div>
        ) : null}
      </div>

      {children}
    </div>,
    document.body,
  );
}
