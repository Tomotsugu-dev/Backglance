import { describe, expect, it } from "vitest";
import { syncFailure } from "./syncFailure";

describe("syncFailure", () => {
  it("WebDAV：请求方法和状态码", () => {
    expect(syncFailure("[TRANSIENT] webdav move returned 502: Bad Gateway")).toEqual({
      code: "MOVE 502",
    });
    expect(syncFailure("[TRANSIENT] webdav delete returned 403: ")).toEqual({ code: "DELETE 403" });
    expect(syncFailure("[OUT_OF_SPACE] webdav put returned 507: disk full")).toEqual({
      code: "PUT 507",
    });
    expect(syncFailure("[CRED_EXPIRED] webdav propfind returned 401: Unauthorized")).toEqual({
      code: "PROPFIND 401",
    });
  });

  it("Google Drive 和登录：操作名和状态码", () => {
    expect(syncFailure("[TRANSIENT] drive Drive update_media returned 500: {}")).toEqual({
      code: "Drive update_media 500",
    });
    expect(syncFailure('[CRED_EXPIRED] oauth refresh returned 400: {"error":"x"}')).toEqual({
      code: "OAuth refresh 400",
    });
  });

  it("响应体、地址和用户名都不带出来", () => {
    const secret = "https://me:token@nc.example.com/dav/ webdav put returned 200: x";
    for (const message of [
      `[TRANSIENT] webdav move returned 502: <html>\n${secret}</html>`,
      `[TRANSIENT] http: error sending request for url (${secret})`,
      `[TRANSIENT] webdav: cannot read the PROPFIND response: ${secret}`,
      `[TRANSIENT] io: ${secret}`,
      `[TRANSIENT] ${secret}`,
    ]) {
      const shown = JSON.stringify(syncFailure(message));
      expect(shown).not.toMatch(/example|token|dav|200/);
    }
  });

  it("没有状态码的错误给类别", () => {
    const kindOf = (text: string) => syncFailure(`[TRANSIENT] ${text}`);
    expect(kindOf("http: error sending request for url (https://a.example/)")).toEqual({
      kind: "network",
    });
    expect(kindOf("http: request or response body error")).toEqual({ kind: "network" });
    expect(kindOf("http: error decoding response body")).toEqual({ kind: "unreadable" });
    expect(kindOf("webdav: cannot read the PROPFIND response: no DAV:multistatus")).toEqual({
      kind: "unreadable",
    });
    expect(kindOf("sync parse categories JSON: expected value")).toEqual({ kind: "unreadable" });
    expect(kindOf("sql: database is locked")).toEqual({ kind: "local" });
    expect(kindOf("the memory database is not open")).toEqual({ kind: "other" });
  });

  it("提示文字已经说清原因、又没有状态码的，不加这一行", () => {
    expect(syncFailure("[CRED_EXPIRED] crypto: aes decrypt")).toBeNull();
    expect(syncFailure("[CRED_EXPIRED] drive scope insufficient")).toBeNull();
    expect(
      syncFailure("[TRANSIENT] [SYNC_KEY_UNREADABLE] the stored sync key cannot be decrypted"),
    ).toBeNull();
  });
});
