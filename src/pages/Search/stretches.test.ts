import { describe, expect, it } from "vitest";
import type { AppSegment, Screenshot } from "../../api/hindsight";
import {
  nearestShot,
  nearestStretch,
  stepLine,
  stepShot,
  stretchesOf,
  titleOf,
  type Place,
  type Stretch,
} from "./stretches";

const DAY = "2026-11-25";
const H9 = 9 * 60;
/** 本机时区下当天 9 点后第 minute 分钟（可带小数）。 */
const at = (minute: number) => new Date(2026, 10, 25, 9, 0, minute * 60).toISOString();
const app = (name: string) => ({
  appId: name,
  appName: name,
  appProcess: name,
  categoryId: "code",
});

/** 从第 from 分钟用到第 to 分钟。 */
const use = (name: string, from: number, to: number): AppSegment => ({
  startedAt: at(from),
  endedAt: at(to),
  ...app(name),
});
const shot = (name: string, minute: number, windowTitle = name): Screenshot => ({
  screenshotPath: `/${name}-${minute}.jpg`,
  capturedAt: at(minute),
  windowTitle,
  ...app(name),
});

/** 一段写成「应用 起-止 分钟数」。 */
const text = (s: Stretch) => `${s.appName} ${s.from - H9}-${s.to - H9} ${s.minutes}`;
const list = (segments: AppSegment[], shots: Screenshot[] = [], onlyApp: string | null = null) =>
  stretchesOf(segments, shots, DAY, onlyApp);
/** 一行写成「应用 标题 分钟」。 */
const lines = (s: Stretch) => s.lines.map((l) => `${l.appName} ${l.title} ${l.at - H9}`);

describe("stretchesOf", () => {
  // 换一个应用就是新的一段，时间不重叠
  it("starts a new stretch for another app", () => {
    const day = list([use("A", 0, 10), use("B", 10, 13), use("A", 13, 20)]);
    expect(day.map(text)).toEqual(["A 0-10 10", "B 10-13 3", "A 13-20 7"]);
  });

  // 切出去不到一分钟又回来，还是同一段；时长只算在这个应用里的
  it("keeps the stretch when the user is back within a minute", () => {
    const day = list([use("A", 0, 10), use("B", 10, 10.5), use("C", 10.5, 11), use("A", 11, 20)]);
    expect(day.map(text)).toEqual(["A 0-20 19"]);
  });

  // 切出去就没回来，不能算在前一个应用里
  it("does not put the next app into the stretch before it", () => {
    const day = list([use("A", 0, 10), use("B", 10, 10.5), use("C", 10.5, 20)]);
    expect(day.map(text)).toEqual(["A 0-10 10", "B 10-10.5 0.5", "C 10.5-20 9.5"]);
  });

  // 中间没有任何记录：歇得短算同一段，歇得久另起一段
  it("ends a stretch after a long pause", () => {
    const day = list([use("A", 0, 10), use("A", 14, 20), use("A", 40, 50)]);
    expect(day.map(text)).toEqual(["A 0-20 16", "A 40-50 10"]);
  });

  // 浏览器一段里开过不同分类的网站，颜色跟着用得最久的那类
  it("takes the category with the most minutes", () => {
    const [a, b, c] = [use("web", 0, 2), use("web", 2, 5), use("web", 5, 7)];
    const work = { ...a, categoryId: "work" };
    const video = { ...b, categoryId: "video" };
    expect(list([work, video])[0].categoryId).toBe("video");
    expect(list([work, video, { ...c, categoryId: "work" }])[0].categoryId).toBe("work");
  });

  // 行上写的是哪个应用，点开先看到的就是哪个应用的截图
  it("shows the app itself first, not one that was open for a moment", () => {
    const segments = [use("A", 0, 10), use("B", 10, 10.5), use("A", 10.5, 20)];
    expect(list(segments, [shot("B", 10), shot("A", 12)])[0].first?.appId).toBe("A");
    expect(list(segments, [shot("B", 10)])[0].first).toBeNull();
  });

  // 同一时刻两个应用交接时，截图归它自己的应用
  it("gives a screenshot to its own app", () => {
    const day = list([use("A", 0, 5), use("B", 5, 15)], [shot("A", 0), shot("B", 5)]);
    expect(day.map((s) => s.shots.map((x) => x.appId))).toEqual([["A"], ["B"]]);
  });
});

