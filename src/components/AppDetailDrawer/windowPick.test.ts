import { describe, expect, it } from "vitest";
import type { TitleUsage } from "../../api/hindsight";
import {
  ignoreImpact,
  pickBuckets,
  pickExists,
  pickSecs,
  samePick,
  type WindowPick,
} from "./windowPick";

const row = (title: string, host: string | null, buckets: Record<string, number>): TitleUsage => ({
  title,
  host,
  secs: Object.values(buckets).reduce((sum, s) => sum + s, 0),
  buckets: Object.entries(buckets).map(([key, secs]) => ({ key, secs })),
});

const APP = "Visual Studio Code";
// 同一个窗口，有的带应用名后缀，有的不带
const EDITOR = [
  row("round.rs — backglance — Visual Studio Code", null, { "9": 600, "10": 900 }),
  row("round.rs — backglance", null, { "10": 300, "14": 60 }),
  row("TODO.md — backglance", null, { "9": 120 }),
];
const BROWSER = [
  row("Pull requests", "github.com", { "9": 600 }),
  row("Issues", "github.com", { "9": 60, "11": 300 }),
  row("Pull requests", "gitlab.com", { "12": 100 }),
  row("", null, { "13": 30 }),
  row("新标签页", "", { "13": 10 }),
];
const ROUND: WindowPick = { host: null, title: "round.rs — backglance" };

describe("pickBuckets", () => {
  it("adds up every raw title that makes one row", () => {
    expect([...pickBuckets(EDITOR, ROUND, APP)]).toEqual([
      ["9", 600],
      ["10", 1200],
      ["14", 60],
    ]);
    expect(pickSecs(EDITOR, ROUND, APP)).toBe(1860);
  });

  it("takes a whole site, or one page of it", () => {
    const site: WindowPick = { host: "github.com" };
    expect([...pickBuckets(BROWSER, site, "Chrome")]).toEqual([
      ["9", 660],
      ["11", 300],
    ]);
    const page: WindowPick = { host: "github.com", title: "Pull requests" };
    expect([...pickBuckets(BROWSER, page, "Chrome")]).toEqual([["9", 600]]);
  });

  it("puts pages without a site together", () => {
    expect(pickSecs(BROWSER, { host: null }, "Chrome")).toBe(40);
  });
});

describe("pickExists", () => {
  it("finds the same row on another day, whatever its place", () => {
    expect(pickExists([...EDITOR].reverse(), ROUND, APP)).toBe(true);
    expect(pickExists(EDITOR.slice(2), ROUND, APP)).toBe(false);
  });

  it("keeps a page without a site apart from the same title on a site", () => {
    // 有些天没识别出域名：那天的「Issues」不是 github.com 的「Issues」
    const page: WindowPick = { host: null, title: "Issues" };
    expect(pickExists(BROWSER, page, "Chrome")).toBe(false);
    expect(pickSecs(BROWSER, page, "Chrome")).toBe(0);
    expect(pickExists(BROWSER, { host: "github.com", title: "Issues" }, "Chrome")).toBe(true);
  });

  it("has no row for pages without a site when the list is not grouped by site", () => {
    const plain = BROWSER.filter((r) => !r.host).map((r) => ({ ...r, host: null }));
    expect(pickExists(plain, { host: null }, "Chrome")).toBe(false);
    expect(pickExists(plain, { host: null, title: "" }, "Chrome")).toBe(true);
    expect(pickExists(BROWSER, { host: null }, "Chrome")).toBe(true);
  });
});

describe("samePick", () => {
  it("tells a site from a page of it, and pages of two sites apart", () => {
    const page: WindowPick = { host: "github.com", title: "Pull requests" };
    expect(samePick(page, { ...page })).toBe(true);
    expect(samePick(page, { ...page, host: "gitlab.com" })).toBe(false);
    expect(samePick(page, { host: "github.com" })).toBe(false);
    expect(samePick({ host: null }, { host: null })).toBe(true);
    expect(samePick(page, null)).toBe(false);
    expect(samePick(null, null)).toBe(true);
  });
});

describe("ignoreImpact", () => {
  it("matches raw titles like the backend, also the app name at the end", () => {
    // 「code」在第一条的后缀里也有：round.rs 那一行会变少，但不会消失
    expect(ignoreImpact(EDITOR, "Code", APP)).toEqual({ secs: 1500, rows: 1 });
    expect(ignoreImpact(EDITOR, "backglance", APP)).toEqual({ secs: 1980, rows: 2 });
  });

  it("never matches a blank keyword", () => {
    expect(ignoreImpact(EDITOR, "  ", APP)).toEqual({ secs: 0, rows: 0 });
  });

  it("counts the same title on two sites as two rows", () => {
    expect(ignoreImpact(BROWSER, "pull", "Chrome")).toEqual({ secs: 700, rows: 2 });
  });
});
