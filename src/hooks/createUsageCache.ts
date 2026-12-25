import { useCallback, useEffect, useRef, useState } from "react";
import { useLiveBeat } from "../state/liveClock";
import { useUsageVersion } from "../state/usageVersion";
import { lruInsert } from "../utils/lru";

/**
 * useDayCache / useWeekCache / useMonthCache 的工厂：抽 95% 同构的滑窗缓存
 * + 预取相邻 offset + 当前期轮询 + 切设备、改了历史记录时重查。
 *
 * 各 hook 仅在三处不同：fetch 函数、空值常量、轮询间隔。统一为同一份语义后：
 * - 缓存按 offset 存（offset > 0 不允许）
 * - 切 deviceId 时清缓存重新拉；历史记录改了（usageChanged）时重查，眼前这一期先留着旧的
 * - currentOffset 变 → 预取 [-1, 0, +1]
 * - currentOffset === 0 时按 pollInterval 轮询当前期
 */
export interface UsageCacheConfig<TData> {
  /** 拉一期数据，offset 是相对当前期的整数（0=当前期，-1=上一期） */
  fetch: (offset: number, deviceId?: string) => Promise<TData>;
  /** 缓存未命中或 offset > 0 时的占位值 */
  emptyValue: TData;
  /** 当前期数据轮询间隔（ms）；offset !== 0 不轮询 */
  pollInterval: number;
  /**
   * cache 上限（按插入序 evict）。默认 8 = 覆盖 currentOffset ±1 预取（3）+
   * 5 个最近翻过的历史位置。DayData ~30–80 KB / WeekData / MonthData 更大；
   * 8 让最坏占用上界从"无限增长"压回固定 MB 量级。
   */
  maxCacheSize?: number;
}

const DEFAULT_MAX_CACHE_SIZE = 8;
/** 查询出错以后隔多久再试 */
const RETRY_MS = 30_000;

