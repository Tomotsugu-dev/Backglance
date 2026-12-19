import { describe, expect, it } from "vitest";
import {
  normalizeSelection,
  resolveDeviceId,
  selectionFor,
  type SelectableDevice,
} from "./deviceSelection";

const device = (id: string, current = false): SelectableDevice => ({ id, current });

// 用户眼里的结果：整理过存的选择以后，日统计查的是哪台设备
function queriedDevice(stored: string, devices: SelectableDevice[]): string | undefined {
  return resolveDeviceId(normalizeSelection(stored, devices), devices);
}

describe("device selection", () => {
  it("keeps another device's id when this device's id changes", () => {
    const stored = selectionFor(device("C"));

    const after = [device("A"), device("B", true), device("C")];
    expect(queriedDevice(stored, after)).toBe("C");
  });

  it("leaves a stored id of another device unchanged", () => {
    const devices = [device("A"), device("B", true)];
    expect(normalizeSelection("A", devices)).toBe("A");
  });

  it("falls back to this device when the stored device is gone", () => {
    const devices = [device("A", true)];
    expect(queriedDevice("gone", devices)).toBe("A");
  });

  it("queries every device when all is stored", () => {
    const devices = [device("A", true), device("B")];
    expect(normalizeSelection("all", devices)).toBe("all");
    expect(resolveDeviceId("all", devices)).toBeUndefined();
  });

  it("waits for the device list before changing the stored value", () => {
    expect(normalizeSelection("gone", [])).toBe("gone");
    expect(normalizeSelection("self", [])).toBe("self");
  });

  it("queries this device when nothing was stored before", () => {
    const devices = [device("A", true), device("B")];
    expect(queriedDevice("self", devices)).toBe("A");
  });
});
