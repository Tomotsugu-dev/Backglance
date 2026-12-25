/** 应用页里点了一个窗口、一个网站或网站里的一页：怎么认出它，它每一格用了多久。 */

import type { TitleUsage } from "../../api/hindsight";
import { stripAppSuffix } from "../../utils/windowTitle";

/**
 * 点中的那一行，按「域名 + 标题」认，不按行号认：换了日期、重新排序以后还是它。
 *
 * 标题是剥掉应用名后缀的，和列表里写的一样，几个原始标题可能合成一行。
 * 不是浏览器的窗口、没识别出网站的页面，域名都是 null。
 */
export interface WindowPick {
  host: string | null;
  /** 不写 = 整个网站 */
  title?: string;
}

function hostOf(row: TitleUsage): string | null {
  return row.host && row.host.trim() !== "" ? row.host : null;
}

function rowsOf(titles: readonly TitleUsage[], pick: WindowPick, appName: string): TitleUsage[] {
  return titles.filter(
    (row) =>
      hostOf(row) === pick.host &&
      (pick.title === undefined || stripAppSuffix(row.title, appName) === pick.title),
  );
}

/** 列表按网站分组；一个域名都没有时只列标题 */
export function isBySite(titles: readonly TitleUsage[]): boolean {
  return titles.some((row) => row.host !== null);
}

export function samePick(a: WindowPick | null, b: WindowPick | null): boolean {
  return a === null || b === null ? a === b : a.host === b.host && a.title === b.title;
}

/** 列表里还有没有它。只列标题时没有「未识别网站」这一行 */
export function pickExists(
  titles: readonly TitleUsage[],
  pick: WindowPick,
  appName: string,
): boolean {
  const listed = pick.title !== undefined || isBySite(titles);
  return listed && rowsOf(titles, pick, appName).length > 0;
}

export function pickSecs(titles: readonly TitleUsage[], pick: WindowPick, appName: string): number {
  return rowsOf(titles, pick, appName).reduce((sum, row) => sum + row.secs, 0);
}

/** 每一格用了多久；没用过的格不在里面 */
export function pickBuckets(
  titles: readonly TitleUsage[],
  pick: WindowPick,
  appName: string,
): ReadonlyMap<string, number> {
  const out = new Map<string, number>();
  for (const row of rowsOf(titles, pick, appName)) {
    for (const b of row.buckets) out.set(b.key, (out.get(b.key) ?? 0) + b.secs);
  }
  return out;
}

/**
 * 忽略一个关键词会少掉多少：和后端一样，原始标题里有它就算，不分大小写。
 * `rows` 是列表里会变少的行数；几个标题合成的一行，可能只少掉其中一部分。
 */
export function ignoreImpact(
  titles: readonly TitleUsage[],
  keyword: string,
  appName: string,
): { secs: number; rows: number } {
  const word = keyword.trim().toLowerCase();
  const hit = word === "" ? [] : titles.filter((row) => row.title.toLowerCase().includes(word));
  const rows = new Set(
    hit.map((row) => JSON.stringify([hostOf(row), stripAppSuffix(row.title, appName)])),
  );
  return { secs: hit.reduce((sum, row) => sum + row.secs, 0), rows: rows.size };
}
