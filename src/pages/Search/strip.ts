// Where things sit on the color bar of a day. Positions are minutes after midnight.

import type { AppSegment, HistoryFilter } from "../../api/hindsight";

/** The bar shows at least this many minutes, so a short day is not stretched. */
const MIN_SPAN = 360;
/** A drag on the bar picks whole multiples of this many minutes. */
export const SNAP_MIN = 5;

/** Minutes from the start of `date` ("YYYY-MM-DD", local) to `ts`, kept inside the day. */
export function minuteOf(ts: string, date: string): number {
  const [y, m, d] = date.split("-").map((s) => parseInt(s, 10));
  const midnight = new Date(y, m - 1, d).getTime();
  const minutes = Math.round((Date.parse(ts) - midnight) / 60000);
  return Math.min(1440, Math.max(0, minutes));
}

/** The minutes the bar of `date` spans: whole hours around the activity and the picked hours. */
export function stripWindow(
  segments: AppSegment[],
  date: string,
  picked: [number, number] | null,
): [number, number] {
  let from = Infinity;
  let to = -Infinity;
  for (const s of segments) {
    from = Math.min(from, minuteOf(s.startedAt, date));
    to = Math.max(to, minuteOf(s.endedAt, date));
  }
  if (picked) {
    from = Math.min(from, picked[0]);
    to = Math.max(to, picked[1]);
  }
  if (from > to) return [0, 1440];
  from = Math.floor(from / 60) * 60;
  to = Math.ceil(to / 60) * 60;
  if (to - from < MIN_SPAN) {
    to = Math.min(1440, from + MIN_SPAN);
    from = Math.max(0, to - MIN_SPAN);
  }
  return [from, to];
}

/** The minute at `ratio` (0 to 1) across the window, on the snap grid. */
export function snapAt(ratio: number, [from, to]: [number, number]): number {
  const minute = from + Math.min(1, Math.max(0, ratio)) * (to - from);
  return Math.round(minute / SNAP_MIN) * SNAP_MIN;
}

/** The hours that get a label under the bar. Wider windows label fewer hours. */
export function tickMinutes([from, to]: [number, number]): number[] {
  const span = to - from;
  const step = span <= 480 ? 60 : span <= 960 ? 120 : 180;
  const out: number[] = [];
  for (let m = Math.ceil(from / step) * step; m <= to; m += step) out.push(m);
  return out;
}

/** Whether the picked apps and categories keep this segment or screenshot. The time is not
 * checked. */
export function keeps(
  item: { appId: string; categoryId: string },
  filter: Pick<HistoryFilter, "apps" | "categories">,
): boolean {
  return (
    (filter.apps.length === 0 || filter.apps.includes(item.appId)) &&
    (filter.categories.length === 0 || filter.categories.includes(item.categoryId))
  );
}

/** An SVG path with one box, one unit high, for each `[from, to]`. */
export function boxesPath(spans: [number, number][]): string {
  return spans.map(([from, to]) => `M${from} 0H${to}V1H${from}Z`).join("");
}
