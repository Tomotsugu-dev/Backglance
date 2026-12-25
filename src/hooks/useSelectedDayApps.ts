// Week / Month 页"点某一天柱子→筛选 apps 排行"用：lazy fetch 选中日期的 top apps，
// 复用 backend 既有的 get_day_apps（按相对今天的 dayOffset 查）。
// dayOffset === null → 不请求；dayOffset / deviceId 改变时取新值，旧的丢弃。

import { useEffect, useRef, useState } from "react";
import { api, type AppUsage } from "../api/hindsight";
import { useLiveBeat } from "../state/liveClock";
import { useUsageVersion } from "../state/usageVersion";

const MAX_CACHE = 16; // Week 7 + Month ~30 + 余量
/** 和 useDayCache 一样多：应用页的名单要列全，排行自己只先露 10 个 */
const MAX_APPS = 200;

interface State {
  /** 新的一天还没查到时，先留着上一次的，免得列表闪空 */
  apps: AppUsage[] | null;
  loading: boolean;
  /** `apps` 是哪一天、哪台设备的 */
  key: string | null;
  /** 哪一份没查到（查询出错） */
  failedKey: string | null;
}

function cacheKey(offset: number, deviceId: string | undefined): string {
  return `${offset}|${deviceId ?? ""}`;
}

export function useSelectedDayApps(
  dayOffset: number | null,
  deviceId?: string,
): Pick<State, "apps" | "loading"> & {
  /** `apps` 就是现在选中的这天、这台设备的；false = 还是上一次的 */
  ready: boolean;
  /** 没查到，而且是因为查询出错了；过 30 秒会再试 */
  failed: boolean;
} {
  const cacheRef = useRef<Map<string, AppUsage[]>>(new Map());
  const [state, setState] = useState<State>({
    apps: null,
    loading: false,
    key: null,
    failedKey: null,
  });
  /** 现在要的是哪一份；结果回来时对不上就不用 */
  const wantedRef = useRef("");
  /** 还没回来的请求；同一份不发第二次 */
  const inFlightRef = useRef<Set<string>>(new Set());

  // deviceId 切换 → 缓存全部失效
  const lastDeviceRef = useRef<string | undefined>(deviceId);
  if (lastDeviceRef.current !== deviceId) {
    cacheRef.current.clear();
    lastDeviceRef.current = deviceId;
  }

  // 跨午夜失效：键是相对 offset、后端按查询时刻解析——过夜后 offset=-2 从周一
  // 变成周二，不清就是"标签周二、数据周一"（同 createUsageCache 的翻转语义）
  const dayKeyRef = useRef(new Date().toDateString());
  const dayKey = new Date().toDateString();
  if (dayKeyRef.current !== dayKey) {
    cacheRef.current.clear();
    dayKeyRef.current = dayKey;
  }

  // 忽略了某个窗口 → 每一天的都要重查；手上的先留着
  const usage = useUsageVersion();
  const usageRef = useRef(usage);
  if (usageRef.current !== usage) {
    cacheRef.current.clear();
    usageRef.current = usage;
  }

  const wantedKey = dayOffset === null ? null : cacheKey(dayOffset, deviceId);
  const ready = wantedKey === null || state.key === wantedKey;
  const lastFailed = wantedKey !== null && state.failedKey === wantedKey;

  // 选中的是今天时每 30 秒重查：今天的用时一直在涨。查询出错的也这样再试，手上留着旧结果也一样
  const beat = useLiveBeat(dayOffset === 0 || lastFailed);

  useEffect(() => {
    if (dayOffset === null) {
      wantedRef.current = "";
      setState({ apps: null, loading: false, key: null, failedKey: null });
      return;
    }
    const key = cacheKey(dayOffset, deviceId);
    const request = `${dayKey}|${usage}|${key}`;
    wantedRef.current = request;
    // 今天的先拿旧的顶着，照样重查
    const cached = cacheRef.current.get(key);
    if (cached) {
      setState({ apps: cached, loading: false, key, failedKey: null });
      if (dayOffset !== 0) return;
    } else {
      setState((prev) => ({ ...prev, loading: true }));
    }

    // 比 30 秒还慢的查询：接着等它，不丢掉重来，不然永远等不到结果
    if (inFlightRef.current.has(request)) return;
    inFlightRef.current.add(request);
    api
      .getDayApps(dayOffset, MAX_APPS, deviceId)
      .then((apps) => {
        if (wantedRef.current !== request) return;
        const cache = cacheRef.current;
        cache.set(key, apps);
        if (cache.size > MAX_CACHE) {
          const oldest = cache.keys().next().value;
          if (oldest !== undefined) cache.delete(oldest);
        }
        setState({ apps, loading: false, key, failedKey: null });
      })
      .catch(() => {
        if (wantedRef.current !== request) return;
        // 重查失败时留着已经查到的
        setState((prev) =>
          prev.key === key
            ? { ...prev, loading: false, failedKey: key }
            : { apps: [], loading: false, key: null, failedKey: key },
        );
      })
      .finally(() => inFlightRef.current.delete(request));
  }, [dayOffset, deviceId, dayKey, usage, beat]);

  return { apps: state.apps, loading: state.loading, ready, failed: !ready && lastFailed };
}
