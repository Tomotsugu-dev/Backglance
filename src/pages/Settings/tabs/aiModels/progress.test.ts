import { describe, expect, it } from "vitest";
import { progressShare } from "./progress";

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
