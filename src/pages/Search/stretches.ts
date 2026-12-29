// A day as the list on the Search tab shows it: what was done in each app, in the order it was done.

import type { AppSegment, Screenshot } from "../../api/hindsight";
import { displayAppName } from "../../utils/displayName";
import { stripAppSuffix } from "../../utils/windowTitle";
import { exactMinuteOf } from "./strip";

interface UsedApp {
  appId: string;
  appName: string;
  appProcess: string;
  /** Of a stretch, the category with the most minutes. */
  categoryId: string;
}

/** Time in one app. Times are minutes after midnight, and no two stretches of a day overlap. */
export interface Stretch extends UsedApp {
  key: string;
  from: number;
  to: number;
  /** Minutes in the app itself, without the other apps that were open for a moment. */
  minutes: number;
  /** Every screenshot taken in this time, oldest first. Some can show another app. */
  shots: Screenshot[];
  /** The first screenshot of the app itself. */
  first: Screenshot | null;
  /** What was open, in the order of time. */
  lines: Line[];
}

/** A window that stayed open for a while. */
export interface Line extends UsedApp {
  key: string;
  /** Without the app name at its end. Empty if the window has no title of its own. */
  title: string;
  at: number;
  /** Also holds the screenshots of windows that were too short for a line. */
  shots: Screenshot[];
}

/** An app that is back within this many minutes, with nothing recorded in between, was not left. */
const PAUSE_MIN = 5;
/** Leaving an app for at most this many minutes does not end its stretch. */
const AWAY_MIN = 1;
/** A window gets a line of its own from this many minutes. */
const LINE_MIN = 1 / 3;
/** Screenshots are taken when their record starts, but the two times can be rounded differently. */
const ROUNDING_MIN = 0.02;

/** One app without a break. */
interface Run extends UsedApp {
  from: number;
  to: number;
  minutes: number;
  /** Minutes by category: the websites in one browser can have different ones. */
  categories: Map<string, number>;
  shots: Screenshot[];
}

function addTime(run: Run, minutes: number, categoryId: string) {
  run.minutes += minutes;
  run.categories.set(categoryId, (run.categories.get(categoryId) ?? 0) + minutes);
}

/** A stretch before its lines are made. */
interface Draft extends Run {
  /** The other apps that were open for a moment. */
  brief: Run[];
}

const appOf = ({ appId, appName, appProcess, categoryId }: UsedApp): UsedApp => ({
  appId,
  appName: displayAppName(appName),
  appProcess,
  categoryId,
});

/** The window title without what only repeats the app or counts unread messages, as in "(3)". */
export function titleOf(shot: Screenshot): string {
  const name = displayAppName(shot.appName);
  const title = stripAppSuffix(shot.windowTitle, name)
    .replace(/^\(\d+\)\s*/, "")
    .replace(/\s*\(\d+\)$/, "");
  return title === name ? "" : title;
}

/** Both lists have the oldest first. */
function runsOf(segments: AppSegment[], shots: Screenshot[], day: string): Run[] {
  const runs: Run[] = [];
  for (const s of segments) {
    const from = exactMinuteOf(s.startedAt, day);
    const to = exactMinuteOf(s.endedAt, day);
    if (to <= from) continue;
    let run = runs[runs.length - 1];
    if (run?.appId === s.appId && from - run.to <= PAUSE_MIN) run.to = Math.max(run.to, to);
    else {
      run = { ...appOf(s), from, to, minutes: 0, categories: new Map(), shots: [] };
      runs.push(run);
    }
    addTime(run, to - from, s.categoryId);
  }
  const byApp = new Map<string, Run[]>();
  for (const run of runs) byApp.set(run.appId, [...(byApp.get(run.appId) ?? []), run]);
  for (const shot of shots) {
    const own = byApp.get(shot.appId);
    if (!own) continue;
    const at = exactMinuteOf(shot.capturedAt, day) + ROUNDING_MIN;
    let i = own.length - 1;
    while (i > 0 && own[i].from > at) i--;
    own[i].shots.push(shot);
  }
  return runs;
}

const byTime = (a: Screenshot, b: Screenshot) =>
  Date.parse(a.capturedAt) - Date.parse(b.capturedAt);

function linesOf({ shots, to, brief }: Draft, day: string): Line[] {
  const lines: Line[] = [];
  shots.forEach((shot, i) => {
    const title = titleOf(shot);
    const at = exactMinuteOf(shot.capturedAt, day);
    const end = i + 1 < shots.length ? exactMinuteOf(shots[i + 1].capturedAt, day) : to;
    const last = lines[lines.length - 1];
    const same = last?.appId === shot.appId && last.title === title;
    if (last && (same || end - at < LINE_MIN)) last.shots.push(shot);
    else lines.push({ ...appOf(shot), key: `${shot.appId} ${at}`, title, at, shots: [shot] });
  });
  for (const run of brief) {
    if (run.shots.length > 0 || run.minutes < LINE_MIN) continue;
    const key = `${run.appId} ${run.from}`;
    lines.push({ ...appOf(run), key, title: "", at: run.from, shots: [] });
  }
  return lines.sort((a, b) => a.at - b.at);
}

