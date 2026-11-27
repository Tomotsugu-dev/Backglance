import { describe, expect, it } from "vitest";
import type { DayStrip, StripSegment } from "../../api/hindsight";
import {
  MAX_HIT_DAYS,
  NO_FILTER,
  aroundClock,
  filterOptions,
  hitDays,
  hm,
  hourClock,
  isFiltered,
  lastDays,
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
    expect(stripApps([STRIP]).map((a) => [a.groupId, a.minutes])).toEqual([
      ["chrome", 50],
      ["code", 40],
    ]);
  });

  it("lists the categories of a day in the given order", () => {
    expect(stripCategories([STRIP], ["code", "talk", "browse"])).toEqual(["code", "browse"]);
  });

  // 换了一天、选中的应用那天没用过，菜单里也要留着它，才能取消
  it("keeps what is picked in the menus, even when the days lack it", () => {
    const options = filterOptions(
      [STRIP],
      { ...NO_FILTER, apps: ["slack"], categories: ["talk"] },
      ["code", "talk", "browse"],
    );
    expect(options.apps.map((a) => a.groupId)).toEqual(["chrome", "code", "slack"]);
    expect(options.categoryIds).toEqual(["code", "browse", "talk"]);
  });

  // 看命中前后：前后各半小时，取到 5 分钟的整格，不超出这一天
  it("looks half an hour around a hit, inside its day", () => {
    const at = (h: number, m: number) => new Date(2026, 10, 25, h, m).toISOString();
    expect(aroundClock(at(14, 7), at(14, 48))).toEqual([815, 920]);
    expect(aroundClock(at(0, 10), at(0, 20))).toEqual([0, 50]);
    expect(aroundClock(at(23, 50), at(23, 58))).toEqual([1400, 1440]);
  });

  // 命中分布每天一行：按本机日期分天，新的在前，最多 31 天
  it("lists the days with hits, the newest first, at most 31", () => {
    const mark = (day: number, h: number) => ({
      sessionId: day * 100 + h,
      startedTs: new Date(2026, 9, day, h).toISOString(),
    });
    expect(hitDays([mark(25, 14), mark(25, 9), mark(23, 10)])).toEqual([
      "2026-10-25",
      "2026-10-23",
    ]);
    const many = Array.from({ length: 31 }, (_, i) => mark(31 - i, 12));
    expect(hitDays([...many, mark(1, 1), mark(1, 2)]).length).toBe(MAX_HIT_DAYS);
  });

  it("counts the last days with today", () => {
    expect(lastDays(1, "2026-11-25")).toEqual({ from: "2026-11-25", to: "2026-11-25" });
    expect(lastDays(7, "2026-11-25")).toEqual({ from: "2026-11-19", to: "2026-11-25" });
  });

  it("tells a filter that narrows from one that does not", () => {
    expect(isFiltered(NO_FILTER)).toBe(false);
    expect(isFiltered({ ...NO_FILTER, apps: ["code"] })).toBe(true);
    expect(isFiltered({ ...NO_FILTER, clock: [0, 360] })).toBe(true);
  });
});
