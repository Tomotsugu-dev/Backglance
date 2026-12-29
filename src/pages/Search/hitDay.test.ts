import { describe, expect, it } from "vitest";
import type { AppSegment, MemorySearchHit, Screenshot } from "../../api/hindsight";
import { hitDayOf, type HitDay } from "./hitDay";
import { stepShot, type Place } from "./stretches";

const DAY = "2026-11-25";
/** 本机时区下当天 9 点后第 minute 分钟（可带小数）。 */
const at = (minute: number) => new Date(2026, 10, 25, 9, 0, minute * 60).toISOString();
const app = (name: string) => ({
  appId: `${name}-group`,
  appName: name,
  appProcess: name,
  categoryId: "code",
});

/** 从第 from 分钟用到第 to 分钟。 */
const used = (name: string, from: number, to: number): AppSegment => ({
  startedAt: at(from),
  endedAt: at(to),
  ...app(name),
});
const shot = (name: string, minute: number): Screenshot => ({
  screenshotPath: `/${name}-${minute}.jpg`,
  capturedAt: at(minute),
  windowTitle: name,
  ...app(name),
});
/** 第 minute 分钟的一条命中。path 是 null 就是没有截图。 */
const hitAt = (name: string, minute: number, path: string | null): MemorySearchHit => ({
  sessionId: 1,
  appProcess: name,
  windowTitle: name,
  startedAt: at(minute),
  endedAt: at(minute + 1),
  snippet: "",
  screenshotPath: path,
  capturedAt: path === null ? null : at(minute),
  fromThisDevice: true,
});

const segments = [used("A", 0, 10), used("B", 10, 20), used("C", 40, 60)];
const shots = [shot("A", 0), shot("A", 5), shot("B", 10), shot("C", 40)];
const open = (hit: MemorySearchHit) => hitDayOf({ day: DAY, segments, shots }, hit);

const path = (place: Place | null) => place?.shot?.screenshotPath ?? null;
/** 命中的前一张、它自己、后一张。 */
const around = (day: HitDay) => [
  path(stepShot(day.stretches, day.hit, -1)),
  path(day.hit),
  path(stepShot(day.stretches, day.hit, 1)),
];

describe("hitDayOf", () => {
  // 平常的命中：就是当天列表里的那张，不多出一张
  it("finds the screenshot of the hit in its day", () => {
    const day = open(hitAt("A", 5, "/A-5.jpg"));
    expect(around(day)).toEqual(["/A-0.jpg", "/A-5.jpg", "/B-10.jpg"]);
    expect(day.stretches.flatMap((s) => s.shots)).toHaveLength(shots.length);
  });

  // 「不计入统计」的应用搜得到，当天的列表里没有：按时间放进去，翻走了还能翻回来
  it("puts a hit that the day does not list at its time", () => {
    const day = open(hitAt("Hidden", 30, "/hidden.jpg"));
    expect(around(day)).toEqual(["/B-10.jpg", "/hidden.jpg", "/C-40.jpg"]);
    expect(day.hit.stretch).toMatchObject({ appName: "Hidden", minutes: 0 });
    const next = stepShot(day.stretches, day.hit, 1)!;
    expect(path(stepShot(day.stretches, next, -1))).toBe("/hidden.jpg");
  });

  // 落在别的应用正在用的那一段里：排在那段的截图中间，不另起一段
  it("puts such a hit between the screenshots of the stretch around it", () => {
    const day = open(hitAt("Hidden", 3, "/hidden.jpg"));
    expect(around(day)).toEqual(["/A-0.jpg", "/hidden.jpg", "/A-5.jpg"]);
    expect(day.stretches).toHaveLength(3);
  });

  // 只有标题对上的命中没有截图，显示文字；同一时刻的截图是它的下一张
  it("puts a hit without a picture before the screenshot of the same time", () => {
    const day = open(hitAt("A", 5, null));
    expect(around(day)).toEqual(["/A-0.jpg", "", "/A-5.jpg"]);
  });

  // 时间条要够长，命中不能落在外面；一天什么都没记录也能打开
  it("makes the bar reach the hit", () => {
    const [from, to] = open(hitAt("Hidden", 12 * 60, "/hidden.jpg")).win;
    expect(from).toBeLessThanOrEqual(9 * 60);
    expect(to).toBeGreaterThanOrEqual(21 * 60);
    const empty = hitDayOf({ day: DAY, segments: [], shots: [] }, hitAt("A", 5, null));
    expect(around(empty)).toEqual([null, "", null]);
  });
});
