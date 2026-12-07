import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, it } from "vitest";
import { progressShare } from "./progress";
import { ProgressBar } from "./ProgressBar";

function bar(downloaded: number, total: number | null): string {
  return renderToStaticMarkup(createElement(ProgressBar, { label: "推理库", downloaded, total }));
}

// 引擎、OCR 组件和模型的下载都画这一个进度条
describe("ProgressBar", () => {
  it("fills by the share and shows both sizes", () => {
    const html = bar(7_672_607, 15_345_214);
    expect(html).toContain("width:50%");
    expect(html).toContain("推理库 · 7.3 / 14.6");
  });

  it("slides without a total", () => {
    const html = bar(1_048_576, null);
    expect(html).not.toContain("width:");
    expect(html).toContain("推理库 · 1.0 / ");
  });
});

describe("progressShare", () => {
  // 验收 8：有总量就按已下载除以总量画，最后正好画满
  it("divides what came in by the total", () => {
    expect(progressShare(0, 15_345_214)).toBe(0);
    expect(progressShare(7_672_607, 15_345_214)).toBe(0.5);
    expect(progressShare(15_345_214, 15_345_214)).toBe(1);
  });

  it("stops at full when more came in than the total", () => {
    expect(progressShare(16_000_000, 15_345_214)).toBe(1);
  });

  it("has no share without a total", () => {
    expect(progressShare(1_000, null)).toBeNull();
    expect(progressShare(1_000, 0)).toBeNull();
  });
});
