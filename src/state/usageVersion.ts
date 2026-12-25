/**
 * 查到过的用时有没有整个过时。
 *
 * 忽略窗口、改分类、合并应用、设为隐私、删除数据，都会改写历史记录，已经查到的合计、排行、
 * 标题就都不对了。改的人只管调 `usageChanged`，每份缓存自己听、自己清，不用一个个去通知。
 */

import { useSyncExternalStore } from "react";

let version = 0;
const listeners = new Set<() => void>();

export function usageChanged(): void {
  version++;
  listeners.forEach((cb) => cb());
}

export function onUsageChanged(cb: () => void): () => void {
  listeners.add(cb);
  return () => {
    listeners.delete(cb);
  };
}

/** 每次 usageChanged 加一；放进 effect 的依赖里就会重查 */
export function useUsageVersion(): number {
  return useSyncExternalStore(onUsageChanged, () => version);
}
