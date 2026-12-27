// Browsing screenshots by time on the Search tab: days, hours and the filter options.

import type {
  AppSegment,
  DayRange,
  HistoryFilter,
  HitMark,
  HourRange,
  Screenshot,
} from "../../api/hindsight";
import { minuteOf } from "./strip";

/** What the filter chips pick. The days and the device are picked elsewhere on the page. */
export type Picks = Pick<HistoryFilter, "hours" | "apps" | "categories">;

/** The whole day, every app and every category. */
export const NO_PICKS: Picks = { hours: null, apps: [], categories: [] };

/** The parts of a day that the hours menu offers. */
export const HOUR_PRESETS = [
  { id: "night", hours: { from: "00:00", to: "06:00" } },
  { id: "morning", hours: { from: "06:00", to: "12:00" } },
  { id: "afternoon", hours: { from: "12:00", to: "18:00" } },
  { id: "evening", hours: { from: "18:00", to: "00:00" } },
] as const satisfies readonly { id: string; hours: HourRange }[];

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

/** "HH:mm" of an RFC 3339 time, in this computer's time zone. */
export function clockOf(ts: string): string {
  const d = new Date(ts);
  return Number.isNaN(d.getTime()) ? ts : hm(d.getHours() * 60 + d.getMinutes());
}

/** The minutes after midnight that `hours` covers. The end of the day is 1440. */
export function minutesOf(hours: HourRange): [number, number] {
  const at = (time: string) => {
    const [h, m] = time.split(":").map((s) => parseInt(s, 10));
    return h * 60 + m;
  };
  return [at(hours.from), at(hours.to) || 1440];
}

/** The hours from minute `from` to minute `to` of the day. */
export function hoursOf([from, to]: [number, number]): HourRange {
  return { from: hm(from), to: to >= 1440 ? "00:00" : hm(to) };
}

/** "13:00 – 16:00". The end of the day is written "24:00". */
export function hoursLabel(hours: HourRange): string {
  const [from, to] = minutesOf(hours);
  return `${hm(from)} – ${hm(to)}`;
}

/** An app the user can pick. */
export interface AppOption {
  appId: string;
  appName: string;
  appProcess: string;
  minutes: number;
}

/** The apps on some color bars, the longest used first. */
export function segmentApps(segments: AppSegment[]): AppOption[] {
  const byId = new Map<string, AppOption>();
  for (const s of segments) {
    const minutes = (Date.parse(s.endedAt) - Date.parse(s.startedAt)) / 60000;
    const app = byId.get(s.appId);
    if (app) app.minutes += minutes;
    else
      byId.set(s.appId, {
        appId: s.appId,
        appName: s.appName,
        appProcess: s.appProcess,
        minutes,
      });
  }
  return [...byId.values()].sort((a, b) => b.minutes - a.minutes);
}

/** The category ids on some color bars, in the order of `order`. */
export function segmentCategories(segments: AppSegment[], order: string[]): string[] {
  const used = new Set(segments.map((s) => s.categoryId));
  return order.filter((id) => used.has(id));
}

/**
 * What the app and category menus offer: what the days have, then what is picked but missing
 * from them, so it can still be unpicked. A missing app is named by its id.
 */
export function filterOptions(
  segments: AppSegment[],
  picks: Picks,
  order: string[],
): { apps: AppOption[]; categoryIds: string[] } {
  const apps = segmentApps(segments);
  for (const id of picks.apps) {
    if (!apps.some((a) => a.appId === id))
      apps.push({ appId: id, appName: id, appProcess: id, minutes: 0 });
  }
  const categoryIds = segmentCategories(segments, order);
  for (const id of picks.categories) {
    if (!categoryIds.includes(id)) categoryIds.push(id);
  }
  return { apps, categoryIds };
}

/** The screenshots of one clock hour, oldest first. */
export interface ShotHour {
  hour: number;
  shots: Screenshot[];
}

/** Groups the screenshots of a day by clock hour. Hours without a screenshot are left out. */
export function byHour(shots: Screenshot[]): ShotHour[] {
  const hours: ShotHour[] = [];
  for (const shot of shots) {
    const hour = new Date(shot.capturedAt).getHours();
    const last = hours[hours.length - 1];
    if (last?.hour === hour) last.shots.push(shot);
    else hours.push({ hour, shots: [shot] });
  }
  return hours;
}

/** The day ("YYYY-MM-DD") of an RFC 3339 time, in this computer's time zone. */
export function dayOf(ts: string): string {
  return isoDay(new Date(ts));
}

/** Most days on the hit map. The days with the newest hits are kept. */
export const MAX_HIT_DAYS = 31;
/** The most days of color bars that one call returns. */
const MAX_BAR_DAYS = 31;

/** The hits of each day, the newest day first. `marks` has the newest hit first. */
export function hitsByDay(marks: HitMark[]): Map<string, HitMark[]> {
  const days = new Map<string, HitMark[]>();
  for (const m of marks) {
    const day = dayOf(m.startedAt);
    const list = days.get(day);
    if (list) list.push(m);
    else days.set(day, [m]);
  }
  return days;
}

/** Ranges of at most 31 days that together cover `days`, which has the newest day first. */
export function barRanges(days: string[]): DayRange[] {
  const ranges: DayRange[] = [];
  for (const day of days) {
    const last = ranges[ranges.length - 1];
    if (last && day > shiftDay(last.to, -MAX_BAR_DAYS)) last.from = day;
    else ranges.push({ from: day, to: day });
  }
  return ranges;
}

/** One dot on the hit map: the hits that would sit on top of each other. */
export interface HitDot {
  minute: number;
  /** The newest hit is first. */
  hits: HitMark[];
}

/** Joins the hits of `day` that are less than `gap` minutes apart into one dot. */
export function hitDots(marks: HitMark[], day: string, gap: number): HitDot[] {
  const dots: HitDot[] = [];
  for (const m of marks) {
    const minute = minuteOf(m.startedAt, day);
    const last = dots[dots.length - 1];
    if (last && last.minute - minute < gap) last.hits.push(m);
    else dots.push({ minute, hits: [m] });
  }
  return dots;
}

/** Minutes kept on each side of a search hit when the user looks around it. */
const AROUND_MIN = 30;

/** From half an hour before a hit to half an hour after it, on five-minute marks. */
export function hoursAround(startedAt: string, endedAt: string): HourRange {
  const day = dayOf(startedAt);
  const from = minuteOf(startedAt, day) - AROUND_MIN;
  const to = minuteOf(endedAt, day) + AROUND_MIN;
  return hoursOf([Math.max(0, Math.floor(from / 5) * 5), Math.min(1440, Math.ceil(to / 5) * 5)]);
}

/** The date ranges that the keyword search offers, by how many days they hold. */
export const RANGE_PRESETS = [
  { id: "today", days: 1 },
  { id: "week", days: 7 },
  { id: "month", days: 30 },
] as const;

/** The last `days` days, today included. */
export function lastDays(days: number, today: string): DayRange {
  return { from: shiftDay(today, 1 - days), to: today };
}

/** Whether `picks` narrows anything. */
export function isFiltered(picks: Picks): boolean {
  return picks.hours !== null || picks.apps.length > 0 || picks.categories.length > 0;
}
