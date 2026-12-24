import { useEffect, useRef, type KeyboardEvent } from "react";
import { useTranslation } from "react-i18next";
import { useDurationFormatter } from "../../utils/duration";
import { AppIcon } from "../AppIcon/AppIcon";
import type { RankedItem } from "../RankedList/RankedList";
import { ScrollBox } from "../ScrollBox/ScrollBox";
import styles from "./AppDetailPage.module.css";

interface AppListProps {
  items: RankedItem[];
  totalMinutes: number;
  currentId: string;
  onPick: (item: RankedItem) => void;
}

/** 左边的应用名单，次序和统计页的排行一样。整个名单只占一个 Tab 位，上下键换应用。 */
export function AppList({ items, totalMinutes, currentId, onPick }: AppListProps) {
  const { t } = useTranslation();
  const fmtHM = useDurationFormatter();
  const listRef = useRef<HTMLUListElement>(null);

  // 打开时焦点落在正在看的应用上；换日期后名次会变，把它滚回看得见的地方
  const row = () => listRef.current?.querySelector<HTMLElement>('[aria-current="true"]');
  useEffect(() => {
    row()?.focus({ preventScroll: true });
  }, []);
  useEffect(() => {
    // 新的浏览器里它返回 Promise，不能当成 effect 的返回值
    void row()?.scrollIntoView({ block: "nearest" });
  }, [currentId, items]);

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
    <nav className={styles.apps} aria-label={t("appDetail.apps")}>
      <header className={styles.appsHead}>
        <h2>{t("appDetail.apps")}</h2>
        <span>{fmtHM(totalMinutes)}</span>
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
