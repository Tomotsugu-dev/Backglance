// 用真的中文文案渲染，断言写成用户看到的样子
import i18next from "i18next";
import { renderToStaticMarkup } from "react-dom/server";
import { I18nextProvider, initReactI18next } from "react-i18next";
import { beforeAll, beforeEach, expect, it, vi } from "vitest";
import type { MemoryStatus } from "../../api/hindsight";
import zhCN from "../../i18n/locales/zh-CN.json";

let status: MemoryStatus | null = null;
let collapsed = false;
vi.mock("../../state/memoryStatus", () => ({
  useMemoryStatus: () => status,
  useMemoryNoticeCollapsed: () => collapsed,
  setMemoryNoticeCollapsed: () => {},
}));
vi.mock("../../api/hindsight", () => ({ api: {} }));
vi.mock("@tauri-apps/api/core", () => ({ convertFileSrc: (p: string) => p }));
vi.mock("../../state/categories", () => ({
  useCategories: () => ({ categories: [], getCategory: () => undefined }),
}));
vi.mock("../../state/deviceFilter", () => ({
  useDeviceFilter: () => ({ devices: [], selected: "self", selfId: null }),
}));

import SearchPage from "./SearchPage";

const i18n = i18next.createInstance();
beforeAll(async () => {
  await i18n.use(initReactI18next).init({
    lng: "zh-CN",
    resources: { "zh-CN": { translation: zhCN } },
  });
});

beforeEach(() => {
  status = { state: "ready" };
  collapsed = false;
});

function render() {
  return renderToStaticMarkup(
    <I18nextProvider i18n={i18n}>
      <SearchPage />
    </I18nextProvider>,
  );
}

// 页面上第一个输入框就是搜索框；按时间浏览里也有停用的按钮，所以只看这一个元素
function searchBox(html: string): string {
  return html.match(/<input[^>]*>/)?.[0] ?? "";
}

const OFF: MemoryStatus = {
  state: "off",
  failure: { step: "open", kind: "busy", detail: "database is locked", appVersion: null },
};

// 能用时照常：搜索框能输入，提示不填就按时间浏览
it("lets the user search when screen memory is ready", () => {
  const box = searchBox(render());
  expect(box).toContain('placeholder="输入屏幕上出现过的文字；不填就按时间浏览"');
  expect(box).not.toContain("disabled");
});

// 升级中：搜索框停用并说明原因，下面是升级卡片
it("shows the upgrade in place of the results while upgrading", () => {
  status = { state: "upgrading" };
  const html = render();
  expect(searchBox(html)).toContain('placeholder="屏幕记忆升级中…"');
  expect(searchBox(html)).toContain("disabled");
  expect(html).toContain("正在升级屏幕记忆");
  expect(html).not.toContain("不填就按时间浏览");
});

// 停用：不发搜索、不露后端报错，指向页面顶上的提示
it("points to the notice when screen memory is off", () => {
  status = OFF;
  const html = render();
  expect(searchBox(html)).toContain("disabled");
  expect(html).toContain("搜索暂不可用");
  expect(html).toContain("详情请查看顶部提示");
  expect(html).not.toContain("搜索不可用");
});

// 提示收到侧栏后，空状态给按钮把它叫回来
it("offers to bring the notice back after it is moved into the sidebar", () => {
  status = OFF;
  collapsed = true;
  expect(render()).toContain("查看原因");
});

// 屏幕记忆不能用时只停关键词搜索：按时间浏览读主数据库，照常显示
it("keeps browsing by time while screen memory is upgrading or off", () => {
  for (const s of [{ state: "upgrading" }, OFF] satisfies MemoryStatus[]) {
    status = s;
    expect(render()).toContain('aria-label="前一天"');
  }
});
