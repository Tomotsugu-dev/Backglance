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
  /** 从哪一行进来的，和最后看的是哪个应用 */
  const firstId = useRef<string | null>(null);
  const lastId = useRef<string | null>(null);

  const listBox = () =>
    pageRef.current?.querySelector<HTMLElement>('[data-part="ranked-list"]')?.parentElement ?? null;

  /** 打开一个应用；已经在应用页里时换成它 */
  const open = useCallback((item: RankedItem) => {
    if (!saved.current) {
      saved.current = {
        page: pageRef.current?.closest("main")?.scrollTop ?? 0,
        list: listBox()?.scrollTop ?? 0,
      };
      firstId.current = item.id;
    }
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
    if (!box) return;
    // 焦点给最后看的那个应用；它不在露出来的这几行里，就给进来的那一行；也不在，就给露出来的第一行
    const rows = [...box.querySelectorAll<HTMLElement>("[data-item-id]")];
    const frame = box.getBoundingClientRect();
    const inView = (el: HTMLElement) => {
      const r = el.getBoundingClientRect();
      return r.top >= frame.top - 1 && r.bottom <= frame.bottom + 1;
    };
    const shown = rows.filter(inView);
    const rowOf = (id: string | null) => shown.find((el) => el.dataset.itemId === id);
    const row = rowOf(lastId.current) ?? rowOf(firstId.current) ?? shown[0];
    if (!row) return;
    // 焦点是这里放回去的，不是用户移过去的：排行看到这个标记，就不当成停在这一行上
    row.dataset.restoring = "";
    row.focus({ preventScroll: true });
    delete row.dataset.restoring;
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
