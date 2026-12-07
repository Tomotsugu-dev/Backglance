// 报告页上选的分类只在这一页有效，不存进设置。按钮的悬停提示要说清楚，
// 不然用户会以为它跟定时总结用的是同一个设置
import i18next from "i18next";
import { renderToStaticMarkup } from "react-dom/server";
import { I18nextProvider, initReactI18next } from "react-i18next";
import { beforeAll, expect, it } from "vitest";
import zhCN from "../../i18n/locales/zh-CN.json";
import { AiProfilePicker } from "./AiProfilePicker";

const i18n = i18next.createInstance();
beforeAll(async () => {
  await i18n.use(initReactI18next).init({
    lng: "zh-CN",
    resources: { "zh-CN": { translation: zhCN } },
  });
});

it("says on hover that the categories picked here are for this page only", () => {
  const html = renderToStaticMarkup(
    <I18nextProvider i18n={i18n}>
      <AiProfilePicker state={{ list: [], selected: null, select: () => {} }} />
    </I18nextProvider>,
  );
  expect(html).toContain('title="AI 访问的分类配置 · 只在这一页有效"');
});
