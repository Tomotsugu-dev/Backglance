// 锁住主窗口侧栏右边那一块的三件事：日、周、月三页换日期时的滑动，内容区的背景，
// 点侧栏里的提示回到页面顶部。
// 只看用户看得到的结果（滑了多远、多久，屏幕上是什么颜色），不看类名和用了哪条 CSS，
// 所以换一种写法时不用改这里。
// 页面用 fixtures/window-layout：窗口外框是应用自己的 AppLayout。网页 demo 的外框是另写的，锁不住它。
import assert from "node:assert/strict";
import path from "node:path";
import { test } from "node:test";
import { createServer } from "vite";
import { launchBrowser, repo, settle } from "../shots/web-demo.mjs";

const WINDOW = { width: 960, height: 720 };
const NOW = new Date("2026-12-06T12:00:00+09:00");

const PERIODS = [
  { name: "日", route: "/", unit: "day", now: "Today", last: "Yesterday" },
  { name: "周", route: "/week", unit: "week", now: "This week", last: "Last week" },
  { name: "月", route: "/month", unit: "month", now: "This month", last: "Last month" },
];

/** 打开一个页面跑 fn，跑完关掉，并检查页面没有报错。 */
async function withPage({ browser, base }, { route = "/", query = "", motion = "reduce" }, fn) {
  const context = await browser.newContext({
    viewport: WINDOW,
    timezoneId: "Asia/Tokyo",
    reducedMotion: motion,
  });
  try {
    const page = await context.newPage();
    page.setDefaultTimeout(15_000);
    const errors = [];
    page.on("pageerror", (error) => errors.push(error.message));
    await page.clock.setFixedTime(NOW);
    await page.goto(`${base}?lang=en&route=${encodeURIComponent(route)}${query}`);
    await page.getByRole("heading", { level: 1 }).waitFor();
    await settle(page);
    await fn(page);
    assert.deepEqual(errors, []);
  } finally {
    await context.close();
  }
}

/**
 * 在页面里跑：点 button，读这一次滑动；没有滑动时返回 null。
 *
 * 位置以图表框的宽度为 1：-1 是停在中间那张，0 是左边那张，-2 是右边那张。
 * 滑动先暂停再读，机器再慢，读到的也是同一个时刻。
 */
async function slide(button) {
  const nextFrame = () => new Promise((resolve) => requestAnimationFrame(resolve));
  const nav = button.parentElement;
  button.click();
  let moving;
  for (let i = 0; i < 20 && !moving; i++) {
    await nextFrame();
    moving = document
      .getAnimations()
      .find(
        (a) =>
          a.transitionProperty === "transform" &&
          a.effect.target.closest('[data-part="card"]') &&
          a.effect.target.children.length === 3,
      );
  }
  if (!moving) return null;
  moving.pause();

  const track = moving.effect.target;
  const width = track.parentElement.clientWidth;
  const position = () => new DOMMatrix(getComputedStyle(track).transform).m41 / width;
  const at = (time) => {
    moving.currentTime = time;
    return position();
  };
  // 一张图表画了什么：文字，和每个有底色的块（柱子等）的颜色、位置、大小
  const drawing = (chart) => {
    const { x, y } = chart.getBoundingClientRect();
    const blocks = [...chart.querySelectorAll("*")]
      .map((el) => ({
        box: el.getBoundingClientRect(),
        color: getComputedStyle(el).backgroundColor,
      }))
      .filter(({ box, color }) => box.width * box.height > 0 && color !== "rgba(0, 0, 0, 0)")
      .map(({ box, color }) =>
        [color, ...[box.x - x, box.y - y, box.width, box.height].map(Math.round)].join(" "),
      );
    return [chart.textContent, ...blocks];
  };
  const { duration, easing } = moving.effect.getTiming();
  const from = at(0);
  const to = at(duration - 0.01);
  const shown = drawing(track.children[Math.round(-to)]);
  const disabled = [...nav.querySelectorAll("button")].map((b) => b.disabled);

  // 等它自己收尾：滑完以后换成正式的那一张，柱子也不再动
  for (let i = 0; i < 300 && track.getAnimations({ subtree: true }).length > 0; i++) {
    await nextFrame();
  }
  return {
    duration,
    easing,
    from,
    to,
    shown,
    disabled,
    after: { position: position(), shown: drawing(track.children[1]) },
  };
}

