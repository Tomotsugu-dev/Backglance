import { expect, it } from "vitest";
import { splitTitle } from "./splitTitle";

it.each([
  ["round.rs — backglance", "round.rs", " — backglance"],
  ["rust - Why does this fail - Stack Overflow", "rust - Why does this fail", " - Stack Overflow"],
  ["Pull requests · demo/backglance", "Pull requests", " · demo/backglance"],
  ["backglance", "backglance", ""],
  // 连字符两边没有空格，是名字的一部分
  ["0026-webdav.md", "0026-webdav.md", ""],
  [" - 新标签页", " - 新标签页", ""],
  ["", "", ""],
])("%s", (title, head, tail) => {
  expect(splitTitle(title)).toEqual([head, tail]);
});
