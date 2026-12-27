import { describe, expect, it } from "vitest";
import type { AppSegment, HitMark, Screenshot } from "../../api/hindsight";
import {
  NO_PICKS,
  barRanges,
  byHour,
  filterOptions,
  hitDots,
  hitsByDay,
  hm,
  hoursAround,
  hoursLabel,
  hoursOf,
  isFiltered,
  lastDays,
  minutesOf,
  segmentApps,
  segmentCategories,
  shiftDay,
} from "./browse";

function seg(appId: string, categoryId: string, start: string, end: string): AppSegment {
  return {
    startedAt: `2026-11-25T${start}:00+09:00`,
    endedAt: `2026-11-25T${end}:00+09:00`,
    appId,
    appName: appId,
    appProcess: appId,
    categoryId,
  };
}

/** 本机时区下 2026-11-`day` 的 h 点 m 分。 */
function at(day: number, h: number, m = 0): string {
  return new Date(2026, 10, day, h, m).toISOString();
}

function mark(sessionId: number, startedAt: string): HitMark {
  return { sessionId, startedAt };
}

const BAR = [
  seg("chrome", "browse", "09:00", "09:20"),
  seg("code", "code", "09:20", "10:00"),
  seg("chrome", "browse", "10:00", "10:30"),
];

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

  // 后端用 "00:00" 表示一天结束，页面上写 24:00
  it("reads and writes hours that last until the end of the day", () => {
    expect(minutesOf({ from: "18:00", to: "00:00" })).toEqual([1080, 1440]);
    expect(minutesOf({ from: "00:00", to: "06:00" })).toEqual([0, 360]);
    expect(hoursOf([1080, 1440])).toEqual({ from: "18:00", to: "00:00" });
    expect(hoursLabel({ from: "18:00", to: "00:00" })).toBe("18:00 – 24:00");
  });

  // 同一应用的几段加在一起，用得久的排前面
  it("lists the apps of a day, the longest used first", () => {
    expect(segmentApps(BAR).map((a) => [a.appId, a.minutes])).toEqual([
      ["chrome", 50],
      ["code", 40],
    ]);
  });

  it("lists the categories of a day in the given order", () => {
    expect(segmentCategories(BAR, ["code", "talk", "browse"])).toEqual(["code", "browse"]);
  });

  // 换了一天、选中的应用那天没用过，菜单里也要留着它，才能取消
  it("keeps what is picked in the menus, even when the days lack it", () => {
    const options = filterOptions(BAR, { ...NO_PICKS, apps: ["slack"], categories: ["talk"] }, [
      "code",
      "talk",
      "browse",
    ]);
    expect(options.apps.map((a) => a.appId)).toEqual(["chrome", "code", "slack"]);
    expect(options.categoryIds).toEqual(["code", "browse", "talk"]);
  });

  // 按本机的钟点分组，没有截图的小时不出现
  it("groups the screenshots of a day by clock hour", () => {
    const shot = (time: string): Screenshot => ({
      screenshotPath: `/${time}.jpg`,
      capturedAt: time,
      windowTitle: "",
      appId: "code",
      appName: "code",
      appProcess: "code",
      categoryId: "code",
    });
    const hours = byHour([at(25, 9, 5), at(25, 9, 40), at(25, 14)].map(shot));
    expect(hours.map((h) => [h.hour, h.shots.length])).toEqual([
      [9, 2],
      [14, 1],
    ]);
  });

  // 看命中前后：前后各半小时，取到 5 分钟的整格，不超出这一天
  it("looks half an hour around a hit, inside its day", () => {
    expect(hoursAround(at(25, 14, 7), at(25, 14, 48))).toEqual({ from: "13:35", to: "15:20" });
    expect(hoursAround(at(25, 0, 10), at(25, 0, 20))).toEqual({ from: "00:00", to: "00:50" });
    expect(hoursAround(at(25, 23, 50), at(25, 23, 58))).toEqual({ from: "23:20", to: "00:00" });
  });

  // 命中分布每天一行：按本机日期分天，新的在前
  it("groups the hits by day, the newest day first", () => {
    const days = hitsByDay([mark(3, at(25, 14)), mark(2, at(25, 9)), mark(1, at(23, 10))]);
    expect([...days].map(([day, hits]) => [day, hits.map((h) => h.sessionId)])).toEqual([
      ["2026-11-25", [3, 2]],
      ["2026-11-23", [1]],
    ]);
  });

  // 颜色条一次最多取 31 天：隔得近的几天一次取，隔得远的另取一次
  it("asks for the color bars in ranges of at most 31 days", () => {
    expect(barRanges(["2026-11-30", "2026-11-20", "2026-10-31", "2026-10-30"])).toEqual([
      { from: "2026-10-31", to: "2026-11-30" },
      { from: "2026-10-30", to: "2026-10-30" },
    ]);
    expect(barRanges([])).toEqual([]);
  });

  // 挨得太近的点画成一个，不然叠在一起点不准
  it("joins hits that are too close into one dot", () => {
    const marks = [mark(3, at(25, 14, 8)), mark(2, at(25, 14, 3)), mark(1, at(25, 9))];
    expect(
      hitDots(marks, "2026-11-25", 10).map((d) => [d.minute, d.hits.map((h) => h.sessionId)]),
    ).toEqual([
      [848, [3, 2]],
      [540, [1]],
    ]);
  });

  it("counts the last days with today", () => {
    expect(lastDays(1, "2026-11-25")).toEqual({ from: "2026-11-25", to: "2026-11-25" });
    expect(lastDays(7, "2026-11-25")).toEqual({ from: "2026-11-19", to: "2026-11-25" });
  });

  it("tells picks that narrow from picks that do not", () => {
    expect(isFiltered(NO_PICKS)).toBe(false);
    expect(isFiltered({ ...NO_PICKS, apps: ["code"] })).toBe(true);
    expect(isFiltered({ ...NO_PICKS, hours: { from: "00:00", to: "06:00" } })).toBe(true);
  });
});