function near(actual, expected, what, tolerance = 0.005) {
  assert.ok(Math.abs(actual - expected) <= tolerance, `${what}：应为 ${expected}，实际 ${actual}`);
}

function checkSlide(result, to) {
  assert.ok(result, "点了以后没有滑动");
  assert.equal(result.duration, 420);
  assert.equal(result.easing, "cubic-bezier(0.22, 1, 0.36, 1)");
  near(result.from, -1, "滑动开始时的位置");
  near(result.to, to, "滑动结束时的位置");
  assert.deepEqual(result.disabled, [true, true, true], "滑动途中三个按钮都不能点");
  near(result.after.position, -1, "滑完以后的位置");
  assert.ok(result.shown.length > 5, "没有读到图表里的柱子");
  assert.deepEqual(result.after.shown, result.shown, "滑进来的图表和滑完以后的不一样");
}

async function checkSlides(t, session) {
  for (const { name, route, unit, now, last } of PERIODS) {
    await withPage(session, { route, motion: "no-preference" }, async (page) => {
      const button = (label) => page.getByRole("button", { name: label, exact: true });
      const [prev, next] = [button(`Previous ${unit}`), button(`Next ${unit}`)];

      await t.test(`${name}：点上一个，图表从左边滑进来`, async () => {
        checkSlide(await prev.evaluate(slide), 0);
        await button(last).waitFor();
      });

      await t.test(`${name}：点下一个，图表从右边滑进来，到现在为止`, async () => {
        await settle(page);
        checkSlide(await next.evaluate(slide), -2);
        await button(now).waitFor();
        assert.equal(await next.isDisabled(), true);
      });

      await t.test(`${name}：点中间的按钮直接回到现在，不滑动`, async () => {
        await settle(page);
        await prev.evaluate(slide);
        await button(last).waitFor();
        await settle(page);
        assert.equal(await button(last).evaluate(slide), null);
        await button(now).waitFor();
      });
    });
  }

  await t.test("系统要求减少动画时，换日期不滑动", async () => {
    await withPage(session, { motion: "reduce" }, async (page) => {
      const result = await page.getByRole("button", { name: "Previous day" }).evaluate(slide);
      assert.ok(result === null || result.duration <= 1, `滑了 ${result?.duration} ms`);
      await page.getByRole("button", { name: "Yesterday", exact: true }).waitFor();
    });
  });
}

const CARD = "var(--surface-card)";
/** css 是主题的 theme.css，expected 是内容区该有的颜色。 */
const THEMES = [
  ...["minimal", "default", "flat", "dark"].map((theme) => ({
    name: `内置主题 ${theme}：内容区是卡片底色`,
    theme,
    expected: CARD,
  })),
  {
    name: "主题只改窗口背景：内容区还是卡片底色",
    css: '[data-part="app"] { background: rgb(255, 0, 0); }',
    expected: CARD,
  },
  {
    name: "主题改内容区背景：内容区变成主题的颜色",
    css: '[data-part="content"] { background: rgb(0, 160, 0); }',
    expected: "rgb(0, 160, 0)",
  },
  {
    name: "主题把内容区改成透明：露出窗口背景",
    css: `[data-part="app"] { background: rgb(255, 0, 0); }
          [data-part="content"] { background: transparent; }`,
    expected: "rgb(255, 0, 0)",
  },
];

/**
 * 截一张图，读内容区右边空白处三个高度的颜色，和标准色块的颜色。
 * 色块和背景在同一张图里，显示器的颜色设置对两边的影响一样。
 * 不读左边：侧栏的阴影会落在那里。
 */
async function readBackground(page, expected) {
  await page.evaluate((color) => {
    const swatch = document.createElement("div");
    swatch.id = "expected-color";
    swatch.style.cssText = `position:fixed;left:0;top:0;width:20px;height:20px;z-index:2147483647;background:${color}`;
    document.body.append(swatch);
  }, expected);
  const png = (await page.screenshot({ animations: "disabled" })).toString("base64");
  const x = WINDOW.width - 16;
  const points = [[10, 10], ...[80, WINDOW.height / 2, WINDOW.height - 60].map((y) => [x, y])];
  const [swatch, ...background] = await page.evaluate(
    async ({ png, points }) => {
      document.getElementById("expected-color").remove();
      const image = new Image();
      image.src = `data:image/png;base64,${png}`;
      await image.decode();
      const canvas = document.createElement("canvas");
      canvas.width = image.naturalWidth;
      canvas.height = image.naturalHeight;
      const context = canvas.getContext("2d");
      context.drawImage(image, 0, 0);
      return points.map(([x, y]) => [...context.getImageData(x, y, 1, 1).data]);
    },
    { png, points },
  );
  return { swatch, background };
}

