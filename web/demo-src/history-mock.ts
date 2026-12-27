// Demo data for the Search tab of the All time page: the color bar of a day and its screenshots.
// It is built from the same day plan as the stats pages, so the bar and the charts agree.

import type { AppSegment, HistoryFilter, HourRange, Screenshot } from "@app/api/hindsight";
import { mockDayActsFor } from "./fixtures";

/** Screenshots exist only on the device that took them. */
export const SELF_DEVICE = "demo-self";
/** Minutes between two screenshots of one app. */
const SHOT_EVERY_MIN = 5;

/** A real screenshot of the demo, and where it sits in its day. */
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
 * a `known` frame shows that real image. */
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
      const frame = known.find(
        (k) => k.date === date && k.process === r.process && m >= k.from && m < k.to,
      );
      shots.push({
        screenshotPath: frame?.path ?? thumbnail(r.process, m),
        capturedAt: localIso(date, m),
        windowTitle: frame?.title ?? TITLES[r.process] ?? r.process,
        appId: r.process,
        appName: r.process,
        appProcess: r.process,
        categoryId: r.categoryId,
      });
    }
  }
  return shots;
}

// ─── Pretend screenshots ─────────────────────────────

const TITLES: Record<string, string> = {
  "Code.exe": "policy.rs — hindsight",
  "cursor.exe": "vite.config.demo.ts — landing",
  "WindowsTerminal.exe": "npm run dev",
  "chrome.exe": "Hacker News",
  "firefox.exe": "MDN Web Docs",
  "Telegram.exe": "Product team",
  "Discord.exe": "#general",
  "Teams.exe": "Weekly sync",
  "Obsidian.exe": "Weekly notes",
  "Notion.exe": "Team weekly",
  "Spotify.exe": "lo-fi study mix",
  "Steam.exe": "Library",
};

type Look = "code" | "terminal" | "web" | "chat" | "doc" | "media" | "game";

const LOOKS: Record<string, Look> = {
  "Code.exe": "code",
  "cursor.exe": "code",
  "WindowsTerminal.exe": "terminal",
  "chrome.exe": "web",
  "firefox.exe": "web",
  "Telegram.exe": "chat",
  "Discord.exe": "chat",
  "Teams.exe": "chat",
  "Obsidian.exe": "doc",
  "Notion.exe": "doc",
  "Spotify.exe": "media",
  "Steam.exe": "game",
};

/** The same seed gives the same numbers, so a screenshot looks the same after a reload. */
function seeded(seed: number): () => number {
  let s = seed >>> 0 || 1;
  return () => {
    s = (s * 1664525 + 1013904223) >>> 0;
    return s / 4294967296;
  };
}

function rect(x: number, y: number, w: number, h: number, fill: string, rx = 0): string {
  return `<rect x="${x}" y="${y}" width="${Math.round(w)}" height="${h}" rx="${rx}" fill="${fill}"/>`;
}

/** Lines of text drawn as bars. */
function lines(
  rand: () => number,
  x: number,
  y: number,
  count: number,
  step: number,
  minW: number,
  maxW: number,
  fill: (i: number) => string,
): string {
  let out = "";
  for (let i = 0; i < count; i++) {
    out += rect(x, y + i * step, minW + rand() * (maxW - minW), 5, fill(i), 2);
  }
  return out;
}

function draw(look: Look, rand: () => number): string {
  switch (look) {
    case "code": {
      const ink = ["#7aa2f7", "#9ece6a", "#bb9af7", "#565f89"];
      let code = "";
      for (let i = 0; i < 15; i++) {
        const indent = [0, 12, 24, 12][Math.floor(rand() * 4)];
        code += rect(78 + indent, 30 + i * 11, 30 + rand() * 150, 5, ink[i % 4], 2);
      }
      return (
        rect(0, 0, 320, 200, "#1e1f2b") +
        rect(0, 0, 64, 200, "#262838") +
        lines(rand, 10, 16, 10, 14, 20, 44, () => "#3b3f57") +
        rect(64, 0, 256, 18, "#23253a") +
        code
      );
    }
    case "terminal":
      return (
        rect(0, 0, 320, 200, "#0d1117") +
        lines(rand, 12, 14, 14, 12, 30, 220, (i) => (i % 3 === 0 ? "#3fb950" : "#8b949e"))
      );
    case "web":
      return (
        rect(0, 0, 320, 200, "#ffffff") +
        rect(0, 0, 320, 22, "#eef0f4") +
        rect(40, 6, 180, 10, "#ffffff", 5) +
        rect(24, 40, 150, 10, "#3c4257", 3) +
        rect(220, 40, 76, 46, "#e3e8f3", 4) +
        lines(rand, 24, 62, 10, 12, 120, 180, () => "#d5d9e2")
      );
    case "chat": {
      let bubbles = "";
      for (let i = 0; i < 6; i++) {
        const w = 60 + rand() * 90;
        const mine = i % 2 === 1;
        bubbles += rect(mine ? 308 - w : 100, 16 + i * 30, w, 18, mine ? "#dbe7ff" : "#eef1f6", 8);
      }
      let list = "";
      for (let i = 0; i < 6; i++) {
        list += `<circle cx="18" cy="${22 + i * 30}" r="8" fill="#cfd6e4"/>`;
        list += rect(32, 19 + i * 30, 30 + rand() * 18, 5, "#c3cad8", 2);
      }
      return rect(0, 0, 320, 200, "#ffffff") + rect(0, 0, 88, 200, "#f1f3f7") + list + bubbles;
    }
    case "doc":
      return (
        rect(0, 0, 320, 200, "#fbfbfd") +
        rect(40, 24, 140, 12, "#2f3241", 3) +
        lines(rand, 40, 50, 11, 12, 150, 240, () => "#d9dce5")
      );
    case "media":
      return (
        rect(0, 0, 320, 200, "#121212") +
        rect(24, 24, 88, 88, "#1db954", 6) +
        rect(128, 40, 120, 10, "#e6e6e6", 3) +
        rect(128, 58, 80, 6, "#8a8a8a", 3) +
        rect(24, 150, 272, 4, "#3a3a3a", 2) +
        rect(24, 150, 40 + rand() * 220, 4, "#1db954", 2)
      );
    case "game": {
      const fills = ["#2a475e", "#66c0f4", "#4c6b22", "#8f98a0"];
      let tiles = "";
      for (let row = 0; row < 2; row++) {
        for (let i = 0; i < 4; i++) {
          tiles += rect(16 + i * 76, 30 + row * 80, 66, 70, fills[Math.floor(rand() * 4)], 4);
        }
      }
      return rect(0, 0, 320, 200, "#1b2838") + tiles;
    }
  }
}

/** A made-up screenshot that looks like the app, as an SVG data URL. */
function thumbnail(process: string, minute: number): string {
  const body = draw(LOOKS[process] ?? "doc", seeded(minute * 31 + process.length));
  const svg = `<svg xmlns="http://www.w3.org/2000/svg" width="1440" height="900" viewBox="0 0 320 200">${body}</svg>`;
  return `data:image/svg+xml,${encodeURIComponent(svg)}`;
}
