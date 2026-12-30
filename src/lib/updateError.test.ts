import { expect, it } from "vitest";
import { isPackageMissing } from "./updateError";

// 报错原文抄自 tauri-plugin-updater 2.10.1 的 error.rs。升级插件后文字变了，这里要跟着改
it("recognises a release that has no package for this computer", () => {
  expect(
    isPackageMissing(
      'None of the fallback platforms `["darwin-aarch64-app", "darwin-aarch64"]` were found in the response `platforms` object',
    ),
  ).toBe(true);
});

// 断网、清单下载不到，仍然提示检查网络
it("does not treat network errors as a missing package", () => {
  expect(isPackageMissing("error sending request for url (https://github.com/)")).toBe(false);
  expect(isPackageMissing("Could not fetch a valid release JSON from the remote")).toBe(false);
});
