import assert from "node:assert/strict";
import { readFile } from "node:fs/promises";
import path from "node:path";
import { test } from "node:test";
import { demoOptions, repo, withDemoPage, withDemoSession } from "../shots/web-demo.mjs";

// The languages in the order of the menu, each with the name it has in the menu
const LANGUAGES = [
  ["zh-CN", "简体中文"],
  ["zh-TW", "繁體中文"],
  ["en", "English"],
  ["ja", "日本語"],
  ["pt-BR", "Português"],
  ["es", "Español"],
];
const NAMES = Object.fromEntries(LANGUAGES);
const SIDEBAR_STYLE_KEY = "hindsight.sidebarStyle";

const texts = Object.fromEntries(
  await Promise.all(
    LANGUAGES.map(async ([lang]) => [
      lang,
      JSON.parse(await readFile(path.join(repo, `src/i18n/locales/${lang}.json`), "utf8")),
    ]),
  ),
);

const sidebarOf = (page) => page.locator('[data-part="sidebar"]');
const menuOf = (page) => sidebarOf(page).locator('[data-part="menu"]');

/** Returns the language button, found by the name it has while the page is in `lang`. */
function languageButton(page, lang) {
  const name = `${texts[lang].sidebar.language.label}: ${NAMES[lang]}`;
  return sidebarOf(page).getByRole("button", { name, exact: true });
}

/** Opens the language menu and waits until it stops moving. */
async function openMenu(page, lang) {
  await languageButton(page, lang).click();
  const menu = menuOf(page);
  await menu.waitFor();
  await menu.evaluate((el) => Promise.all(el.getAnimations().map((a) => a.finished)));
  return menu;
}

/** Saves the sidebar style and loads the page again, the way the app reads it at startup. */
async function useSidebarStyle(page, style) {
  await page.evaluate(
    ([key, value]) => localStorage.setItem(key, value),
    [SIDEBAR_STYLE_KEY, style],
  );
  await page.reload({ waitUntil: "networkidle" });
}

/**
 * Returns what the user cannot see of an open menu. Runs in the page.
 *
 * Two checks, as each misses what the other finds. A container that hides its overflow cuts the
 * menu off where the menu leaves it, but elementFromPoint still returns the menu there. And an
 * element drawn over the menu is no container of it. The points are 2 px inside the edges, away
 * from the round corners.
 */
function hiddenParts(menu) {
  const found = [];
  const box = menu.getBoundingClientRect();
  if (box.left < 0 || box.top < 0 || box.right > innerWidth || box.bottom > innerHeight) {
    found.push("the menu leaves the window");
  }
  // scrollHeight and clientHeight are whole pixels
  if (menu.scrollHeight > menu.clientHeight + 1 || menu.scrollWidth > menu.clientWidth + 1) {
    found.push("the menu scrolls");
  }
  for (let node = menu.parentElement; node; node = node.parentElement) {
    const style = getComputedStyle(node);
    if (style.overflowX === "visible" && style.overflowY === "visible") continue;
    const outer = node.getBoundingClientRect();
    const inside =
      box.left >= outer.left - 0.5 &&
      box.right <= outer.right + 0.5 &&
      box.top >= outer.top - 0.5 &&
      box.bottom <= outer.bottom + 0.5;
    if (!inside) found.push(`a <${node.tagName.toLowerCase()}> around the menu cuts it off`);
  }
  const shows = (x, y) => menu.contains(document.elementFromPoint(x, y));
  const middle = { x: (box.left + box.right) / 2, y: (box.top + box.bottom) / 2 };
  const edges = {
    left: [box.left + 2, middle.y],
    right: [box.right - 2, middle.y],
    top: [middle.x, box.top + 2],
    bottom: [middle.x, box.bottom - 2],
  };
  for (const [edge, [x, y]] of Object.entries(edges)) {
    if (!shows(x, y)) found.push(`the ${edge} edge of the menu is cut off or covered`);
  }
  for (const item of menu.querySelectorAll("button")) {
    const label = item.firstElementChild;
    const name = label.textContent.trim();
    const row = item.getBoundingClientRect();
    const y = (row.top + row.bottom) / 2;
    if (!shows(row.left + 2, y) || !shows(row.right - 2, y)) {
      found.push(`${name} is cut off or covered`);
    }
    if (label.scrollWidth > label.clientWidth) found.push(`${name} does not fit`);
  }
  return found;
}

