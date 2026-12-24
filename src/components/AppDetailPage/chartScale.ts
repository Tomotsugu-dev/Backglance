/** 应用页时间图的尺子。只看范围、不看是哪个应用，这样换应用时柱子能直接比高低。 */

import type { InsightScope } from "../../utils/insightWindows";

/**
 * 满格是多少分钟。
 *
 * 日统计固定 1 小时；周统计是所有应用合计最多的那天；月统计也是那天，再往上凑成双数小时，
 * 好让中间那条线落在整点。`busiestDay` 是那天的分钟数。
 */
export function fullMinutes(scope: InsightScope, busiestDay: number): number {
  if (scope === "today") return 60;
  if (scope === "week") return Math.max(busiestDay, 1);
  return Math.max(Math.ceil(busiestDay / 120), 1) * 120;
}

/** 一格占满格的百分之几；数据对不上时（隐藏的网站只算在柱子里）也不超出 */
export function barPercent(secs: number, full: number): number {
  return Math.min((secs / 60 / full) * 100, 100);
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