/** 鼠标放在内容区里滚 distance（正数往下），等标题跟着动。 */
async function scroll(page, distance) {
  const title = page.getByRole("heading", { level: 1 });
  const { y } = await title.boundingBox();
  await page.mouse.move(WINDOW.width / 2, WINDOW.height / 2);
  await page.mouse.wheel(0, distance);
  await page.waitForFunction(
    ([el, y]) => Math.abs(el.getBoundingClientRect().y - y) > 50,
    [await title.elementHandle(), y],
  );
  await settle(page);
}

async function checkBackgrounds(t, session) {
  await withPage(session, {}, async (page) => {
    await t.test('[data-part="content"] 只有一个，占满侧栏右边', async () => {
      const content = page.locator('[data-part="content"]');
      assert.equal(await content.count(), 1);
      const side = await page.locator('[data-part="sidebar"]').boundingBox();
      const box = await content.boundingBox();
      near(box.x, side.x + side.width, "左边", 1);
      near(box.x + box.width, WINDOW.width, "右边", 1);
      near(box.y, 0, "上边", 1);
      near(box.height, WINDOW.height, "高", 1);
    });

    for (const { name, theme = "minimal", css = "", expected } of THEMES) {
      await t.test(name, async () => {
        // 跟 src/lib/theme.ts 的 applyCustomTheme 一样，theme.css 放在所有样式之后
        await page.evaluate(
          ({ theme, css }) => {
            window.windowLayoutTest.theme(theme);
            const sheet = new CSSStyleSheet();
            sheet.replaceSync(css);
            document.adoptedStyleSheets = [sheet];
          },
          { theme, css },
        );
        const check = async (when) => {
          const { swatch, background } = await readBackground(page, expected);
          for (const color of background) {
            const off = Math.max(...color.map((value, i) => Math.abs(value - swatch[i])));
            assert.ok(off <= 1, `${when}：应为 ${swatch}，实际 ${color}`);
          }
        };
        await scroll(page, 2000);
        try {
          await check("滚下去以后");
        } finally {
          // 这一条失败了也滚回去，不连累后面的
          await scroll(page, -2000);
        }
        await check("在页面顶部");
      });
    }
  });
}

async function checkNotice(t, session) {
  await t.test("点侧栏里的「屏幕记忆不可用」，回到页面顶部看提示", async () => {
    await withPage(session, { query: "&memory=off" }, async (page) => {
      const notice = page.getByRole("status", { name: "Screen memory unavailable" });
      await notice.getByRole("button", { name: "Minimize to sidebar" }).click();
      await notice.waitFor({ state: "detached" });
      await scroll(page, 2000);
      await page
        .locator('[data-part="sidebar"]')
        .getByRole("button", { name: /screen memory/i })
        .click();
      await notice.waitFor();
      await settle(page);
      const { y } = await notice.boundingBox();
      assert.ok(y >= 0 && y < 100, `提示应在页面顶部，实际在 ${y}`);
    });
  });
}

test("主窗口的内容区", async (t) => {
  const server = await createServer({
    configFile: path.join(repo, "web/vite.config.ts"),
    root: path.join(repo, "scripts/tests/fixtures"),
    base: "/demo/",
    publicDir: path.join(repo, "web/demo-src/public"),
    logLevel: "warn",
    server: { host: "127.0.0.1", port: 0, open: false, fs: { allow: [repo] } },
  });
  let browser;
  try {
    await server.listen();
    browser = await launchBrowser();
    const { port } = server.httpServer.address();
    const session = { browser, base: `http://127.0.0.1:${port}/demo/window-layout.html` };
    await checkSlides(t, session);
    await checkBackgrounds(t, session);
    await checkNotice(t, session);
  } finally {
    try {
      await browser?.close();
    } finally {
      await server.close();
    }
  }
});
