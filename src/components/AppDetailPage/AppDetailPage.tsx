import { useEffect, useMemo, type ReactNode } from "react";
import { useTranslation } from "react-i18next";
import { ArrowLeft } from "lucide-react";
import { useAppBuckets, useAppTitles } from "../../hooks/useAppDetail";
import { useInsightData, type InsightFocus } from "../../hooks/useInsightData";
import type { CardId } from "../../utils/insightCards";
import type { DateKey, InsightScope } from "../../utils/insightWindows";
import { useDurationFormatter } from "../../utils/duration";
import type { AppDetailTarget } from "../AppDetailDrawer/AppDetailDrawer";
import { WindowTitles } from "../AppDetailDrawer/WindowTitles";
import { Button } from "../Button/Button";
import { DevicePicker } from "../DevicePicker/DevicePicker";
import { cardContext, cardLabel } from "../InsightTiles/cardText";
import type { RankedItem } from "../RankedList/RankedList";
import { ScrollBox } from "../ScrollBox/ScrollBox";
import { AppList } from "./AppList";
import { AppTimeChart } from "./AppTimeChart";
import styles from "./AppDetailPage.module.css";

/** 窗口标题先列这么多行，其余折叠；看一个月时标题能有上千条 */
const TITLE_LIMIT = 50;
const VS_PREV: readonly CardId[] = ["vsPrev"];

/** 周、月里选中的那一天 */
export interface PickedDay {
  key: DateKey;
  /** 离今天几天，0 = 今天 */
  offset: number;
  /** 界面上怎么写这一天 */
  label: string;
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
  /** 这段时间（选了某天就是那天）的应用排行和合计 */
  items: RankedItem[];
  totalMinutes: number;
  /** 这段时间里所有应用合计最多的一天有多少分钟；日统计用不到 */
  busiestDay?: number;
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
  items,
  totalMinutes,
  busiestDay = 0,
  day = null,
  onPickDay,
  onPickApp,
  onClose,
}: AppDetailPageProps) {
  const { t } = useTranslation();
  const fmtHM = useDurationFormatter();

  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape" && !e.defaultPrevented && !escTaken()) onClose();
    };
    document.addEventListener("keydown", onKey);
    return () => document.removeEventListener("keydown", onKey);
  }, [onClose]);

  // 换到没用过这个应用的日期时，名单末尾仍然留着它
  const listed = items.find((i) => i.id === app.groupId);
  const shown = useMemo<RankedItem[]>(
    () =>
      listed
        ? items
        : [
            ...items,
            {
              id: app.groupId,
              name: app.name,
              subtitle: app.categoryLabel,
              color: app.color,
              minutes: 0,
              iconProcess: app.iconProcess,
            },
          ],
    [items, listed, app],
  );
  const minutes = listed?.minutes ?? 0;
  const color = listed?.color ?? app.color;
  const category = listed?.subtitle ?? app.categoryLabel;

  const chartScope = scope === "today" ? "day" : scope;
  const { value: buckets } = useAppBuckets(chartScope, offset, app.groupId, deviceId);
  const { value: titles } = useAppTitles(
    day ? "day" : chartScope,
    day ? day.offset : offset,
    app.groupId,
    deviceId,
  );

  // 选了某天就拿那天和它前一天比
  const focus: InsightFocus = {
    kind: "app",
    groupId: app.groupId,
    categoryId: listed?.categoryId ?? "",
  };
  const compareScope = day ? "today" : scope;
  const { windows, values, now } = useInsightData({
    scope: compareScope,
    offset: day ? day.offset : offset,
    mode: "same",
    cards: VS_PREV,
    focus,
  });
  const vsPrev = values.vsPrev;
  const versus =
    minutes > 0 && vsPrev?.kind === "delta"
      ? t("appDetail.versus", {
          label: cardLabel(
            t,
            "vsPrev",
            cardContext(compareScope, "same", windows, now, focus),
            vsPrev,
            fmtHM,
          ),
          delta:
            vsPrev.minutes === 0
              ? t("components.insightCards.flat")
              : `${vsPrev.minutes > 0 ? "+" : "−"}${fmtHM(Math.abs(vsPrev.minutes))}`,
        })
      : null;

  const hasTitles = titles !== null && titles.titles.some((r) => r.title !== "" || r.host !== null);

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

      <section className={styles.card} data-part="card">
        <AppList
          items={shown}
          totalMinutes={totalMinutes}
          currentId={app.groupId}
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
              <span className={styles.total}>{fmtHM(minutes)}</span>
              <span className={styles.versus}>
                {[day?.label, versus].filter(Boolean).join(" · ")}
              </span>
            </div>
          </div>

          <AppTimeChart
            scope={scope}
            buckets={buckets ?? []}
            color={color}
            busiestDay={busiestDay}
            selectedKey={day?.key ?? null}
            onSelectDay={(key) => onPickDay?.(key === day?.key ? null : key)}
          />

          <ScrollBox
            // 换应用、换范围时从头看起
            key={`${app.groupId}|${scope}|${offset}|${day?.key ?? ""}|${deviceId ?? ""}`}
            fill
          >
            {titles === null ? null : hasTitles ? (
              <WindowTitles
                app={{ ...app, color }}
                titles={titles.titles}
                isBrowser={titles.isBrowser}
                limit={TITLE_LIMIT}
                look="page"
                headExtra={
                  day && (
                    <>
                      <span>{day.label}</span>
                      <button type="button" onClick={() => onPickDay?.(null)}>
                        {t(scope === "week" ? "appDetail.wholeWeek" : "appDetail.wholeMonth")}
                      </button>
                    </>
                  )
                }
              />
            ) : (
              <div className={styles.empty}>
                <p>{t(minutes > 0 ? "appDetail.noTitles" : "appDetail.notUsed")}</p>
                {day && (
                  <button type="button" onClick={() => onPickDay?.(null)}>
                    {t(scope === "week" ? "appDetail.wholeWeek" : "appDetail.wholeMonth")}
                  </button>
                )}
              </div>
            )}
          </ScrollBox>
        </div>
      </section>
    </div>
  );
}
