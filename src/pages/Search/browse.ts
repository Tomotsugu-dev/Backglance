// Browsing screenshots by time on the search page: days, clock ranges and the filter options.

import type { DayStrip, HistoryFilter, HitMark } from "../../api/hindsight";
import { minuteOf } from "./strip";

/** The whole day, every app and every category. */
export const NO_FILTER: HistoryFilter = { clock: null, apps: [], categories: [] };

/** The parts of a day that the clock menu offers. Minutes after midnight, the end not included. */
export const CLOCK_PRESETS = [
  { id: "night", clock: [0, 360] },
  { id: "morning", clock: [360, 720] },
  { id: "afternoon", clock: [720, 1080] },
  { id: "evening", clock: [1080, 1440] },
] as const satisfies readonly { id: string; clock: [number, number] }[];

/** "YYYY-MM-DD" of `d` in this computer's time zone. */
export function isoDay(d: Date): string {
  const p = (n: number) => String(n).padStart(2, "0");
  return `${d.getFullYear()}-${p(d.getMonth() + 1)}-${p(d.getDate())}`;
}

/** The local date of `day` ("YYYY-MM-DD"), at midnight. */
export function parseDay(day: string): Date {
  const [y, m, d] = day.split("-").map((s) => parseInt(s, 10));
  return new Date(y, m - 1, d);
}

/** The day `n` days after `day`. A negative `n` goes back. */
export function shiftDay(day: string, n: number): string {
  const d = parseDay(day);
  return isoDay(new Date(d.getFullYear(), d.getMonth(), d.getDate() + n));
}

/** "HH:mm" of minute `minute` of the day. The end of the day is "24:00". */
export function hm(minute: number): string {
  const p = (n: number) => String(n).padStart(2, "0");
  return `${p(Math.floor(minute / 60))}:${p(minute % 60)}`;
}

/** The clock of hour `hour`, cut to `clock` when the filter has one. */
export function hourClock(hour: number, clock: [number, number] | null): [number, number] {
  const from = hour * 60;
  const to = from + 60;
  if (!clock) return [from, to];
  return [Math.max(from, clock[0]), Math.min(to, clock[1])];
}

/** An app the user can pick on a day. */
export interface AppOption {
  groupId: string;
  displayName: string;
  iconProcess: string;
  minutes: number;
}

/** The apps on the time strips of some days, the longest used first. */
export function stripApps(strips: DayStrip[]): AppOption[] {
  const byGroup = new Map<string, AppOption>();
  for (const s of strips.flatMap((strip) => strip.segments)) {
    const minutes = (Date.parse(s.end) - Date.parse(s.start)) / 60000;
    const app = byGroup.get(s.groupId);
    if (app) app.minutes += minutes;
    else
      byGroup.set(s.groupId, {
        groupId: s.groupId,
        displayName: s.displayName,
        iconProcess: s.iconProcess,
        minutes,
      });
  }
  return [...byGroup.values()].sort((a, b) => b.minutes - a.minutes);
}

/** The category ids on the time strips of some days, in the order of `order`. */
export function stripCategories(strips: DayStrip[], order: string[]): string[] {
  const used = new Set(strips.flatMap((strip) => strip.segments.map((s) => s.categoryId)));
  return order.filter((id) => used.has(id));
}

/**
 * What the app and category menus offer: what the days have, then what is picked but missing
 * from them, so it can still be unpicked. A missing app is named by its group id.
 */
export function filterOptions(
  strips: DayStrip[],
  filter: HistoryFilter,
  order: string[],
): { apps: AppOption[]; categoryIds: string[] } {
  const apps = stripApps(strips);
  for (const id of filter.apps) {
    if (!apps.some((a) => a.groupId === id))
      apps.push({ groupId: id, displayName: id, iconProcess: id, minutes: 0 });
  }
  const categoryIds = stripCategories(strips, order);
  for (const id of filter.categories) {
    if (!categoryIds.includes(id)) categoryIds.push(id);
  }
  return { apps, categoryIds };
}

/** The day ("YYYY-MM-DD") of an RFC 3339 time, in this computer's time zone. */
export function dayOf(ts: string): string {
  return isoDay(new Date(ts));
}

/** Most days on the hit map. The days with the newest hits are kept. */
export const MAX_HIT_DAYS = 31;

/** The days that have hits, the newest first, at most `MAX_HIT_DAYS`. */
export function hitDays(marks: HitMark[]): string[] {
  const days: string[] = [];
  for (const m of marks) {
    const day = dayOf(m.startedTs);
    if (!days.includes(day)) days.push(day);
  }
  return days.slice(0, MAX_HIT_DAYS);
}

/** Minutes kept on each side of a search hit when the user looks around it. */
const AROUND_MIN = 30;

/** The clock from half an hour before a hit to half an hour after it, on five-minute marks. */
export function aroundClock(startedTs: string, endedTs: string): [number, number] {
  const day = dayOf(startedTs);
  const from = minuteOf(startedTs, day) - AROUND_MIN;
  const to = minuteOf(endedTs, day) + AROUND_MIN;
  return [Math.max(0, Math.floor(from / 5) * 5), Math.min(1440, Math.ceil(to / 5) * 5)];
}

/** The date ranges that the keyword search offers, by how many days they hold. */
export const RANGE_PRESETS = [
  { id: "today", days: 1 },
  { id: "week", days: 7 },
  { id: "month", days: 30 },
] as const;

/** A range of days, both ends included. */
export interface DayRange {
  from: string;
  to: string;
}

/** The last `days` days, today included. */
export function lastDays(days: number, today: string): DayRange {
  return { from: shiftDay(today, 1 - days), to: today };
}

/** Whether `filter` narrows anything. */
export function isFiltered(filter: HistoryFilter): boolean {
  return filter.clock !== null || filter.apps.length > 0 || filter.categories.length > 0;
}
