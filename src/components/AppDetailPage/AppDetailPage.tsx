import { useCallback, useEffect, useMemo, useRef, useState, type ReactNode } from "react";
import { useTranslation } from "react-i18next";
import { ArrowLeft } from "lucide-react";
import { forgetAppQueries } from "../../hooks/insightQueries";
import { forgetAppDetails, useAppBuckets, useAppTitles } from "../../hooks/useAppDetail";
import { useInsightData, type InsightFocus } from "../../hooks/useInsightData";
import { refreshLive } from "../../state/liveClock";
import type { CardId } from "../../utils/insightCards";
import { dateKey, daysBetween, type DateKey, type InsightScope } from "../../utils/insightWindows";
import { useDurationFormatter } from "../../utils/duration";
import type { AppDetailTarget } from "../AppDetailDrawer/AppDetailDrawer";
import { WindowTitles } from "../AppDetailDrawer/WindowTitles";
import {
  isBySite,
  pickBuckets,
  pickExists,
  pickSecs,
  type WindowPick,
} from "../AppDetailDrawer/windowPick";
import { Button } from "../Button/Button";
import { DevicePicker } from "../DevicePicker/DevicePicker";
import { cardContext, cardLabel } from "../InsightTiles/cardText";
import type { RankedItem } from "../RankedList/RankedList";
import { ScrollBox } from "../ScrollBox/ScrollBox";
import { AppList } from "./AppList";
import { AppTimeChart, type ChartPart } from "./AppTimeChart";
import { emptyBuckets, shownMinutes } from "./chartScale";
import { PickedLine } from "./PickedLine";
import styles from "./AppDetailPage.module.css";

/** 窗口标题先列这么多行，其余折叠；看一个月时标题能有上千条 */
const TITLE_LIMIT = 50;
const VS_PREV: readonly CardId[] = ["vsPrev"];

/** 周、月里选中的那一天 */
export interface PickedDay {
  key: DateKey;
  /** 界面上怎么写这一天 */
  label: string;
}

/** 这段时间（选了某天就是那天）的应用排行和合计 */
export interface PeriodApps {
  items: RankedItem[];
  totalMinutes: number;
}

interface AppDetailPageProps {
  app: AppDetailTarget;
  scope: InsightScope;
  offset: number;
  deviceId?: string;
  /** 从哪一页来的，写在返回按钮上 */
  from: string;
  /** 看的是哪一天、哪一周、哪个月 */
  period: string;
  /** 换日期的三个按钮 */
  periodNav: ReactNode;
  apps: PeriodApps;
  /** `apps` 就是现在这段时间的；false = 还没查到，手上的是空的或上一段时间的 */
  ready: boolean;
  /** `apps` 没查到，而且是因为查询出错了 */
  failed: boolean;
  /** 这段时间里所有应用合计最多的一格（日统计是小时，周、月是天）有多少分钟 */
  busiest: number;
  markedHour?: number | null;
  day?: PickedDay | null;
  /** null = 回到整段 */
  onPickDay?: (key: DateKey | null) => void;
  onPickApp: (item: RankedItem) => void;
  onClose: () => void;
}

/** 有菜单或对话框开着时，Esc 归它们用 */
function escTaken(): boolean {
  return document.querySelector('[aria-haspopup][aria-expanded="true"], [role="dialog"]') !== null;
}

/** 没查到新的之前，先留着上一次查到的。`stale` = 手上的是上一段时间的 */
function useLastReady<T>(
  value: T,
  ready: boolean,
  key: string,
): { value: T | null; stale: boolean } {
  const last = useRef<{ key: string; value: T } | null>(null);
  useEffect(() => {
    if (ready) last.current = { key, value };
  }, [ready, key, value]);
  if (ready) return { value, stale: false };
  return { value: last.current?.value ?? null, stale: last.current?.key !== key };
}

/**
 * 一个应用的页面：左边是应用名单，右边是这个应用的合计、时间图、窗口或网站。
 *
 * 日、周、月统计共用。页面本身不滚动，名单和右边各自滚动，所以返回和换应用一直在手边。
 */
