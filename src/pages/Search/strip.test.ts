import { describe, expect, it } from "vitest";
import type { DayStrip, StripSegment } from "../../api/hindsight";
import { NO_FILTER } from "./browse";
import { keeps, minuteOf, snapAt, stripWindow, tickMinutes } from "./strip";

/** 本机时区下 2026-11-25 第 `minute` 分钟的 RFC 3339。 */
function at(minute: number): string {
  return new Date(2026, 10, 25, 0, minute).toISOString();
}

function seg(groupId: string, categoryId: string, from: number, to: number): StripSegment {
  return {
    start: at(from),
    end: at(to),
    groupId,
    displayName: groupId,
    iconProcess: groupId,
    categoryId,
    shotTimes: [],
  };
}

function day(...segments: StripSegment[]): DayStrip {
  return { date: "2026-11-25", segments };
}

describe("strip", () => {
  // 一天的结束是 1440，不会变成第二天的 0
  it("counts minutes from the local midnight of the day", () => {
    expect(minuteOf(at(845), "2026-11-25")).toBe(845);
    expect(minuteOf(at(1440), "2026-11-25")).toBe(1440);
  });

  // 时间条两头取整点，覆盖所有活动
  it("spans whole hours around the activity", () => {
    expect(stripWindow(day(seg("a", "x", 550, 700), seg("b", "y", 900, 1145)), null)).toEqual([
      540, 1200,
    ]);
  });

  // 活动很短时至少显示 6 小时，免得一段被拉得很宽；到了一天的尽头就往前补
  it("shows at least six hours, and stays inside the day", () => {
    expect(stripWindow(day(seg("a", "x", 600, 660)), null)).toEqual([600, 960]);
    expect(stripWindow(day(seg("a", "x", 1380, 1430)), null)).toEqual([1080, 1440]);
  });

  // 选的时段在活动之外时，时间条也要把它画出来
  it("widens to show the picked clock", () => {
    expect(stripWindow(day(seg("a", "x", 600, 900)), [420, 480])).toEqual([420, 900]);
  });

  it("spans the whole day when nothing was recorded", () => {
    expect(stripWindow(day(), null)).toEqual([0, 1440]);
  });

  // 拖选落在 5 分钟的格子上，拖出界就停在两头
  it("snaps a drag to five minutes and keeps it on the strip", () => {
    expect(snapAt(0.5, [600, 720])).toBe(660);
    expect(snapAt(0.51, [600, 720])).toBe(660);
    expect(snapAt(-0.2, [600, 720])).toBe(600);
    expect(snapAt(1.3, [600, 720])).toBe(720);
  });

  it("labels fewer hours on a wider strip", () => {
    expect(tickMinutes([540, 900])).toEqual([540, 600, 660, 720, 780, 840, 900]);
    expect(tickMinutes([0, 1440])).toEqual([0, 180, 360, 540, 720, 900, 1080, 1260, 1440]);
  });

  // 选了应用或分类，其余的段变淡；时段不在这里判断
  it("keeps a segment that matches the picked apps and categories", () => {
    const chrome = seg("chrome", "browse", 600, 660);
    expect(keeps(chrome, NO_FILTER)).toBe(true);
    expect(keeps(chrome, { ...NO_FILTER, apps: ["code"] })).toBe(false);
    expect(keeps(chrome, { ...NO_FILTER, categories: ["browse"] })).toBe(true);
    expect(keeps(chrome, { ...NO_FILTER, clock: [0, 60] })).toBe(true);
  });
});
