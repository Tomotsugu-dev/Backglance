// 主窗口「选哪台设备」的规则：存什么、怎么换算成查询用的设备编号、下拉框里勾哪一项。
// 都是纯函数，方便在 node 环境里测；deviceFilter.tsx 和 DevicePicker.tsx 调用它们。

/**
 * 存下来的选择："self"、"all"，或另一台设备的编号。
 *
 * 选本机时存 "self" 而不是本机编号：本机编号会变，存了编号就会停在旧编号上。
 */
export type DeviceFilterValue = string;

/** 规则只用到设备的编号和是不是本机。 */
export interface SelectableDevice {
  id: string;
  current: boolean;
}

function selfOf<D extends SelectableDevice>(devices: readonly D[]): D | null {
  return devices.find((d) => d.current) ?? null;
}

/** 拿到设备列表后，把存的选择整理一遍；返回值和 `selected` 不同时要存回去。 */
export function normalizeSelection(
  selected: DeviceFilterValue,
  devices: readonly SelectableDevice[],
): DeviceFilterValue {
  // 列表还没加载出来，先不动
  if (devices.length === 0) return selected;
  if (selected === "all" || selected === "self") return selected;
  // 旧版本选本机时存的是本机编号；正好等于现在的本机就改存 "self"。
  // 不等于的不动：分不清是用户选的别的设备，还是换过编号的旧本机
  if (selected === selfOf(devices)?.id) return "self";
  // 选中的设备已经不在列表里了，退回本机
  if (!devices.some((d) => d.id === selected)) return "self";
  return selected;
}

/** 换算成查询用的设备编号；undefined 表示所有设备。 */
export function resolveDeviceId(
  selected: DeviceFilterValue,
  devices: readonly SelectableDevice[],
): string | undefined {
  if (selected === "all") return undefined;
  if (selected === "self") return selfOf(devices)?.id;
  return selected;
}

/** 在下拉框里点了 `device`，要存的值。 */
export function selectionFor(device: SelectableDevice): DeviceFilterValue {
  return device.current ? "self" : device.id;
}

/** 下拉框里 `device` 这一项要不要打勾。 */
export function isSelected(selected: DeviceFilterValue, device: SelectableDevice): boolean {
  if (selected === "self") return device.current;
  return selected === device.id;
}

/** 下拉框标题显示的设备；所有设备或找不到时返回 null。 */
export function selectedDevice<D extends SelectableDevice>(
  selected: DeviceFilterValue,
  devices: readonly D[],
): D | null {
  if (selected === "all") return null;
  if (selected === "self") return selfOf(devices);
  return devices.find((d) => d.id === selected) ?? null;
}
