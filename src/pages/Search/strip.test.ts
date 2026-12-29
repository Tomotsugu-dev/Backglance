import { describe, expect, it } from "vitest";
import type { AppSegment } from "../../api/hindsight";
import { NO_PICKS } from "./browse";
import { boxesPath, exactMinuteOf, keeps, minuteOf, stripWindow, tickMinutes } from "./strip";

const DAY = "2026-11-25";

/** 本机时区下 2026-11-25 第 `minute` 分钟的 RFC 3339。 */
function at(minute: number): string {
  return new Date(2026, 10, 25, 0, minute).toISOString();
}

function seg(appId: string, categoryId: string, from: number, to: number): AppSegment {
  return {
    startedAt: at(from),
    endedAt: at(to),
    appId,
    appName: appId,
    appProcess: appId,
    categoryId,
  };
}

describe("strip", () => {
  // 一天的结束是 1440，不会变成第二天的 0
  it("counts minutes from the local midnight of the day", () => {
    expect(minuteOf(at(845), DAY)).toBe(845);
    expect(minuteOf(at(1440), DAY)).toBe(1440);
  });

  // 颜色条两头取整点，覆盖所有活动
  it("spans whole hours around the activity", () => {
    expect(stripWindow([seg("a", "x", 550, 700), seg("b", "y", 900, 1145)], DAY, null)).toEqual([
      540, 1200,
    ]);
  });

  // 活动很短时至少显示 6 小时，免得一段被拉得很宽；到了一天的尽头就往前补
  it("shows at least six hours, and stays inside the day", () => {
    expect(stripWindow([seg("a", "x", 600, 660)], DAY, null)).toEqual([600, 960]);
    expect(stripWindow([seg("a", "x", 1380, 1430)], DAY, null)).toEqual([1080, 1440]);
  });

  // 选的时段在活动之外时，颜色条也要把它画出来
  it("widens to show the picked hours", () => {
    expect(stripWindow([seg("a", "x", 600, 900)], DAY, [420, 480])).toEqual([420, 900]);
  });

  it("spans the whole day when nothing was recorded", () => {
    expect(stripWindow([], DAY, null)).toEqual([0, 1440]);
  });

  // 分段要用到秒，不能先取整
  it("keeps the seconds as a fraction of a minute", () => {
    expect(exactMinuteOf(new Date(2026, 10, 25, 9, 0, 30).toISOString(), DAY)).toBe(540.5);
  });

  it("labels fewer hours on a wider bar", () => {
    expect(tickMinutes([540, 900])).toEqual([540, 600, 660, 720, 780, 840, 900]);
    expect(tickMinutes([0, 1440])).toEqual([0, 180, 360, 540, 720, 900, 1080, 1260, 1440]);
  });

  // 选了应用或分类，其余的段变淡
  it("keeps a segment that matches the picked apps and categories", () => {
    const chrome = seg("chrome", "browse", 600, 660);
    expect(keeps(chrome, NO_PICKS)).toBe(true);
    expect(keeps(chrome, { ...NO_PICKS, apps: ["code"] })).toBe(false);
    expect(keeps(chrome, { ...NO_PICKS, categories: ["browse"] })).toBe(true);
  });

  it("draws one box for each span", () => {
    expect(
      boxesPath([
        [10, 20],
        [30, 31],
      ]),
    ).toBe("M10 0H20V1H10ZM30 0H31V1H30Z");
  });
});
