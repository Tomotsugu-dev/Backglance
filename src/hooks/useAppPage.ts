// 日、周、月统计共用：点一个应用进到它的应用页，退回时回到原来的位置。
//
// 统计页一直挂着，只是藏起来：排行展开了没有、选中了哪一天这些状态都还在。
// 但藏起来以后滚动位置会丢，所以进去前记下来，回来时放回去，焦点落在最后看的那个应用上。

import { useCallback, useEffect, useLayoutEffect, useRef, useState } from "react";
import { useLocation } from "react-router-dom";
import type { AppDetailTarget } from "../components/AppDetailDrawer/AppDetailDrawer";
import type { RankedItem } from "../components/RankedList/RankedList";

/** 排行里的一行 → 应用页要的信息 */
export function detailTargetOf(item: RankedItem): AppDetailTarget {
  return {
    name: item.name,
    groupId: item.id,
    iconProcess: item.iconProcess ?? item.id,
    categoryLabel: item.subtitle,
    color: item.color,
    minutes: item.minutes,
  };
}

interface Position {
  page: number;
  list: number;
}

export function useAppPage() {
  const [app, setApp] = useState<AppDetailTarget | null>(null);
  /** 挂在统计页最外层 */
  const pageRef = useRef<HTMLDivElement>(null);
  const saved = useRef<Position | null>(null);
  const lastId = useRef<string | null>(null);

  const listBox = () =>
    pageRef.current?.querySelector<HTMLElement>('[data-part="ranked-list"]')?.parentElement ?? null;

  /** 打开一个应用；已经在应用页里时换成它 */
  const open = useCallback((item: RankedItem) => {
    saved.current ??= {
      page: pageRef.current?.closest("main")?.scrollTop ?? 0,
      list: listBox()?.scrollTop ?? 0,
    };
    lastId.current = item.id;
    setApp(detailTargetOf(item));
  }, []);

  const close = useCallback(() => setApp(null), []);

  const isOpen = app !== null;
  useLayoutEffect(() => {
    const main = pageRef.current?.closest("main");
    if (isOpen) {
      main?.scrollTo({ top: 0 });
      return;
    }
    const position = saved.current;
    if (!position) return;
    saved.current = null;
    main?.scrollTo({ top: position.page });
    const box = listBox();
    box?.scrollTo({ top: position.list });
    const row = [...(box?.querySelectorAll<HTMLElement>("[data-item-id]") ?? [])].find(
      (el) => el.dataset.itemId === lastId.current,
    );
    row?.focus({ preventScroll: true });
  }, [isOpen]);

  // 在应用页里点侧栏的同一项：地址没变，但是一次新的跳转，回到统计页
  const { key } = useLocation();
  const lastKey = useRef(key);
  useEffect(() => {
    if (lastKey.current === key) return;
    lastKey.current = key;
    setApp(null);
  }, [key]);

  return { app, open, close, pageRef };
}
