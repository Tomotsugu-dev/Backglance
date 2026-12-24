import { describe, expect, it } from "vitest";
import { barPercent, fullMinutes, isLowChart, isMonthTick } from "./chartScale";

describe("应用页时间图的满格", () => {
  it("日统计固定 1 小时，和用了多久无关", () => {
    expect(fullMinutes("today", 0)).toBe(60);
    expect(fullMinutes("today", 413)).toBe(60);
  });

  it("周统计是所有应用合计最多的那天", () => {
    expect(fullMinutes("week", 560)).toBe(560);
  });

  it("月统计往上凑成双数小时，中间那条线落在整点", () => {
    expect(fullMinutes("month", 560)).toBe(600);
    expect(fullMinutes("month", 600)).toBe(600);
    expect(fullMinutes("month", 601)).toBe(720);
  });

  it("整段都没有记录时不会除以 0", () => {
    expect(barPercent(0, fullMinutes("week", 0))).toBe(0);
    expect(barPercent(0, fullMinutes("month", 0))).toBe(0);
  });
});

it("柱子不会高过满格", () => {
  expect(barPercent(30 * 60, 60)).toBe(50);
  expect(barPercent(90 * 60, 60)).toBe(100);
});

describe("柱顶写数字", () => {
  it("最高的也只有几分钟时写", () => {
    expect(isLowChart([180, 60, 0, 240], 60)).toBe(true);
  });

  it("有一根高的就都不写，免得高柱旁边冒出一个", () => {
    expect(isLowChart([20 * 60, 240], 60)).toBe(false);
  });

  it("一点记录都没有时不写", () => {
    expect(isLowChart([0, 0], 60)).toBe(false);
  });
});

it("月统计写 1 号、每 7 天和最后一天", () => {
  const days = Array.from({ length: 31 }, (_, i) => i + 1);
  expect(days.filter((d) => isMonthTick(d, 31))).toEqual([1, 7, 14, 21, 28, 31]);
  expect(days.slice(0, 28).filter((d) => isMonthTick(d, 28))).toEqual([1, 7, 14, 21, 28]);
});
