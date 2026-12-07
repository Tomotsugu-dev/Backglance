// 设置 → AI：顶上的标签叫「AI」，下面再分三个子标签：模型、总结、提示词
import i18next from "i18next";
import { renderToStaticMarkup } from "react-dom/server";
import { I18nextProvider, initReactI18next } from "react-i18next";
import { MemoryRouter, Route, Routes } from "react-router-dom";
import { beforeAll, expect, it } from "vitest";
import zhCN from "../../../i18n/locales/zh-CN.json";
import SettingsPage from "../SettingsPage";
import AiTab from "./AiTab";

const i18n = i18next.createInstance();
beforeAll(async () => {
  await i18n.use(initReactI18next).init({
    lng: "zh-CN",
    resources: { "zh-CN": { translation: zhCN } },
  });
});

function render(path: string): string {
  return renderToStaticMarkup(
    <I18nextProvider i18n={i18n}>
      <MemoryRouter initialEntries={[path]}>
        <Routes>
          <Route path="/settings" element={<SettingsPage />}>
            <Route path="ai" element={<AiTab />}>
              <Route index element={<p>models page</p>} />
              <Route path="summary" element={<p>summary page</p>} />
              <Route path="prompt" element={<p>prompt page</p>} />
            </Route>
          </Route>
        </Routes>
      </MemoryRouter>
    </I18nextProvider>,
  );
}

interface Link {
  href: string;
  text: string;
  open: boolean;
}

/** 页面里的每个链接：地址、文字、是不是当前打开的那一个 */
function links(html: string): Link[] {
  return [...html.matchAll(/<a([^>]*)>(.*?)<\/a>/g)].map(([, attrs, inner]) => ({
    href: attrs.match(/href="([^"]*)"/)?.[1] ?? "",
    text: inner.replace(/<[^>]*>/g, ""),
    open: attrs.includes('aria-current="page"'),
  }));
}

const SUB_TABS = ["模型", "总结", "提示词"];
const subTabs = (html: string) => links(html).filter((link) => SUB_TABS.includes(link.text));

it("names the AI tab of Settings 「AI」 and opens /settings/ai with it", () => {
  const ai = links(render("/settings/ai")).filter((link) => link.text === "AI");
  expect(ai.length).toBeGreaterThan(0);
  expect(ai.every((link) => link.href === "/settings/ai")).toBe(true);
});

it("shows the sub-tabs 模型, 总结 and 提示词 in this order", () => {
  expect(subTabs(render("/settings/ai")).map(({ href, text }) => [text, href])).toEqual([
    ["模型", "/settings/ai"],
    ["总结", "/settings/ai/summary"],
    ["提示词", "/settings/ai/prompt"],
  ]);
});

it("opens 模型 first, and marks only it as open", () => {
  const html = render("/settings/ai");
  expect(html).toContain("models page");
  expect(subTabs(html).map((link) => link.open)).toEqual([true, false, false]);
});

it("keeps the AI tab open while a sub-tab under it is open", () => {
  const html = render("/settings/ai/summary");
  expect(html).toContain("summary page");
  expect(subTabs(html).map((link) => link.open)).toEqual([false, true, false]);
  expect(
    links(html)
      .filter((link) => link.text === "AI")
      .every((link) => link.open),
  ).toBe(true);
});
