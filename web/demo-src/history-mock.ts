// Demo data for the Search tab of the All time page: the color bar of a day and its screenshots.
// It is built from the same day plan as the stats pages, so the bar and the charts agree.

import type { AppSegment, HistoryFilter, HourRange, Screenshot } from "@app/api/hindsight";
import { mockDayActsFor } from "./fixtures";

/** Screenshots exist only on the device that took them. */
export const SELF_DEVICE = "demo-self";
/** Minutes between two screenshots of one app. */
const SHOT_EVERY_MIN = 5;

/** A screenshot whose text can be searched, and where it sits in its day. */
export interface KnownFrame {
  /** "YYYY-MM-DD". */
  date: string;
  /** Minutes after midnight, from (included) to (not included). */
  from: number;
  to: number;
  process: string;
  path: string;
  title: string;
}

/** One app from minute `from` to minute `to` of the day. */
interface Run {
  process: string;
  categoryId: string;
  from: number;
  to: number;
}

/** RFC 3339 in this computer's time zone, for minute `minute` of `date` ("YYYY-MM-DD"). */
export function localIso(date: string, minute: number): string {
  const [y, m, d] = date.split("-").map((s) => parseInt(s, 10));
  const t = new Date(y, m - 1, d, Math.floor(minute / 60), minute % 60);
  const pad = (n: number) => String(Math.abs(n)).padStart(2, "0");
  const off = -t.getTimezoneOffset();
  const sign = off >= 0 ? "+" : "-";
  const day = `${t.getFullYear()}-${pad(t.getMonth() + 1)}-${pad(t.getDate())}`;
  return `${day}T${pad(t.getHours())}:${pad(t.getMinutes())}:00${sign}${pad(Math.trunc(off / 60))}:${pad(off % 60)}`;
}

/** The apps of the demo day `offset` (0 is today) on `device`, end to end inside each hour. A run
 * that goes on into the next hour with the same app is one run. */
function runsOf(offset: number, device: string): Run[] {
  const runs: Run[] = [];
  let hour = -1;
  let cursor = 0;
  for (const act of mockDayActsFor(offset, device)) {
    if (act.hour !== hour) {
      hour = act.hour;
      cursor = hour * 60;
    }
    const from = cursor;
    const to = Math.min(from + act.minutes, (hour + 1) * 60);
    cursor = to;
    if (to <= from) continue;
    const last = runs[runs.length - 1];
    if (last && last.process === act.process && last.to === from) last.to = to;
    else runs.push({ process: act.process, categoryId: act.categoryId, from, to });
  }
  return runs;
}

/** A screenshot when the app comes up, then one every few minutes. */
function shotMinutes(run: Run): number[] {
  const out: number[] = [];
  for (let m = run.from; m < run.to; m += SHOT_EVERY_MIN) out.push(m);
  return out;
}

/** The color bar of the demo day `offset`, whose date is `date`. */
export function segmentsOf(offset: number, date: string, device: string): AppSegment[] {
  return runsOf(offset, device).map((r) => ({
    startedAt: localIso(date, r.from),
    endedAt: localIso(date, r.to),
    appId: r.process,
    appName: r.process,
    appProcess: r.process,
    categoryId: r.categoryId,
  }));
}

/** Whether minute `minute` of the day is in `hours`. An end of "00:00" is the end of the day. */
export function inHours(minute: number, hours: HourRange | null): boolean {
  if (!hours) return true;
  const at = (hm: string) => parseInt(hm.slice(0, 2), 10) * 60 + parseInt(hm.slice(3), 10);
  return minute >= at(hours.from) && minute < (at(hours.to) || 1440);
}

/** The screenshots of the demo day `offset` that match `filter`, oldest first. A screenshot inside
 * a `known` frame shows that frame, the others show a sample of the app. */
export function screenshotsOf(
  offset: number,
  date: string,
  filter: HistoryFilter,
  known: KnownFrame[],
): Screenshot[] {
  if (filter.deviceId && filter.deviceId !== SELF_DEVICE) return [];
  const shots: Screenshot[] = [];
  for (const r of runsOf(offset, SELF_DEVICE)) {
    if (filter.apps.length > 0 && !filter.apps.includes(r.process)) continue;
    if (filter.categories.length > 0 && !filter.categories.includes(r.categoryId)) continue;
    for (const m of shotMinutes(r)) {
      if (!inHours(m, filter.hours)) continue;
      const frame =
        known.find((k) => k.date === date && k.process === r.process && m >= k.from && m < k.to) ??
        sampleOf(r.process, m);
      shots.push({
        screenshotPath: frame.path,
        capturedAt: localIso(date, m),
        windowTitle: frame.title,
        appId: r.process,
        appName: r.process,
        appProcess: r.process,
        categoryId: r.categoryId,
      });
    }
  }
  return shots;
}

// ─── Sample screenshots ──────────────────────────────

/** Minutes that one sample stays on the screen. */
const SAMPLE_MIN = 10;

type Sample = Pick<KnownFrame, "path" | "title">;

/** The code and web samples are public pages. The terminal, the chats, the music player and the
 * game are pages made for the demo, with made-up names and text. */
const sample = (file: string, title: string): Sample => ({
  path: `/demo/screenshots/${file}.jpg`,
  title,
});

const CODE = [
  sample("code-drag", "useCardDrag.ts — Backglance"),
  sample("code-pixels", "pixels.rs — Backglance"),
  sample("code-tiles", "InsightTiles.tsx — Backglance"),
  sample("code-guard", "guard.rs — Backglance"),
];
const DAILY_NOTES = sample("notes-daily", "Daily notes");
const LINKS = sample("notes-links", "Internal links");

const SAMPLES: Record<string, Sample[]> = {
  "Code.exe": CODE,
  "cursor.exe": CODE,
  "WindowsTerminal.exe": [sample("terminal-dev", "npm run dev")],
  "chrome.exe": [
    sample("web-react", "Thinking in React"),
    sample("web-tauri", "Tauri Architecture"),
    sample("web-timezone", "Time zone — Wikipedia"),
    sample("web-releases", "Releases · Tomotsugu-dev/Backglance"),
    sample("web-mdn", "Basic concepts of grid layout — MDN"),
    sample("web-sqlite", "Date And Time Functions — SQLite"),
  ],
  "Telegram.exe": [sample("chat-team", "Product team")],
  "Discord.exe": [sample("chat-general", "#general")],
  "Teams.exe": [sample("chat-weekly", "Weekly sync")],
  "Obsidian.exe": [DAILY_NOTES, LINKS],
  "Notion.exe": [LINKS, DAILY_NOTES],
  "Spotify.exe": [sample("music-player", "lo-fi study mix")],
  "Steam.exe": [sample("game-puzzle", "2048")],
};

/** The sample `process` shows at `minute`. It is the same after a reload. */
function sampleOf(process: string, minute: number): Sample {
  const samples = SAMPLES[process] ?? [DAILY_NOTES];
  return samples[Math.floor(minute / SAMPLE_MIN) % samples.length];
}
