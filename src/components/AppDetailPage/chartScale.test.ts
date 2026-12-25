import { describe, expect, it } from "vitest";
import {
  barPercent,
  emptyBuckets,
  fullMinutes,
  isLowChart,
  isMonthTick,
  shownMinutes,
} from "./chartScale";

describe("应用页时间图的满格", () => {
  it("日统计至少 1 小时", () => {
    expect(fullMinutes("today", 0)).toBe(60);
    expect(fullMinutes("today", 60)).toBe(60);
  });

  it("几台设备加起来超过 1 小时，往上凑，60 分和 90 分不会画成一样高", () => {
    const full = fullMinutes("today", 90);
    expect(full).toBe(90);
    expect(fullMinutes("today", 91)).toBe(105);
    expect(barPercent(60 * 60, full)).toBeLessThan(barPercent(90 * 60, full));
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

// 只用了 20 秒的应用，排行里没有它；大数字、名单和柱子都要写 1 分钟，不能一处写 0
it("用过就至少算 1 分钟，没用过才是 0", () => {
  expect(shownMinutes(20)).toBe(1);
  expect(shownMinutes(0)).toBe(0);
  expect(shownMinutes(150)).toBe(3);
});

describe("还没查到时的空图", () => {
  const now = new Date(2026, 11, 25, 9);

  it("日 24 格、周 7 格、月按那个月的天数", () => {
    expect(emptyBuckets("today", 0, now)).toHaveLength(24);
    expect(emptyBuckets("week", 0, now).map((b) => b.key)).toEqual([
      "2026-12-21",
      "2026-12-22",
      "2026-12-23",
      "2026-12-24",
      "2026-12-25",
      "2026-12-26",
      "2026-12-27",
    ]);
    expect(emptyBuckets("month", 0, now)).toHaveLength(31);
    expect(emptyBuckets("month", -1, now)).toHaveLength(30);
  });
});
