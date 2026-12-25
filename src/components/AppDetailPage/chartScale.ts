/** 应用页时间图的尺子和用时。尺子只看范围、不看是哪个应用，这样换应用时柱子能直接比高低。 */

import type { DetailBucket } from "../../api/hindsight";
import { datesOf, periodRange, type InsightScope } from "../../utils/insightWindows";

/**
 * 满格是多少分钟。`busiest` 是这段时间里所有应用合计最多的一格：日统计是一个小时，周、月是一天。
 *
 * 日统计至少 1 小时，超过时按 15 分钟往上凑：几台设备加起来，一个小时里能用超过 60 分钟。
 * 月统计往上凑成双数小时，好让中间那条线落在整点。
 */
export function fullMinutes(scope: InsightScope, busiest: number): number {
  if (scope === "today") return Math.max(Math.ceil(busiest / 15) * 15, 60);
  if (scope === "week") return Math.max(busiest, 1);
  return Math.max(Math.ceil(busiest / 120), 1) * 120;
}

/** 一格占满格的百分之几；数据对不上时（隐藏的网站只算在柱子里）也不超出 */
export function barPercent(secs: number, full: number): number {
  return Math.min((secs / 60 / full) * 100, 100);
}

/** 用过，但在图上不到 1 像素（图高约 114 像素），看着像没用过 */
export function isTooSmall(secs: number, full: number): boolean {
  return secs > 0 && barPercent(secs, full) < 0.9;
}

/** 整张图都很矮（最高不到满格的六分之一）：看不出长短，柱顶写上数字 */
export function isLowChart(secs: readonly number[], full: number): boolean {
  const max = Math.max(0, ...secs);
  return max > 0 && barPercent(max, full) < 100 / 6;
}

/** 月统计横轴哪几天写日号：1 号、每 7 天、最后一天 */
export function isMonthTick(day: number, daysInMonth: number): boolean {
  return day === 1 || day % 7 === 0 || day === daysInMonth;
}

/** 秒 → 显示用的分钟数：用过就至少算 1 分钟，和时间图、窗口列表一样 */
export function shownMinutes(secs: number): number {
  return secs > 0 ? Math.max(1, Math.round(secs / 60)) : 0;
}

/** 还没查到时的空图：格子数和查到以后一样，不会跳 */
export function emptyBuckets(scope: InsightScope, offset: number, now: Date): DetailBucket[] {
  const keys =
    scope === "today"
      ? Array.from({ length: 24 }, (_, h) => String(h))
      : datesOf(periodRange(scope, offset, now));
  return keys.map((key) => ({ key, secs: 0 }));
}
