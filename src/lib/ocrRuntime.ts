// 文字识别(OCR)组件的就绪判定——常驻开关/立即回填/Chat banner 三个入口共用。

import { api } from "../api/hindsight";

export interface OcrRuntimeCheck {
  /** OCR 组件是否就绪。查询失败按就绪放行——让后续动作走原有错误链路,而不是卡死在引导上。 */
  ready: boolean;
  /** 下载组件要多少 MB,取自后端,和设置卡片显示的一样;查询失败时为 null */
  sizeMb: number | null;
}

/** 查 OCR 组件。macOS 走系统 Vision 恒就绪;Windows/Linux 看 onnxruntime
 *  是否已安装(Windows 上含 DirectML.dll 检查,旧 CPU 构建判未装)。 */
export async function checkOcrRuntime(): Promise<OcrRuntimeCheck> {
  try {
    const s = await api.getEngineStatus();
    return {
      ready: s.platformId.startsWith("macos") || s.embeddingRuntime.installed,
      sizeMb: Math.round(s.embeddingRuntime.estimatedBytes / 1024 / 1024),
    };
  } catch {
    return { ready: true, sizeMb: null };
  }
}

/** 提示文案里 `{{size}}` 的值。大小未知时显示「?」。 */
export function ocrSizeParam(sizeMb: number | null): { size: number | string } {
  return { size: sizeMb ?? "?" };
}