/**
 * Returns the texts of the footer that do not fit in their rows. Runs in the page.
 *
 * The language row shows the current language. The capture row shows one state at a time, and
 * the demo never has a capture error, so this writes each state into the row in turn. A text is
 * cut off when it is wider than the element that holds it.
 */
function cutFooterTexts(sidebar, { languageName, toggleName, captureTexts }) {
  const range = document.createRange();
  const isCut = (el) => {
    range.selectNodeContents(el);
    return range.getBoundingClientRect().width > el.getBoundingClientRect().width + 0.5;
  };
  const cut = [];
  const language = sidebar.querySelector(`button[aria-label="${languageName}"] span`);
  if (isCut(language)) cut.push(language.textContent);

  const row = sidebar.querySelector(`button[aria-label="${toggleName}"]`);
  // The row holds one face per state: an icon, then the text
  const text = row.querySelector("span > span > span:last-child");
  const shown = text.textContent;
  for (const value of captureTexts) {
    text.textContent = value;
    if (isCut(text)) cut.push(value);
  }
  text.textContent = shown;
  return cut;
}

test("the language menu in the sidebar", async (t) => {
  await withDemoSession(async (session) => {
    /** Opens the demo in `lang` and runs `fn` on the page. A missing element fails after 5 s. */
    const onPage = async (lang, fn) => {
      const options = await demoOptions({ lang, theme: "minimal" });
      await withDemoPage(session, options, async ({ page }) => {
        page.setDefaultTimeout(5000);
        await fn(page);
      });
    };

    await t.test("lists six languages in their own names, with a check on the current one", () =>
      onPage("en", async (page) => {
        const menu = await openMenu(page, "en");
        const items = await menu.locator("button").evaluateAll((buttons) =>
          buttons.map((button) => ({
            name: button.textContent.trim(),
            checked: button.lastElementChild instanceof SVGElement,
          })),
        );
        assert.deepEqual(
          items.map((item) => item.name),
          LANGUAGES.map(([, name]) => name),
        );
        assert.deepEqual(
          items.filter((item) => item.checked).map((item) => item.name),
          ["English"],
        );
      }),
    );

    await t.test("switches to any language in two clicks and closes the menu", () =>
      onPage("en", async (page) => {
        // Every language is the target once, each time from a different language
        const targets = [...LANGUAGES.map(([lang]) => lang).filter((lang) => lang !== "en"), "en"];
        let from = "en";
        for (const to of targets) {
          await languageButton(page, from).click();
          await menuOf(page).getByRole("button", { name: NAMES[to], exact: true }).click();
          await menuOf(page).waitFor({ state: "detached" });
          await languageButton(page, to).waitFor();
          await sidebarOf(page)
            .getByRole("link", { name: texts[to].nav.items.settings, exact: true })
            .waitFor();
          from = to;
        }
      }),
    );

    await t.test("closes on Escape and on a click outside, and keeps the language", () =>
      onPage("en", async (page) => {
        await openMenu(page, "en");
        await page.keyboard.press("Escape");
        await menuOf(page).waitFor({ state: "detached" });

        await openMenu(page, "en");
        await page.locator("main h1").first().click();
        await menuOf(page).waitFor({ state: "detached" });

        await languageButton(page, "en").waitFor();
        assert.equal(await page.evaluate(() => localStorage.getItem("hindsight.locale")), "en");
      }),
    );

    await t.test("shows the whole menu in each sidebar style", () =>
      onPage("en", async (page) => {
        for (const style of ["default", "text", "icons"]) {
          await useSidebarStyle(page, style);
          const menu = await openMenu(page, "en");
          assert.deepEqual(await menu.evaluate(hiddenParts), [], `sidebar style: ${style}`);
        }
      }),
    );

    await t.test("shows the language name and every capture text in full", async () => {
      for (const [lang] of LANGUAGES) {
        await onPage(lang, async (page) => {
          const capture = texts[lang].sidebar.capture;
          const args = {
            languageName: `${texts[lang].sidebar.language.label}: ${NAMES[lang]}`,
            toggleName: capture.toggleAria,
            captureTexts: [capture.ok, capture.idle, capture.error, capture.resting, capture.stop],
          };
          for (const style of ["default", "text"]) {
            await useSidebarStyle(page, style);
            await languageButton(page, lang).waitFor();
            const cut = await sidebarOf(page).evaluate(cutFooterTexts, args);
            assert.deepEqual(cut, [], `${lang}, sidebar style: ${style}`);
          }
        });
      }
    });
  });
});
