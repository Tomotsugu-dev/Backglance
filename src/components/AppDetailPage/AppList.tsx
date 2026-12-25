import { useEffect, useRef, type KeyboardEvent } from "react";
import { useTranslation } from "react-i18next";
import { useDurationFormatter } from "../../utils/duration";
import { AppIcon } from "../AppIcon/AppIcon";
import type { RankedItem } from "../RankedList/RankedList";
import { ScrollBox } from "../ScrollBox/ScrollBox";
import styles from "./AppDetailPage.module.css";

interface AppListProps {
  items: RankedItem[];
  /** 名单是哪段时间的：平时写「应用」，周、月里选了某天就写那天 */
  title: string;
  /** null = 还没查到 */
  totalMinutes: number | null;
  /** 名单和用时还是上一段时间的，新的正在查 */
  stale: boolean;
  currentId: string;
  /** 看的是哪段时间；换了就把选中的应用滚回看得见的地方 */
  periodKey: string;
  onPick: (item: RankedItem) => void;
}

/** 左边的应用名单，次序和统计页的排行一样。整个名单只占一个 Tab 位，上下键换应用。 */
export function AppList({
  items,
  title,
  totalMinutes,
  stale,
  currentId,
  periodKey,
  onPick,
}: AppListProps) {
  const { t } = useTranslation();
  const fmtHM = useDurationFormatter();
  const listRef = useRef<HTMLUListElement>(null);
  const row = () => listRef.current?.querySelector<HTMLElement>('[aria-current="true"]');

  // 打开时焦点落在正在看的应用上
  useEffect(() => {
    row()?.focus({ preventScroll: true });
  }, []);
  // 换应用、换日期后名次会变，把选中的滚回来。每 30 秒的刷新不算，用户可能正在往下翻
  useEffect(() => {
    // 新的浏览器里它返回 Promise，不能当成 effect 的返回值
    if (!stale) void row()?.scrollIntoView({ block: "nearest" });
  }, [currentId, periodKey, stale]);

  const onKeyDown = (e: KeyboardEvent) => {
    const at = items.findIndex((i) => i.id === currentId);
    const to = { ArrowUp: at - 1, ArrowDown: at + 1, Home: 0, End: items.length - 1 }[e.key];
    if (to === undefined) return;
    e.preventDefault();
    if (!items[to] || to === at) return;
    onPick(items[to]);
    listRef.current?.querySelectorAll<HTMLElement>("button")[to]?.focus({ preventScroll: true });
  };

  return (
    <nav
      className={styles.apps}
      aria-label={t("appDetail.apps")}
      aria-busy={stale || undefined}
      data-stale={stale || undefined}
    >
      <header className={styles.appsHead}>
        <h2>{title}</h2>
        <span>{totalMinutes === null ? "" : fmtHM(totalMinutes)}</span>
      </header>
      <ScrollBox fill>
        {/* eslint-disable-next-line jsx-a11y/no-noninteractive-element-interactions */}
        <ul ref={listRef} className={styles.appsList} onKeyDown={onKeyDown}>
          {items.map((item) => {
            const current = item.id === currentId;
            return (
              <li key={item.id}>
                <button
                  type="button"
                  className={styles.appRow}
                  aria-current={current || undefined}
                  tabIndex={current ? 0 : -1}
                  onClick={() => onPick(item)}
                >
                  <AppIcon
                    processName={item.iconProcess ?? item.id}
                    fallbackColor={item.color}
                    size={24}
                  />
                  <span className={styles.appText}>
                    <span className={styles.appName}>{item.name}</span>
                    <span className={styles.appTime}>
                      {item.minutes > 0 ? fmtHM(item.minutes) : "—"}
                    </span>
                  </span>
                </button>
              </li>
            );
          })}
        </ul>
      </ScrollBox>
    </nav>
  );
}
