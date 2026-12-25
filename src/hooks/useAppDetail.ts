// 按 scope(day/week/month) lazy fetch 选中 app 的详情，分两份查、两份缓存：
// - 每天（日统计是每小时）的用时：悬停排行行时统计卡片（useInsightData）只要这份；
// - 窗口标题用时：只有点开详情抽屉才查。
// 抽屉的时间柱直接用悬停时查好的那份。缓存放在模块里，两处共用，
// 按 (scope, offset, groupId, deviceId) 全键，超过上限先删最早放进去的。

import { useEffect, useState } from "react";
import {
  api,
  type AppDetail,
  type AppTitles,
  type DetailBucket,
  type DetailScope,
} from "../api/hindsight";
import { useLiveBeat } from "../state/liveClock";
import { onUsageChanged, useUsageVersion } from "../state/usageVersion";

export type { DetailScope } from "../api/hindsight";

const MAX_CACHE = 32;
/** 当前期(offset=0)的数据一直在涨——同 useHourApps 的 TTL 语义，30s 过期重拉。
 *  不加的话"今天"的详情抽屉整个会话都停在首拍快照，和旁边 30s 轮询的柱子自相矛盾。 */
const TODAY_TTL_MS = 30_000;

type Lookup<T> = (
  scope: DetailScope,
  offset: number,
  groupId: string,
  deviceId: string | undefined,
) => T;

function cacheKey(
  scope: DetailScope,
  offset: number,
  groupId: string,
  deviceId: string | undefined,
): string {
  return `${scope}|${offset}|${groupId}|${deviceId ?? ""}`;
}

/** 一份按全键存的缓存：查过的直接拿，同样的请求还在查就等它，都没有才发请求。失败的不缓存 */
function createDetailCache<T>(fetch: Lookup<Promise<T>>) {
  /** 悬停和详情抽屉共用：先悬停再点开，不用再查一遍 */
  const cache = new Map<string, { value: T; at: number }>();
  /** 还没回来的请求：悬停的那次还在查时点开抽屉，等同一个结果，不再发一次 */
  const inFlight = new Map<string, Promise<T>>();
  /** 跨午夜失效：缓存键是相对 offset，后端按查询时刻的 now 解析——过夜后同一个
   *  key 指向的日历日变了，不清会把昨天的详情当今天的展示（同 createUsageCache）。 */
  let cacheDay = new Date().toDateString();
  /** 清空一次加一：清空之前发出去的请求，结果回来也不存 */
  let generation = 0;

  function clear(): void {
    cache.clear();
    inFlight.clear();
    generation++;
  }

  function clearIfNewDay(): void {
    const today = new Date().toDateString();
    if (cacheDay !== today) {
      clear();
      cacheDay = today;
    }
  }

  /** 缓存里还能用的；没有，或者当前期的已经过了 30 秒，返回 null */
  const cached: Lookup<T | null> = (scope, offset, groupId, deviceId) => {
    clearIfNewDay();
    const hit = cache.get(cacheKey(scope, offset, groupId, deviceId));
    if (!hit || (offset === 0 && Date.now() - hit.at > TODAY_TTL_MS)) return null;
    return hit.value;
  };

  /** 不看缓存，直接查；同样的请求还在查就等它 */
  const reload: Lookup<Promise<T>> = (scope, offset, groupId, deviceId) => {
    clearIfNewDay();
    const key = cacheKey(scope, offset, groupId, deviceId);
    const pending = inFlight.get(key);
    if (pending) return pending;
    const sentIn = generation;
    const at = Date.now();
    const request = fetch(scope, offset, groupId, deviceId)
      .then((value) => {
        if (sentIn !== generation) return value;
        cache.set(key, { value, at });
        if (cache.size > MAX_CACHE) {
          const oldest = cache.keys().next().value;
          if (oldest !== undefined) cache.delete(oldest);
        }
        return value;
      })
      .finally(() => {
        if (inFlight.get(key) === request) inFlight.delete(key);
      });
    inFlight.set(key, request);
    return request;
  };

  // 正在重查的比缓存里的新，先等它：比较值和时间图拿到的才是同一份
  const load: Lookup<Promise<T>> = (scope, offset, groupId, deviceId) => {
    const hit = inFlight.has(cacheKey(scope, offset, groupId, deviceId))
      ? null
      : cached(scope, offset, groupId, deviceId);
    return hit ? Promise.resolve(hit) : reload(scope, offset, groupId, deviceId);
  };

  return { cached, load, reload, clear };
}

const bucketCache = createDetailCache<DetailBucket[]>((scope, offset, groupId, deviceId) =>
  api.getAppBuckets(scope, offset, groupId, deviceId),
);
const titleCache = createDetailCache<AppTitles>((scope, offset, groupId, deviceId) =>
  api.getAppTitles(scope, offset, groupId, deviceId),
);

export const cachedAppBuckets = bucketCache.cached;
export const loadAppBuckets = bucketCache.load;
export const reloadAppBuckets = bucketCache.reload;

export function forgetAppDetails(): void {
  bucketCache.clear();
  titleCache.clear();
}

onUsageChanged(forgetAppDetails);

