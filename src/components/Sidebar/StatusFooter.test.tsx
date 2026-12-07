// 用真的中文文案渲染，断言写成用户看到的样子
import i18next from "i18next";
import { renderToStaticMarkup } from "react-dom/server";
import { I18nextProvider, initReactI18next } from "react-i18next";
import { beforeAll, expect, it, vi } from "vitest";
import zhCN from "../../i18n/locales/zh-CN.json";

// 用测试自己的 i18n 实例，不加载真的 i18n 入口；设置也不从后端读
vi.mock("../../i18n/index", () => ({ LOCALE_STORAGE_KEY: "locale" }));
vi.mock("../../state/settings", () => ({ useSettings: () => ({ settings: null }) }));

import { StatusFooter } from "./StatusFooter";

const i18n = i18next.createInstance();
beforeAll(async () => {
  await i18n.use(initReactI18next).init({
    lng: "zh-CN",
    resources: { "zh-CN": { translation: zhCN } },
  });
});

// 语言按钮只有一个地球图标，名字要用界面的语言说；读屏还读出现在是哪种语言
it("names the language button in the page language", () => {
  const html = renderToStaticMarkup(
    <I18nextProvider i18n={i18n}>
      <StatusFooter />
    </I18nextProvider>,
  );
  expect(html).toContain('title="语言"');
  expect(html).toContain('aria-label="语言: 简体中文"');
});

// 按钮上写着当前的语言；别的语言要点开菜单才看得到
it("shows only the current language until the menu opens", () => {
  const html = renderToStaticMarkup(
    <I18nextProvider i18n={i18n}>
      <StatusFooter />
    </I18nextProvider>,
  );
  const texts = html.replace(/<[^>]*>/g, " ");
  expect(texts).toContain("简体中文");
  expect(texts).not.toContain("繁體中文");
});

// 语言自己占一行，在采集状态上面：两样不挤在一行，侧栏不用为它变宽
it("puts the language row above the capture row", () => {
  const html = renderToStaticMarkup(
    <I18nextProvider i18n={i18n}>
      <StatusFooter />
    </I18nextProvider>,
  );
  expect(html.indexOf("简体中文")).toBeGreaterThan(-1);
  expect(html.indexOf("简体中文")).toBeLessThan(html.indexOf("采集中"));
});

// 只显示图标时状态文字藏起来了，鼠标停在状态点上要能看到
it("shows the capture state on hover when the sidebar shows icons only", () => {
  const html = renderToStaticMarkup(
    <I18nextProvider i18n={i18n}>
      <StatusFooter iconsOnly />
    </I18nextProvider>,
  );
  expect(html).toContain('title="采集中"');
});

it("has no hover text on the capture row by default, the state is written there", () => {
  const html = renderToStaticMarkup(
    <I18nextProvider i18n={i18n}>
      <StatusFooter />
    </I18nextProvider>,
  );
  expect(html).not.toContain('title="采集中"');
});
