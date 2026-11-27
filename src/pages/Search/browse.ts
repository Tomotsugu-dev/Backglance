// Browsing screenshots by time on the search page: days, clock ranges and the filter options.

import type { DayStrip, HistoryFilter } from "../../api/hindsight";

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

/** The apps on the time strip of a day, the longest used first. */
export function stripApps(strip: DayStrip): AppOption[] {
  const byGroup = new Map<string, AppOption>();
  for (const s of strip.segments) {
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

/** The category ids on the time strip of a day, in the order of `order`. */
export function stripCategories(strip: DayStrip, order: string[]): string[] {
  const used = new Set(strip.segments.map((s) => s.categoryId));
  return order.filter((id) => used.has(id));
}

/** Whether `filter` narrows anything. */
export function isFiltered(filter: HistoryFilter): boolean {
  return filter.clock !== null || filter.apps.length > 0 || filter.categories.length > 0;
}
