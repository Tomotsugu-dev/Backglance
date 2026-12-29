// Where a search hit is in its day.

import type { MemorySearchHit, Screenshot } from "../../api/hindsight";
import type { DayData } from "./dayData";
import { exactMinuteOf, stripWindow } from "./strip";
import { stretchesOf, withShot, type Place, type Stretch } from "./stretches";

export interface HitDay {
  /** "YYYY-MM-DD". */
  day: string;
  /** The minutes that the bar spans. */
  win: [number, number];
  stretches: Stretch[];
  hit: Place;
}

/** When the hit was on the screen (RFC 3339). */
export function timeOfHit(hit: MemorySearchHit): string {
  return hit.capturedAt ?? hit.startedAt;
}

/**
 * The day of `hit`, with the hit in it. When the day does not list the screenshot of the hit, or the
 * hit has none, it gets a place of its own at its time.
 */
export function hitDayOf({ day, segments, shots }: DayData, hit: MemorySearchHit): HitDay {
  const own: Screenshot = {
    screenshotPath: hit.screenshotPath ?? "",
    capturedAt: timeOfHit(hit),
    windowTitle: hit.windowTitle,
    appId: hit.appProcess,
    appName: hit.appProcess,
    appProcess: hit.appProcess,
    categoryId: "other",
  };
  const shot = shots.find((s) => s.screenshotPath === hit.screenshotPath) ?? own;
  const minute = exactMinuteOf(shot.capturedAt, day);
  const stretches = withShot(stretchesOf(segments, shots, day, null), shot, day);
  return {
    day,
    win: stripWindow(segments, day, [minute, minute]),
    stretches,
    hit: { stretch: stretches.find((s) => s.shots.includes(shot))!, shot },
  };
}
