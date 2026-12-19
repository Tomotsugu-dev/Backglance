import { describe, expect, it } from "vitest";
import {
  isSelected,
  normalizeSelection,
  resolveDeviceId,
  selectedDevice,
  selectionFor,
  type SelectableDevice,
} from "./deviceSelection";

const device = (id: string, current = false): SelectableDevice => ({ id, current });

// 用户眼里的结果：整理过存的选择以后，日统计查的是哪台设备
function queriedDevice(stored: string, devices: SelectableDevice[]): string | undefined {
  return resolveDeviceId(normalizeSelection(stored, devices), devices);
}

describe("device selection", () => {
  // #436：本机编号从 A 变成 B，A 还留在列表里成了「其他设备」
  it("follows the new id after this device's id changes", () => {
    const stored = selectionFor(device("A", true));

    const after = [device("A"), device("B", true)];
    expect(queriedDevice(stored, after)).toBe("B");
  });

  it("turns a stored id that equals this device into self", () => {
    const devices = [device("A", true), device("B")];
    expect(normalizeSelection("A", devices)).toBe("self");
  });

  it("checks this device when self is stored", () => {
    const self = device("A", true);
    const devices = [self, device("B")];
    expect(isSelected("self", self)).toBe(true);
    expect(isSelected("self", devices[1])).toBe(false);
    expect(selectedDevice("self", devices)).toBe(self);
  });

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