export function createUsageCache<TData>(config: UsageCacheConfig<TData>) {
  const { fetch, emptyValue, pollInterval } = config;
  const maxCacheSize = config.maxCacheSize ?? DEFAULT_MAX_CACHE_SIZE;

  /** `watched` = 应用页开着：不按自己的间隔轮询，和应用页一起跟着 liveClock 重查 */
  return function useUsageCache(currentOffset: number, deviceId?: string, watched = false) {
    const [cache, setCache] = useState<Map<number, TData>>(new Map());
    // 最近一次查询失败的 offset。页面要分得清「没查到」和「没有记录」；手上留着旧结果的也要再试
    const [failed, setFailed] = useState<ReadonlySet<number>>(new Set());
    // 缓存里的是哪台设备的：刚切设备、下面的清缓存还没跑的那一次渲染里，手上的是旧设备的
    const [owner, setOwner] = useState(deviceId);
    const inFlightRef = useRef<Set<number>>(new Set());
    const shownRef = useRef(currentOffset);
    useEffect(() => {
      shownRef.current = currentOffset;
    }, [currentOffset]);
    // cache 的同步镜像 —— fetchOne 里用 ref 比 state 闭包稳定（避免拿到过时 cache）。
    const cacheRef = useRef<Map<number, TData>>(cache);
    // scope 代际：每次切设备、改了历史记录 +1。fetchOne 在 await 前快照，回来后比对——
    // 不一致说明这份数据属于已经切走的旧 scope，丢弃，避免写进新 scope 的缓存。
    const scopeRef = useRef(0);

    const fetchOne = useCallback(
      // `force` = true 时无视已 cached，强制重发（给 polling + 当前期用）；
      //     默认 false：邻居预取看到 cache 已有就 skip，避免重 fetch 把
      //     UI 已经渲染好的柱子又"漂"一下（cross-device sync / 延迟 seal_session
      //     等会让同一个 SQL 在不同时刻返回略不同结果）。
      async (offset: number, force = false) => {
        if (offset > 0) return;
        if (inFlightRef.current.has(offset)) return;
        if (!force && cacheRef.current.has(offset)) return;
        inFlightRef.current.add(offset);
        const scope = scopeRef.current; // await 前快照当前 scope 代际
        try {
          const data = await fetch(offset, deviceId);
          // 解析期间切了设备、改了历史记录 → scope 已变，这份数据属于旧 scope，丢弃。
          // 历史 offset 用 force=false 不会自纠，不丢就会把旧设备数据算到新设备头上。
          if (scope !== scopeRef.current) return;
          setCache((prev) => {
            const next = new Map(prev);
            // 正在看的这一期挪到队尾：翻过很多期再翻回来，它是最早写入的，会被邻居挤掉
            const shown = next.get(shownRef.current);
            if (shown !== undefined) lruInsert(next, shownRef.current, shown, maxCacheSize);
            lruInsert(next, offset, data, maxCacheSize);
            return next;
          });
          setFailed((prev) =>
            prev.has(offset) ? new Set([...prev].filter((o) => o !== offset)) : prev,
          );
        } catch {
          // 查询失败静默——UI 由 emptyValue 兜底，错误细节后端日志已记
          if (scope === scopeRef.current) setFailed((prev) => new Set(prev).add(offset));
        } finally {
          // 仅清理仍属当前 scope 的在途标记；scope 已切换时 inFlight 已被清空 effect 重置，
          // 误删会把新 scope 刚加入的同 offset 标记清掉，放行多余的重复 fetch。
          if (scope === scopeRef.current) inFlightRef.current.delete(offset);
        }
      },
      [deviceId],
    );

    // 切设备 → 清空缓存重新拉
    useEffect(() => {
      scopeRef.current += 1; // 代际 +1：让仍在解析的旧 scope fetch 作废
      setCache(new Map());
      setFailed(new Set());
      setOwner(deviceId);
      cacheRef.current = new Map();
      inFlightRef.current.clear();
    }, [deviceId]);

    // cache state 变化时同步到 ref，让 fetchOne 里的 has() 判断永远拿到最新值
    useEffect(() => {
      cacheRef.current = cache;
    }, [cache]);

    // 跨午夜失效：缓存按**相对 offset** 键控，而后端按查询时刻的 now 解析 offset。
    // 常驻 app 挂过夜后，昨天缓存的 offset=-1 内容其实是"前天"——不清的话第二天
    // 点「昨天」看到的是前天的数据。记录写入日，发现本地日期变了就整体作废重拉。
    // 返回 true = 刚发生翻转（调用方需要触发重拉）。
    const dayKeyRef = useRef(new Date().toDateString());
    const invalidateOnRollover = useCallback((): boolean => {
      const key = new Date().toDateString();
      if (key === dayKeyRef.current) return false;
      dayKeyRef.current = key;
      scopeRef.current += 1; // 在途旧 fetch 一并作废
      setCache(new Map());
      setFailed(new Set());
      cacheRef.current = new Map();
      inFlightRef.current.clear();
      return true;
    }, []);

    // 翻转检测不能只挂在 offset=0 的轮询上：用户停在历史 offset 过夜时那个轮询
    // 根本不跑，日期标签（每次渲染重算）已经翻了、数据还是旧 offset 语义。
    // 独立低频定时器常驻检查；翻转后重拉当前窗口三件套——预取 effect 的 deps 里
    // 没有 dayKey，不会自己重跑，不在这里拉的话邻居会一直停在 emptyValue。
    useEffect(() => {
      const t = setInterval(() => {
        if (!invalidateOnRollover()) return;
        void fetchOne(currentOffset, currentOffset === 0);
        void fetchOne(currentOffset - 1);
        void fetchOne(currentOffset + 1);
      }, 30_000);
      return () => clearInterval(t);
    }, [currentOffset, fetchOne, invalidateOnRollover]);

    // force 策略（关键：决定切日时柱子稳不稳）：
    //   - currentOffset === 0 (今天)：force=true。今天数据时时刻刻在变（capture 一直
    //     在写），切回来时强制拿最新，避免看到几分钟前的状态。
    //   - currentOffset < 0 (历史)：force=false。历史天理论上不该变（除非 cross-device
    //     sync 拉到新行 / 延迟 seal_session）；cache 有就直接用，**不重发** ——
    //     之前误把"切到昨天也 force=true"导致 cached 显示后 50ms 又被新 fetch 覆盖，
    //     就是用户看到的"16h 柱子突然变长 / 变短"。
    //   - 邻居（currentOffset ± 1）：永远 force=false，cache 有就跳过预取。
    //
    // The period on screen goes first: the backend answers commands one at a time, in the
    // order they arrive, so a neighbour sent first makes the page wait for it.
    useEffect(() => {
      invalidateOnRollover();
      void fetchOne(currentOffset, currentOffset === 0);
      void fetchOne(currentOffset - 1);
      void fetchOne(currentOffset + 1);
    }, [currentOffset, fetchOne, invalidateOnRollover]);

    const beat = useLiveBeat(watched);
    useEffect(() => {
      if (watched && currentOffset === 0) void fetchOne(0, true);
    }, [watched, beat, currentOffset, fetchOne]);

    useEffect(() => {
      if (currentOffset !== 0 || watched) return;
      const t = setInterval(() => {
        const rolledOver = invalidateOnRollover();
        // 不再无条件 delete(0)：交给 fetchOne 自身的 inFlight 守卫去重，
        // 避免同一 offset=0 并发多发、回来乱序覆盖（"柱子忽长忽短"的另一来源）。
        void fetchOne(0, true);
        // 翻转后除了 0 还要补邻居——只重拉 0 的话"昨天"面板会停在 emptyValue
        if (rolledOver) {
          void fetchOne(-1);
          void fetchOne(1);
        }
      }, pollInterval);
      return () => clearInterval(t);
    }, [currentOffset, fetchOne, invalidateOnRollover, watched]);

    // 忽略了窗口、改了分类……：历史也变了，全部重查。眼前这一期先留着旧的，新的到了再换
    const usage = useUsageVersion();
    const usageRef = useRef(usage);
    useEffect(() => {
      if (usageRef.current === usage) return;
      usageRef.current = usage;
      scopeRef.current += 1;
      inFlightRef.current.clear();
      setCache((prev) => new Map([...prev].filter(([offset]) => offset === currentOffset)));
      void fetchOne(currentOffset, true);
      void fetchOne(currentOffset - 1, true);
      void fetchOne(currentOffset + 1, true);
    }, [usage, currentOffset, fetchOne]);

    const get = useCallback((offset: number): TData => cache.get(offset) ?? emptyValue, [cache]);
    /** 这一期查到了没有；没查到时 get 给的是空值，不等于没有记录 */
    const ready = owner === deviceId && cache.has(currentOffset);
    useEffect(() => {
      if (!failed.has(currentOffset)) return;
      const t = setTimeout(() => void fetchOne(currentOffset, true), RETRY_MS);
      return () => clearTimeout(t);
      // failed 每失败一次换一个新的集合，所以会接着再试
    }, [failed, currentOffset, fetchOne]);

    return {
      get,
      ready,
      /** 没查到，而且是因为查询出错了；过 30 秒会再试 */
      failed: owner === deviceId && !ready && failed.has(currentOffset),
    };
  };
}
