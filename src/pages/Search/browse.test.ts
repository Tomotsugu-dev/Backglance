import { describe, expect, it } from "vitest";
import type { DayStrip, StripSegment } from "../../api/hindsight";
import {
  NO_FILTER,
  hm,
  hourClock,
  isFiltered,
  shiftDay,
  stripApps,
  stripCategories,
} from "./browse";

function seg(groupId: string, categoryId: string, start: string, end: string): StripSegment {
  return {
    start: `2026-11-25T${start}:00+09:00`,
    end: `2026-11-25T${end}:00+09:00`,
    groupId,
    displayName: groupId,
    iconProcess: groupId,
    categoryId,
    shotTimes: [],
  };
}

const STRIP: DayStrip = {
  date: "2026-11-25",
  segments: [
    seg("chrome", "browse", "09:00", "09:20"),
    seg("code", "code", "09:20", "10:00"),
    seg("chrome", "browse", "10:00", "10:30"),
  ],
};

describe("browse", () => {
  // 跨月、跨年都按本地日历走
  it("steps a day across month and year ends", () => {
    expect(shiftDay("2026-11-30", 1)).toBe("2026-12-01");
    expect(shiftDay("2026-01-01", -1)).toBe("2025-12-31");
  });

  it("writes the end of the day as 24:00", () => {
    expect(hm(0)).toBe("00:00");
    expect(hm(845)).toBe("14:05");
    expect(hm(1440)).toBe("24:00");
  });

  // 展开一小时：有时段筛选时只取两者重叠的部分
  it("cuts an hour to the clock of the filter", () => {
    expect(hourClock(14, null)).toEqual([840, 900]);
    expect(hourClock(14, [870, 960])).toEqual([870, 900]);
  });

  // 同一应用的几段加在一起，用得久的排前面
  it("lists the apps of a day, the longest used first", () => {
    expect(stripApps(STRIP).map((a) => [a.groupId, a.minutes])).toEqual([
      ["chrome", 50],
      ["code", 40],
    ]);
  });

  it("lists the categories of a day in the given order", () => {
    expect(stripCategories(STRIP, ["code", "talk", "browse"])).toEqual(["code", "browse"]);
  });

  it("tells a filter that narrows from one that does not", () => {
    expect(isFiltered(NO_FILTER)).toBe(false);
    expect(isFiltered({ ...NO_FILTER, apps: ["code"] })).toBe(true);
    expect(isFiltered({ ...NO_FILTER, clock: [0, 360] })).toBe(true);
  });
});