function finish(draft: Draft, day: string): Stretch {
  const { from, to, minutes, categories, shots, appId } = draft;
  const [categoryId] = [...categories].reduce((a, b) => (b[1] > a[1] ? b : a));
  return {
    ...appOf(draft),
    categoryId,
    key: `${appId} ${from}`,
    from,
    to,
    minutes,
    shots,
    first: shots.find((s) => s.appId === appId) ?? null,
    lines: linesOf(draft, day),
  };
}

/**
 * The stretches of `day`, the earliest first. With `onlyApp`, only the time in this app, and its
 * short uses inside the stretches of other apps get a stretch of their own.
 */
export function stretchesOf(
  segments: AppSegment[],
  shots: Screenshot[],
  day: string,
  onlyApp: string | null,
): Stretch[] {
  const drafts: Draft[] = [];
  for (const run of runsOf(segments, shots, day)) {
    let i = drafts.length - 1;
    while (i >= 0 && drafts[i].appId !== run.appId) i--;
    if (i >= 0 && run.from - drafts[i].to <= AWAY_MIN) {
      const draft = drafts[i];
      const brief = drafts.splice(i + 1);
      draft.to = run.to;
      run.categories.forEach((minutes, id) => addTime(draft, minutes, id));
      draft.brief.push(...brief);
      draft.shots = [...draft.shots, ...brief.flatMap((b) => b.shots), ...run.shots].sort(byTime);
    } else {
      drafts.push({ ...run, brief: [] });
    }
  }
  if (onlyApp === null) return drafts.map((d) => finish(d, day));
  return drafts
    .flatMap((d): Draft[] =>
      d.appId === onlyApp
        ? [{ ...d, shots: d.shots.filter((s) => s.appId === onlyApp), brief: [] }]
        : d.brief.filter((b) => b.appId === onlyApp).map((b) => ({ ...b, brief: [] })),
    )
    .map((d) => finish(d, day));
}

/**
 * `stretches` with `shot` at its place in time. The keyword search also finds screenshots that a day
 * does not list, such as those of an app that is left out of the stats.
 */
export function withShot(stretches: Stretch[], shot: Screenshot, day: string): Stretch[] {
  if (stretches.some((s) => s.shots.includes(shot))) return stretches;
  const at = exactMinuteOf(shot.capturedAt, day);
  const put = <T>(list: T[], i: number, item: T) => [...list.slice(0, i), item, ...list.slice(i)];
  const around = stretches.find((s) => s.from <= at + ROUNDING_MIN && at < s.to);
  if (around) {
    const before = around.shots.filter((s) => exactMinuteOf(s.capturedAt, day) < at).length;
    const wider = { ...around, shots: put(around.shots, before, shot) };
    return stretches.map((s) => (s === around ? wider : s));
  }
  const own: Stretch = {
    ...appOf(shot),
    key: `${shot.appId} ${at}`,
    from: at,
    to: at,
    minutes: 0,
    shots: [shot],
    first: shot,
    lines: [],
  };
  return put(stretches, stretches.filter((s) => s.from <= at).length, own);
}

/** What the page shows: a stretch, and one of its screenshots if it has any. */
export interface Place {
  stretch: Stretch;
  shot: Screenshot | null;
}

/** The screenshot of `stretch` closest to `minute`. */
export function nearestShot(shots: Screenshot[], day: string, minute: number): Screenshot | null {
  let best: Screenshot | null = null;
  let gap = Infinity;
  for (const shot of shots) {
    const d = Math.abs(exactMinuteOf(shot.capturedAt, day) - minute);
    if (d < gap) [best, gap] = [shot, d];
  }
  return best;
}

/** The stretch at `minute`, or the closest one, and how many minutes away it is. */
export function nearestStretch(
  stretches: Stretch[],
  minute: number,
): { stretch: Stretch; away: number } | null {
  let best: { stretch: Stretch; away: number } | null = null;
  for (const stretch of stretches) {
    const away = Math.max(stretch.from - minute, minute - stretch.to, 0);
    if (!best || away < best.away) best = { stretch, away };
  }
  return best;
}

/** The screenshot before or after `place`, over the ends of its stretch. */
export function stepShot(stretches: Stretch[], place: Place, step: 1 | -1): Place | null {
  const i = stretches.indexOf(place.stretch);
  const { shots } = place.stretch;
  const at = place.shot ? shots.indexOf(place.shot) + step : step > 0 ? 0 : -1;
  if (at >= 0 && at < shots.length) return { stretch: place.stretch, shot: shots[at] };
  for (let k = i + step; k >= 0 && k < stretches.length; k += step) {
    const other = stretches[k];
    if (other.shots.length === 0) continue;
    return { stretch: other, shot: other.shots[step > 0 ? 0 : other.shots.length - 1] };
  }
  return null;
}

/** The next or the last line of the list, where the lines of the open stretch are shown. */
export function stepLine(stretches: Stretch[], place: Place, step: 1 | -1): Place | null {
  const { stretch, shot } = place;
  const lines = stretch.lines.filter((l) => l.shots.length > 0);
  const at = lines.findIndex((l) => shot !== null && l.shots.includes(shot));
  const line = stretch.lines.length > 1 ? lines[at + step] : undefined;
  if (line) return { stretch, shot: line.shots[0] };
  const other = stretches[stretches.indexOf(stretch) + step];
  return other ? { stretch: other, shot: other.first } : null;
}