const NO_BUCKETS: DetailBucket[] = [];
const NO_TITLES: AppTitles = { titles: [], isBrowser: false };

/** 抽屉要的完整详情：两份都在缓存里才算有 */
export const cachedAppDetail: Lookup<AppDetail | null> = (scope, offset, groupId, deviceId) => {
  const buckets = bucketCache.cached(scope, offset, groupId, deviceId);
  const titles = titleCache.cached(scope, offset, groupId, deviceId);
  return buckets && titles ? { buckets, ...titles } : null;
};

/** 抽屉要的完整详情：两份各拿各的，哪份查失败就当作空的（失败的不缓存，下次重查） */
export const loadAppDetail: Lookup<Promise<AppDetail>> = (scope, offset, groupId, deviceId) =>
  Promise.all([
    bucketCache.load(scope, offset, groupId, deviceId).catch(() => NO_BUCKETS),
    titleCache.load(scope, offset, groupId, deviceId).catch(() => NO_TITLES),
  ]).then(([buckets, titles]) => ({ buckets, ...titles }));

interface Loaded<T> {
  value: T | null;
  loading: boolean;
  /** 没查到，而且是因为查询出错了 */
  failed: boolean;
}

interface Stored<T> extends Loaded<T> {
  /** 这份结果是哪组参数的；参数变了、effect 还没跑的那一次渲染里拿它判断结果是不是旧的 */
  key: string | null;
}

const NOTHING: Loaded<never> = { value: null, loading: false, failed: false };

/** 按参数从缓存里拿；`groupId === null` = 没选 app → 不请求、返回 null。
 *  `watch` = 一直开着的页面用：跟着 liveClock 重查当前期，也顺便看有没有过零点、要不要再试；
 *  重查期间先留着旧的结果。这时 `load` 要给不看缓存的那个 */
function useCached<T>(
  cached: Lookup<T | null>,
  load: Lookup<Promise<T>>,
  scope: DetailScope,
  offset: number,
  groupId: string | null,
  deviceId: string | undefined,
  watch = false,
): Loaded<T> {
  const [state, setState] = useState<Stored<T>>({ ...NOTHING, key: null });
  // offset 是相对今天的：过了零点，同一个 offset 指的是另一天，所以键里带上今天的日期
  const today = new Date().toDateString();
  const currentKey =
    groupId === null ? null : `${today}|${cacheKey(scope, offset, groupId, deviceId)}`;
  // 忽略了窗口就重查，只给一直开着的页面：抽屉自己把那一行藏起来，重查会把它的「撤销」一起换掉
  const version = useUsageVersion();
  const usage = watch ? version : 0;
  const beat = useLiveBeat(watch);

  useEffect(() => {
    if (groupId === null) {
      setState({ ...NOTHING, key: null });
      return;
    }
    const key = `${today}|${cacheKey(scope, offset, groupId, deviceId)}`;
    const hit = cached(scope, offset, groupId, deviceId);
    if (hit) {
      setState({ value: hit, loading: false, failed: false, key });
      // 当前期的一直在涨：先拿手上的顶着，照样重查
      if (!watch || offset !== 0) return;
    } else {
      setState((prev) =>
        prev.key === key ? { ...prev, loading: true } : { ...NOTHING, loading: true, key },
      );
    }

    let cancelled = false;
    load(scope, offset, groupId, deviceId)
      .then((value) => {
        if (!cancelled) setState({ value, loading: false, failed: false, key });
      })
      .catch(() => {
        if (cancelled) return;
        // 重查失败时留着已经查到的
        setState((prev) => {
          const value = prev.key === key ? prev.value : null;
          return { value, loading: false, failed: value === null, key };
        });
      });
    return () => {
      cancelled = true;
    };
  }, [cached, load, scope, offset, groupId, deviceId, today, usage, watch, beat]);

  // 换了应用或范围、effect 还没跑：手上的是上一组参数的结果，不能拿出去用
  return state.key === currentKey ? state : { ...NOTHING, loading: currentKey !== null };
}

/** 详情抽屉用：时间柱 + 窗口标题。`groupId === null` = 抽屉关着 */
export function useAppDetail(
  scope: DetailScope,
  offset: number,
  groupId: string | null,
  deviceId?: string,
): { detail: AppDetail | null; loading: boolean } {
  const { value, loading } = useCached(
    cachedAppDetail,
    loadAppDetail,
    scope,
    offset,
    groupId,
    deviceId,
  );
  return { detail: value, loading };
}

/** 应用页的时间图用 */
export function useAppBuckets(
  scope: DetailScope,
  offset: number,
  groupId: string,
  deviceId?: string,
): Loaded<DetailBucket[]> {
  return useCached(bucketCache.cached, bucketCache.reload, scope, offset, groupId, deviceId, true);
}

/** 应用页的窗口列表用；周、月里选了某天时，范围和时间图不一样，所以分开查。`groupId === null` = 不用查 */
export function useAppTitles(
  scope: DetailScope,
  offset: number,
  groupId: string | null,
  deviceId?: string,
): Loaded<AppTitles> {
  return useCached(titleCache.cached, titleCache.reload, scope, offset, groupId, deviceId, true);
}