export function AppDetailPage({
  app,
  scope,
  offset,
  deviceId,
  from,
  period,
  periodNav,
  apps,
  ready,
  failed,
  busiest,
  markedHour = null,
  day = null,
  onPickDay,
  onPickApp,
  onClose,
}: AppDetailPageProps) {
  const { t } = useTranslation();
  const fmtHM = useDurationFormatter();

  // 点中的窗口。换应用就清掉；换日期先留着，新的列表里没有它再清掉。
  // 记着是哪个应用的：刚换应用、下面的清除还没跑的那一次渲染里，也不能算到新的应用头上
  const [picked, setPicked] = useState<{ groupId: string; pick: WindowPick } | null>(null);
  useEffect(() => setPicked(null), [app.groupId]);
  const cardRef = useRef<HTMLElement>(null);
  const onPick = useCallback(
    (next: WindowPick | null) => {
      // 取消以后焦点回到那一行，键盘接着往下走，不用从头来
      const row = cardRef.current?.querySelector<HTMLElement>("[data-picked] [aria-pressed]");
      if (next === null) row?.focus({ preventScroll: true });
      setPicked(next && { groupId: app.groupId, pick: next });
    },
    [app.groupId],
  );

  // 每次打开都重新查：关着的时候可能又用了一会儿，也可能刚从别的设备同步过。
  // 必须写在下面几个查询的前面，effect 按先后执行
  useEffect(() => {
    forgetAppDetails();
    forgetAppQueries();
  }, []);
  // 换应用、选某天时，新的那部分是现查的；别的也一起重查，几处数字才是同一刻的
  useEffect(() => refreshLive(), [app.groupId, day?.key]);

  // 离今天几天在这里现算：过零点时这一页可能比统计页先知道，用它传来的就会查成另一天
  const dayOffset = day ? daysBetween(dateKey(new Date()), day.key) : null;
  const chartScope = scope === "today" ? "day" : scope;
  const bars = useAppBuckets(chartScope, offset, app.groupId, deviceId);
  const loaded = bars.value;
  const buckets = loaded ?? emptyBuckets(scope, offset, new Date());
  const { value: titles, failed: titlesFailed } = useAppTitles(
    day ? "day" : chartScope,
    dayOffset ?? offset,
    app.groupId,
    deviceId,
  );
  const wanted = picked?.groupId === app.groupId ? picked.pick : null;
  const gone = wanted !== null && titles !== null && !pickExists(titles.titles, wanted, app.name);
  const pick = gone ? null : wanted;
  useEffect(() => {
    if (gone) setPicked(null);
  }, [gone]);
  // 选了某天时，列表只有那天的，图还是整周、整月：另外拿整段的那份来画
  const whole = useAppTitles(chartScope, offset, day && pick ? app.groupId : null, deviceId);
  const chartTitles = day ? whole.value : titles;
  const bySite = titles !== null && isBySite(titles.titles);
  const pickKind = pick?.title === undefined ? "site" : bySite ? "page" : "window";
  const part = useMemo<ChartPart | null>(
    () =>
      pick && {
        kind: pickKind,
        secs: chartTitles && pickBuckets(chartTitles.titles, pick, app.name),
      },
    [pick, pickKind, chartTitles, app.name],
  );

  // Esc 先退回整个应用，再退出这一页
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (e.key !== "Escape" || e.defaultPrevented || escTaken()) return;
      e.preventDefault();
      if (pick) onPick(null);
      else onClose();
    };
    document.addEventListener("keydown", onKey);
    return () => document.removeEventListener("keydown", onKey);
  }, [pick, onPick, onClose]);

  // 所有应用的合计比柱子晚回来时，先拿这个应用最高的一格当尺子，免得每条都顶满
  const tallest = Math.max(busiest, ...buckets.map((b) => b.secs / 60));

  const periodKey = `${scope}|${offset}|${day?.key ?? ""}|${deviceId ?? ""}`;
  const { value: known, stale } = useLastReady(apps, ready, periodKey);
  const listed = stale ? undefined : known?.items.find((i) => i.id === app.groupId);
  // 用时少于半分钟的应用不在排行里，但柱子里有它：排行里没有时按柱子算，几处数字才一样
  const usedSecs =
    loaded === null
      ? null
      : loaded.reduce((sum, b) => (day && b.key !== day.key ? sum : sum + b.secs), 0);
  const minutes = listed?.minutes ?? (usedSecs === null ? null : shownMinutes(usedSecs));
  const unused = minutes === 0 && ready;
  const color = listed?.color ?? app.color;
  const category = listed?.subtitle ?? app.categoryLabel;

  // 换到没用过这个应用的日期时，名单末尾仍然留着它
  const items = useMemo<RankedItem[]>(() => {
    const all = known?.items ?? [];
    if (all.some((i) => i.id === app.groupId)) return all;
    const self: RankedItem = {
      id: app.groupId,
      name: app.name,
      subtitle: app.categoryLabel,
      color: app.color,
      minutes: minutes ?? 0,
      iconProcess: app.iconProcess,
    };
    return [...all, self];
  }, [known, app, minutes]);

  // 选了某天就拿那天和它前一天比
  const focus: InsightFocus = {
    kind: "app",
    groupId: app.groupId,
    categoryId: listed?.categoryId ?? "",
  };
  const compareScope = day ? "today" : scope;
  const { windows, values, now } = useInsightData({
    scope: compareScope,
    offset: dayOffset ?? offset,
    mode: "same",
    cards: VS_PREV,
    focus,
    onLiveClock: true,
  });
  const vsPrev = values.vsPrev;
  // 上一期一点没用过时，差值就是合计本身，再写一遍没有意义
  const versus =
    minutes && vsPrev?.kind === "delta" && vsPrev.minutes !== 0 && vsPrev.minutes < minutes
      ? t(vsPrev.minutes > 0 ? "appDetail.versusMore" : "appDetail.versusLess", {
          label: cardLabel(
            t,
            "vsPrev",
            cardContext(compareScope, "same", windows, now, focus),
            vsPrev,
            fmtHM,
          ),
          delta: fmtHM(Math.abs(vsPrev.minutes)),
        })
      : null;

  // 忽略掉最后一个窗口后列表会空，但「撤销」还在里面，所以这一段时间里有过标题就一直留着
  const listKey = `${app.groupId}|${periodKey}`;
  const titledKey = useRef<string | null>(null);
  // 全都没有标题时也列出来：点了看得到是什么时候用的
  if (titles && titles.titles.length > 0) titledKey.current = listKey;
  const hasTitles = titledKey.current === listKey;

  return (
    // data-keeps-bar-selection：周、月里选中的那天在这一页里一直有效，点别处不清掉
    <div className={styles.page} data-keeps-bar-selection>
      <header className={styles.top}>
        <Button
          size="lg"
          icon={ArrowLeft}
          className={styles.back}
          aria-label={t("appDetail.back", { page: from })}
          onClick={onClose}
        >
          {from}
        </Button>
        <span className={styles.period}>{period}</span>
        <DevicePicker />
        {periodNav}
      </header>

      <section ref={cardRef} className={styles.card} data-part="card">
        <AppList
          items={items}
          title={day?.label ?? t("appDetail.apps")}
          // 只用了几十秒的一天，合计四舍五入是 0，下面却写着 1 分钟
          totalMinutes={known && Math.max(known.totalMinutes, stale ? 0 : (minutes ?? 0))}
          stale={stale}
          currentId={app.groupId}
          periodKey={periodKey}
          onPick={onPickApp}
        />

        <div className={styles.detail}>
          <div className={styles.answer}>
            <div className={styles.nameRow}>
              <h1 className={styles.name}>{app.name}</h1>
              {category && (
                <span className={styles.category}>
                  <span className={styles.dot} style={{ background: color }} aria-hidden />
                  {category}
                </span>
              )}
            </div>
            <div className={styles.totalRow}>
              <span className={styles.total}>{minutes === null ? "—" : fmtHM(minutes)}</span>
              {day && <span className={styles.when}>{day.label}</span>}
              {day && (
                <button type="button" className={styles.whole} onClick={() => onPickDay?.(null)}>
                  {t(scope === "week" ? "appDetail.wholeWeek" : "appDetail.wholeMonth")}
                </button>
              )}
            </div>
            {/* 这一行一直占着位置，点窗口前后下面的图不动 */}
            {pick !== null && titles !== null ? (
              <PickedLine
                pick={pick}
                kind={pickKind}
                color={color}
                secs={pickSecs(titles.titles, pick, app.name)}
                appSecs={usedSecs}
                onPick={onPick}
              />
            ) : (
              <p className={styles.versus}>
                {pick === null && (unused ? t("appDetail.notUsed") : versus)}
              </p>
            )}
          </div>

          <AppTimeChart
            scope={scope}
            buckets={buckets}
            loading={loaded === null}
            color={color}
            busiest={tallest}
            markedHour={markedHour}
            selectedKey={day?.key ?? null}
            onSelectDay={(key) => onPickDay?.(key === day?.key ? null : key)}
            part={part}
          />

          <ScrollBox
            // 换应用、换范围时从头看起
            key={listKey}
            fill
          >
            {/* 一直有这一层：ScrollBox 看着它的高度，标题查到以后才知道下面还能滚 */}
            <div>
              {(titlesFailed || whole.failed || bars.failed || failed) && (
                <p className={styles.note} role="status">
                  {t("appDetail.failed")}
                </p>
              )}
              {titles === null ? (
                !titlesFailed && <p className={styles.note}>{t("appDetail.loading")}</p>
              ) : hasTitles ? (
                <WindowTitles
                  app={{ ...app, color }}
                  titles={titles.titles}
                  isBrowser={titles.isBrowser}
                  limit={TITLE_LIMIT}
                  look="page"
                  pick={pick}
                  onPick={titles.titles.length > 0 ? onPick : undefined}
                />
              ) : unused || minutes === null ? null : (
                <p className={styles.note}>{t("appDetail.noTitles")}</p>
              )}
            </div>
          </ScrollBox>
        </div>
      </section>
    </div>
  );
}