describe("the lines of a stretch", () => {
  // 回到看过的窗口也要再写一行，不然读起来先后不对
  it("lists what was open in the order of time", () => {
    const shots = [shot("A", 0, "x"), shot("A", 3, "y"), shot("A", 6, "x")];
    expect(lines(list([use("A", 0, 10)], shots)[0])).toEqual(["A x 0", "A y 3", "A x 6"]);
  });

  // 不到 20 秒的不占一行，但左右键还翻得到
  it("keeps a very short window in the line before it", () => {
    const shots = [shot("A", 0, "x"), shot("A", 3, "y"), shot("A", 3.25, "z")];
    const [stretch] = list([use("A", 0, 10)], shots);
    expect(lines(stretch)).toEqual(["A x 0", "A z 3.25"]);
    expect(stretch.lines[0].shots).toHaveLength(2);
  });

  it("names the other apps that were open in between", () => {
    const segments = [use("A", 0, 10), use("B", 10, 10.5), use("A", 10.5, 20)];
    const shots = [shot("A", 0, "x"), shot("B", 10, "y"), shot("A", 10.5, "x")];
    expect(lines(list(segments, shots)[0])).toEqual(["A x 0", "B y 10", "A x 10.5"]);
    // 没有截图也写出来，免得以为没用过
    expect(lines(list(segments, [shots[0]])[0])).toEqual(["A x 0", "B  10"]);
  });
});

describe("one app alone", () => {
  const segments = [use("A", 0, 10), use("B", 10, 10.5), use("A", 10.5, 20), use("B", 20, 30)];
  const shots = [shot("A", 0), shot("B", 10), shot("A", 12), shot("B", 20)];

  // 只看一个应用时，它自己的每一段和不筛选时一样
  it("keeps the stretches of the app as they are", () => {
    expect(list(segments, shots, "A").map(text)).toEqual(["A 0-20 19.5"]);
    expect(list(segments, shots, "A")[0].shots.map((s) => s.appId)).toEqual(["A", "A"]);
  });

  // 藏在别的应用那一段里的短暂使用，这时要单独列出来
  it("also lists its short uses inside other stretches", () => {
    expect(list(segments, shots, "B").map(text)).toEqual(["B 10-10.5 0.5", "B 20-30 10"]);
  });
});

describe("moving through the day", () => {
  const day = list(
    [use("A", 0, 10), use("B", 10, 20), use("C", 20, 30)],
    [shot("A", 0, "x"), shot("A", 5, "y"), shot("C", 20)],
  );
  const start: Place = { stretch: day[0], shot: day[0].shots[0] };
  const name = (p: Place | null) => p && `${p.stretch.appName} ${p.shot?.windowTitle ?? "-"}`;

  // 左右键按时间翻截图，没有截图的段跳过去，到头就停
  it("steps through the screenshots over the ends of a stretch", () => {
    const second = stepShot(day, start, 1)!;
    const third = stepShot(day, second, 1)!;
    expect([second, third, stepShot(day, third, 1)].map(name)).toEqual(["A y", "C C", null]);
    expect(name(stepShot(day, third, -1))).toBe("A y");
    expect(stepShot(day, start, -1)).toBeNull();
    expect(name(stepShot(day, { stretch: day[1], shot: null }, -1))).toBe("A y");
  });

  // 上下键走列表里看得见的每一行，没有截图的段也停
  it("steps through the lines that are on the screen", () => {
    const second = stepLine(day, start, 1)!;
    const third = stepLine(day, second, 1)!;
    expect([second, third, stepLine(day, third, 1)].map(name)).toEqual(["A y", "B -", "C C"]);
    expect(name(stepLine(day, third, -1))).toBe("A x");
  });

  it("finds the stretch and the screenshot closest to a time", () => {
    expect(nearestStretch(day, H9 + 12)).toMatchObject({ stretch: { appName: "B" }, away: 0 });
    expect(nearestStretch(day, H9 + 42)).toMatchObject({ stretch: { appName: "C" }, away: 12 });
    expect(nearestStretch([], H9)).toBeNull();
    expect(nearestShot(day[0].shots, DAY, H9 + 4)?.windowTitle).toBe("y");
    expect(nearestShot([], DAY, H9)).toBeNull();
  });
});

describe("titleOf", () => {
  // 应用名已经写在旁边；未读数一直在变，会把同一个窗口拆成好几行
  it("leaves out the app name and the unread count", () => {
    expect(titleOf(shot("Code", 0, "a.rs - Code"))).toBe("a.rs");
    expect(titleOf(shot("Mail", 0, "(12) Inbox"))).toBe("Inbox");
    expect(titleOf(shot("Mail", 0, "Mail (3)"))).toBe("");
  });
});
