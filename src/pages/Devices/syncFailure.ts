/** 没有状态码的失败属于哪一类，对应 i18n 的 `devices.errors.detail.<kind>`。 */
export type SyncFailureKind = "network" | "unreadable" | "local" | "other";

/** 失败的步骤和状态码（`MOVE 502`），或者一个类别。 */
export type SyncFailure = { code: string } | { kind: SyncFailureKind };

/**
 * 从后端的 `lastError` 里取出能公开的部分，用户会把它贴到 issue。
 *
 * 错误原文可能带服务器地址、用户名和响应体，所以只返回步骤、状态码或类别，不返回原文。
 * 提示文字已经说清原因、又没有状态码时返回 `null`。
 */
export function syncFailure(lastError: string): SyncFailure | null {
  const [, prefix, message] = /^(?:\[([A-Z_]+)\] )?([^]*)$/.exec(lastError) ?? [];

  // 只认开头：响应体在后面，里面可能有同样格式的文字。
  const http = /^(webdav|drive|oauth) (?:Drive )?([a-z_]+) returned (\d{3}):/.exec(message);
  if (http) {
    const [, service, step, status] = http;
    if (service === "webdav") return { code: `${step.toUpperCase()} ${status}` };
    return { code: `${service === "drive" ? "Drive" : "OAuth"} ${step} ${status}` };
  }

  if (prefix !== "TRANSIENT" || message.startsWith("[SYNC_KEY_UNREADABLE]")) return null;
  return { kind: failureKind(message) };
}

function failureKind(message: string): SyncFailureKind {
  if (/^(?:http: error (?:decoding|following)|webdav: |webdav manifest |sync)/.test(message)) {
    return "unreadable";
  }
  if (message.startsWith("http: ")) return "network";
  if (/^(?:io|db|sql|crypto): /.test(message)) return "local";
  return "other";
}
