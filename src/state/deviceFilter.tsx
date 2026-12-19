import {
  createContext,
  useCallback,
  useContext,
  useEffect,
  useMemo,
  useState,
  type ReactNode,
} from "react";
import { api, type DeviceRow } from "../api/hindsight";
import { logError } from "../lib/logger";
import { DEVICE_SELECTED_KEY } from "./deviceFilterKey";
import { normalizeSelection, resolveDeviceId, type DeviceFilterValue } from "./deviceSelection";
import { getUiState, setUiState } from "./uiState";

export type { DeviceFilterValue };

export interface Device {
  id: string;
  name: string;
  color: string;
  icon: string;
  current: boolean;
  /** 最后一次见到该设备活动；远端设备靠 sync 推过来的 last_seen_at，未同步过为 null */
  lastSeenAt: string | null;
  /** 这台设备的版本太旧，要更新（ADR-0024） */
  outdated: boolean;
}

interface DeviceFilterState {
  devices: Device[];
  selected: DeviceFilterValue;
  /** 给 API hook 用：selected==="all" 返回 undefined（聚合所有设备） */
  selectedDeviceId: string | undefined;
  selfId: string | null;
  setSelected: (id: DeviceFilterValue) => void;
  renameSelf: (newName: string) => void;
  recolorSelf: (color: string) => void;
  reiconSelf: (icon: string) => void;
  /** 当前 self 设备最新元信息（来自 devices 表） */
  self: Device | null;
  reload: () => Promise<void>;
}

const DeviceFilterContext = createContext<DeviceFilterState | null>(null);

function rowToDevice(row: DeviceRow): Device {
  return {
    id: row.deviceId,
    name: row.displayName,
    color: row.color,
    icon: row.icon,
    current: row.isSelf,
    lastSeenAt: row.lastSeenAt,
    outdated: row.outdated,
  };
}

export function DeviceFilterProvider({ children }: { children: ReactNode }) {
  const [devices, setDevices] = useState<Device[]>([]);
  const [selected, setSelectedState] = useState<DeviceFilterValue>(
    () => (getUiState(DEVICE_SELECTED_KEY) as DeviceFilterValue) ?? "self",
  );

  const reload = useCallback(async () => {
    try {
      const rows = await api.listDevices();
      setDevices(rows.map(rowToDevice));
    } catch (e) {
      logError("devices.list", e);
    }
  }, []);

  useEffect(() => {
    void reload();
  }, [reload]);

  const self = useMemo<Device | null>(() => devices.find((d) => d.current) ?? null, [devices]);
  const selfId = self?.id ?? null;

  const setSelected = useCallback((id: DeviceFilterValue) => {
    setSelectedState(id);
    setUiState(DEVICE_SELECTED_KEY, id);
  }, []);

  // 设备列表变了就按规则整理存的选择，规则见 deviceSelection.ts
  useEffect(() => {
    const next = normalizeSelection(selected, devices);
    if (next !== selected) setSelected(next);
  }, [devices, selected, setSelected]);

  const selectedDeviceId = useMemo(() => resolveDeviceId(selected, devices), [selected, devices]);

  const renameSelf = useCallback((newName: string) => {
    const trimmed = newName.trim();
    if (!trimmed) return;
    void api
      .updateSelfDevice(trimmed, undefined, undefined)
      .then((row) => {
        setDevices((prev) => prev.map((d) => (d.id === row.deviceId ? rowToDevice(row) : d)));
      })
      .catch((e) => logError("devices.renameSelf", e));
  }, []);

  const recolorSelf = useCallback((color: string) => {
    void api
      .updateSelfDevice(undefined, color, undefined)
      .then((row) => {
        setDevices((prev) => prev.map((d) => (d.id === row.deviceId ? rowToDevice(row) : d)));
      })
      .catch((e) => logError("devices.recolorSelf", e));
  }, []);

  const reiconSelf = useCallback((icon: string) => {
    void api
      .updateSelfDevice(undefined, undefined, icon)
      .then((row) => {
        setDevices((prev) => prev.map((d) => (d.id === row.deviceId ? rowToDevice(row) : d)));
      })
      .catch((e) => logError("devices.reiconSelf", e));
  }, []);

  // memo 化与其它四个 provider 对齐：所有回调已 useCallback 稳定，self/selectedDeviceId
  // 已 useMemo，避免每次 render 造新 value 把全部消费方（Today/Week/Month/DevicePicker…）带着重渲染
  const value = useMemo<DeviceFilterState>(
    () => ({
      devices,
      selected,
      selectedDeviceId,
      selfId,
      setSelected,
      renameSelf,
      recolorSelf,
      reiconSelf,
      self,
      reload,
    }),
    [
      devices,
      selected,
      selectedDeviceId,
      selfId,
      setSelected,
      renameSelf,
      recolorSelf,
      reiconSelf,
      self,
      reload,
    ],
  );

  return <DeviceFilterContext.Provider value={value}>{children}</DeviceFilterContext.Provider>;
}

// hook 跟 Provider 同文件是有意为之——消费方一次 import 解决，dev 期 fast refresh
// 在改动 Provider 时退化为整页刷新（state 文件极少改动，影响可接受）。
// eslint-disable-next-line react-refresh/only-export-components
export function useDeviceFilter(): DeviceFilterState {
  const ctx = useContext(DeviceFilterContext);
  if (!ctx) throw new Error("useDeviceFilter must be used within DeviceFilterProvider");
  return ctx;
}
