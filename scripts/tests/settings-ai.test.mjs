import assert from "node:assert/strict";
import { test } from "node:test";
import { demoOptions, withDemoPage, withDemoSession } from "../shots/web-demo.mjs";

const sidebarOf = (page) => page.locator('[data-part="sidebar"]');

/** Opens Settings → AI from the sidebar. It opens on the Models sub-tab. */
async function openSettingsAi(page, labels) {
  await sidebarOf(page).getByRole("link", { name: labels.nav.items.settings, exact: true }).click();
  await page
    .locator('main nav[data-part="tabs"]')
    .first()
    .getByRole("link", { name: labels.settings.tabs.ai, exact: true })
    .click();
  await subTab(page, labels.settings.ai.tabs.models).waitFor();
}

/** The link of a sub-tab of Settings → AI. */
function subTab(page, name) {
  return page
    .getByRole("navigation", { name: subTabsName, exact: true })
    .getByRole("link", { name, exact: true });
}
let subTabsName = "";

/** Waits until Settings → AI → Models is open. */
async function onModelsSubTab(page, labels) {
  await page.getByRole("heading", { level: 1, name: labels.settings.pageTitle }).waitFor();
  assert.equal(
    await subTab(page, labels.settings.ai.tabs.models).getAttribute("aria-current"),
    "page",
  );
  await page.getByRole("heading", { name: labels.settings.aiModels.runtime.title }).waitFor();
}

test("Settings → AI", async (t) => {
  await withDemoSession(async (session) => {
    /** Opens the demo in English and runs `fn` on the page. A missing element fails after 8 s. */
    const onPage = async (fn) => {
      const options = await demoOptions({ lang: "en", theme: "minimal" });
      await withDemoPage(session, options, async ({ page, labels }) => {
        page.setDefaultTimeout(8000);
        subTabsName = labels.settings.tabs.ai;
        await fn(page, labels);
      });
    };

    await t.test("the gear on the AI summary page opens Settings → AI → Models", () =>
      onPage(async (page, labels) => {
        await sidebarOf(page)
          .getByRole("link", { name: labels.nav.items.aiSummary, exact: true })
          .click();
        await page.getByRole("button", { name: labels.aiSettings.title, exact: true }).click();
        await onModelsSubTab(page, labels);
        const settings = sidebarOf(page).getByRole("link", {
          name: labels.nav.items.settings,
          exact: true,
        });
        assert.equal(await settings.getAttribute("aria-current"), "page");
      }),
    );

    await t.test("the report page picks the model, and its Manage models opens Settings → AI", () =>
      onPage(async (page, labels) => {
        await sidebarOf(page)
          .getByRole("link", { name: labels.nav.items.aiSummary, exact: true })
          .click();
        const picker = page
          .locator("main")
          .getByRole("button", { name: new RegExp(`^${labels.aiSummary.model.modelGroup}: `) });
        await picker.click();
        await page.getByRole("menuitem", { name: labels.chat.model.manage }).click();
        await onModelsSubTab(page, labels);
      }),
    );

    // 选报告用的模型只在报告页上一处，设置里不再有第二个地方能改它
    await t.test("Settings → AI has no picker for the model of the reports", () =>
      onPage(async (page, labels) => {
        await openSettingsAi(page, labels);
        await page.getByRole("heading", { name: labels.settings.aiModels.runtime.title }).waitFor();
        const daily = `${labels.aiSummary.tabs.daily} · ${labels.aiSummary.model.modelGroup}`;
        assert.equal(await page.getByRole("button", { name: new RegExp(`^${daily}`) }).count(), 0);
      }),
    );

    await t.test(
      "the Summaries and Prompt sub-tabs hold the settings that were on the AI settings page",
      () =>
        onPage(async (page, labels) => {
          await openSettingsAi(page, labels);
          await subTab(page, labels.settings.ai.tabs.summary).click();
          await page.getByRole("heading", { name: labels.aiProfiles.pickerTitle }).waitFor();
          await page
            .getByRole("heading", { name: labels.aiSettings.autoSummary.sectionTitle })
            .waitFor();
          await page
            .getByRole("heading", { name: labels.aiSettings.segments.sectionTitle })
            .waitFor();
          await subTab(page, labels.settings.ai.tabs.prompt).click();
          await page
            .getByRole("heading", { name: labels.aiSettings.prompt.sectionTitle })
            .waitFor();
          await page.getByRole("heading", { name: labels.aiSettings.brief.sectionTitle }).waitFor();
        }),
    );
  });
});
