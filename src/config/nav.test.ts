// 页面标题旁的锚点按路径找侧栏项，规则和侧栏高亮一样
import { describe, expect, it } from "vitest";
import { AI_SETTINGS_REDIRECTS, NAV_ITEMS, ROUTES, navItemForPath } from "./nav";

/** 侧栏里路径是 path 的那一项 */
function item(path: string) {
  return NAV_ITEMS.find((nav) => nav.path === path);
}

describe("navItemForPath", () => {
  it("每个侧栏项的路径都找到它自己", () => {
    for (const nav of NAV_ITEMS) {
      expect(navItemForPath(nav.path), nav.path).toBe(nav);
    }
  });

  it("子页面算到侧栏里对应的那一项", () => {
    expect(navItemForPath(`${ROUTES.aiSummary}/week`)).toBe(item(ROUTES.aiSummary));
    expect(navItemForPath(ROUTES.settingsPlugins)).toBe(item(ROUTES.settings));
    expect(navItemForPath(ROUTES.settingsAi)).toBe(item(ROUTES.settings));
    expect(navItemForPath(ROUTES.settingsAiSummary)).toBe(item(ROUTES.settings));
  });

  it("只按整段前缀匹配", () => {
    expect(navItemForPath("/weekly")).toBeUndefined();
    expect(navItemForPath("/aix")).toBeUndefined();
  });

  it("插件页不属于任何侧栏项，首页不会把它吞掉", () => {
    expect(navItemForPath(`${ROUTES.plugin}/demo`)).toBeUndefined();
  });
});

// AI 设置页和「设置 → AI 模型」并成了「设置 → AI」：旧地址都要落到新位置上对应的那个子标签
describe("AI_SETTINGS_REDIRECTS", () => {
  it("sends every old AI settings address to its sub-tab under Settings → AI", () => {
    expect(AI_SETTINGS_REDIRECTS).toEqual({
      "/ai/settings": "/settings/ai",
      "/ai/settings/models": "/settings/ai",
      "/ai/settings/external": "/settings/ai",
      "/ai/settings/general": "/settings/ai/summary",
      "/ai/settings/prompt": "/settings/ai/prompt",
      "/settings/models": "/settings/ai",
      "/settings/engine": "/settings/ai",
    });
  });

  it("names the sub-tabs of Settings → AI", () => {
    expect(ROUTES.settingsAi).toBe("/settings/ai");
    expect(ROUTES.settingsAiSummary).toBe("/settings/ai/summary");
    expect(ROUTES.settingsAiPrompt).toBe("/settings/ai/prompt");
  });
});
