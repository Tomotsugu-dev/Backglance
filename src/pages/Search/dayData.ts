// What was recorded on one day: the apps that were used, and the screenshots.

import { api, type AppSegment, type Screenshot } from "../../api/hindsight";
import { logError } from "../../lib/logger";

export interface DayData {
  /** "YYYY-MM-DD". */
  day: string;
  /** Which app was in use when, oldest first. */
  segments: AppSegment[];
  /** Oldest first. */
  shots: Screenshot[];
}

/** Loads `day` ("YYYY-MM-DD"). With no `deviceId` it is a day on this device. */
export async function loadDay(day: string, deviceId?: string): Promise<DayData> {
  const [shots, segments] = await Promise.all([
    api.getScreenshots(day, deviceId),
    // Without the apps the page still works, so it reads them from the screenshots instead
    api.getAppSegments({ from: day, to: day }, deviceId).catch((e) => {
      logError("search.segments", e);
      return null;
    }),
  ]);
  return { day, shots, segments: segments ?? shots.map(minuteOfUse) };
}

/** The minute after a screenshot, as if its app was used for all of it. */
function minuteOfUse(shot: Screenshot): AppSegment {
  return {
    startedAt: shot.capturedAt,
    endedAt: new Date(Date.parse(shot.capturedAt) + 60000).toISOString(),
    appId: shot.appId,
    appName: shot.appName,
    appProcess: shot.appProcess,
    categoryId: shot.categoryId,
  };
}
