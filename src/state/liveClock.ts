/**
 * 今天的用时一直在涨。应用页开着时，排行、时间图、窗口标题、比较都跟着这一个钟重查：
 * 各走各的钟，同一屏的数字就会差一分钟。
 */

import { useSyncExternalStore } from "react";

const LIVE_MS = 30_000;

let beats = 0;
let timer: ReturnType<typeof setInterval> | undefined;
const listeners = new Set<() => void>();

function beat(): void {
  beats++;
  listeners.forEach((cb) => cb());
}

function restart(): void {
  clearInterval(timer);
  timer = listeners.size > 0 ? setInterval(beat, LIVE_MS) : undefined;
}

/** 现在就一起重查，再从现在开始计时。换了应用、选了某天时用 */
export function refreshLive(): void {
  beat();
  restart();
}

function subscribe(cb: () => void): () => void {
  listeners.add(cb);
  if (listeners.size === 1) restart();
  return () => {
    listeners.delete(cb);
    if (listeners.size === 0) restart();
  };
}

const never = () => () => {};

/** 每 30 秒变一次；放进 effect 的依赖里就会重查。`on` = false 时不跟 */
export function useLiveBeat(on: boolean): number {
  return useSyncExternalStore(on ? subscribe : never, () => (on ? beats : -1));
}
