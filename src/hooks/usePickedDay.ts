// 周、月统计里点中的那一天，两页共用。
//
// 记日期、不记第几格：换周、换月、过零点以后，同一格是另一天。这段时间里没有它，就等于没选。
// 也不从查到的数据里找：重查的时候数据会空一下，选中的那天不能跟着丢。

import { useEffect, useState } from "react";
import {
  dateKey,
  datesOf,
  daysBetween,
  parseDateKey,
  periodRange,
  type DateKey,
} from "../utils/insightWindows";

export function usePickedDay(
  scope: "week" | "month",
  offset: number,
  deviceId: string | undefined,
  /** 界面上看不看得出选了哪天。占比视图里没有柱子，从应用页带着一天回来也不算选 */
  enabled: boolean,
): {
  key: DateKey | null;
  /** 这段时间里的第几天 */
  index: number | null;
  date: Date | null;
  /** 离今天几天，0 = 今天 */
  dayOffset: number | null;
  pick: (key: DateKey | null) => void;
  /** 点第几格；再点一次取消 */
  toggle: (index: number) => void;
} {
  const [picked, setPicked] = useState<{ key: DateKey; deviceId: string | undefined } | null>(null);
  useEffect(() => setPicked(null), [scope, offset, deviceId, enabled]);

  const now = new Date();
  const dates = datesOf(periodRange(scope, offset, now));
  // 刚换设备、上面的清除还没跑的那一次渲染里，也算没选：不然会替新设备白查一遍那一天
  const held = enabled && picked !== null && picked.deviceId === deviceId;
  const at = held ? dates.indexOf(picked.key) : -1;
  const key = dates[at] ?? null;
  const pick = (next: DateKey | null) => setPicked(next === null ? null : { key: next, deviceId });

  return {
    key,
    index: key === null ? null : at,
    date: key === null ? null : parseDateKey(key),
    dayOffset: key === null ? null : daysBetween(dateKey(now), key),
    pick,
    toggle: (index) => pick(index === at ? null : (dates[index] ?? null)),
  };
}
