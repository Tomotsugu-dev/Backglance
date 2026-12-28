import { expect, it, vi } from "vitest";
import { api as real, type HistoryFilter } from "@app/api/hindsight";

// 首页的演示把 api 整个换成 mock。少一个方法，页面在 effect 里调用时直接抛 TypeError，整个演示白屏
it("has exactly the methods of the real API", async () => {
  // api-mock 一加载就读语言和保存的状态，测试环境没有 localStorage
  vi.stubGlobal("localStorage", { getItem: () => null, setItem: () => {} });
  const { api: mock } = await import("./api-mock");

  expect(Object.keys(mock).sort()).toEqual(Object.keys(real).sort());
});

// 归类应用页的拖动在演示里要和真的应用一样：一个应用只在一个组里
it("moves a merged app out of its old group", async () => {
  vi.stubGlobal("localStorage", { getItem: () => null, setItem: () => {} });
  const { api: mock } = await import("./api-mock");

  await mock.mergeAppGroup("cursor.exe", "g-terminal");
  const holders = (await mock.listAppGroups()).filter((g) =>
    g.members.some((m) => m.processName === "cursor.exe"),
  );
  expect(holders.map((g) => g.id)).toEqual(["g-terminal"]);
});

it("puts an unmerged app in a group of its own, with the category of the group it leaves", async () => {
  vi.stubGlobal("localStorage", { getItem: () => null, setItem: () => {} });
  const { api: mock } = await import("./api-mock");

  await mock.unmergeAppGroup("Code");
  const groups = await mock.listAppGroups();
  const own = groups.find((g) => g.id === "Code");
  expect(own?.categoryId).toBe("code");
  expect(own?.members.map((m) => m.processName)).toEqual(["Code"]);
  const vscode = groups.find((g) => g.id === "g-vscode");
  expect(vscode?.members.some((m) => m.processName === "Code")).toBe(false);
});

// 周报页收到 all_done 才停止转圈；收到 segment_done 后按周一再取一次正文
it("finishes a weekly report and keeps it for that week", async () => {
  vi.stubGlobal("localStorage", { getItem: () => null, setItem: () => {} });
  vi.useFakeTimers();
  const { api: mock, SUMMARY_PROGRESS_EVENT } = await import("./api-mock");
  const { listen } = await import("./tauri/event");
  const phases: string[] = [];
  const unlisten = await listen<{ phase: string; source: string }>(SUMMARY_PROGRESS_EVENT, (e) => {
    if (e.payload.source === "weekly") phases.push(e.payload.phase);
  });

  const run = mock.generateWeekSummary("2026-11-23", false, true);
  await vi.runAllTimersAsync();
  await run;
  unlisten();
  vi.useRealTimers();

  expect(phases[phases.length - 1]).toBe("all_done");
  const row = await mock.getWeekSummary("2026-11-23");
  expect(row).toMatchObject({
    source: "weekly",
    localDate: "2026-11-23",
    label: "2026-11-23 ~ 2026-11-29",
    status: "ok",
  });
  expect(row?.content).not.toBe("");

  await mock.clearWeekSummary("2026-11-23");
  expect(await mock.getWeekSummary("2026-11-23")).toBeNull();
});

// 周报的每日检查和正文一样用页面的语言；星期名照应用里的表
it("names the days of the weekly check in the page language", async () => {
  vi.stubGlobal("localStorage", { getItem: () => null, setItem: () => {} });
  const { api: mock } = await import("./api-mock");
  const i18n = (await import("@app/i18n")).default;

  const names = async (lng: string) => {
    await i18n.changeLanguage(lng);
    return (await mock.precheckWeekSummary("2026-11-23")).days.map((d) => d.weekday);
  };
  expect(await names("en")).toEqual(["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"]);
  expect(await names("ja")).toEqual(["月", "火", "水", "木", "金", "土", "日"]);
  expect((await names("es"))[2]).toBe("Mié");
  expect((await names("pt"))[0]).toBe("Seg");
  expect((await names("zh-CN"))[6]).toBe("周日");
});

// 「2026-11-23」是访客本地的日期。按 UTC 解析的话，UTC 以西的访客看到的日期整体早一天
it("dates the weekly check from the visitor's own Monday", async () => {
  vi.stubGlobal("localStorage", { getItem: () => null, setItem: () => {} });
  vi.stubEnv("TZ", "America/New_York");
  const { api: mock } = await import("./api-mock");

  const days = (await mock.precheckWeekSummary("2026-11-23")).days;
  vi.unstubAllEnvs();
  expect(days.map((d) => d.date)).toEqual([
    "2026-11-23",
    "2026-11-24",
    "2026-11-25",
    "2026-11-26",
    "2026-11-27",
    "2026-11-28",
    "2026-11-29",
  ]);
});

// 和应用一样：同步跑完才返回。跑的时候状态里标着「同步中」，跑完更新同步时间
it("keeps a sync in flight until the round is done", async () => {
  vi.stubGlobal("localStorage", { getItem: () => null, setItem: () => {} });
  vi.useFakeTimers();
  const { api: mock } = await import("./api-mock");

  for (const sync of [mock.syncNow, mock.syncRetryFailed]) {
    const before = (await mock.syncStatus()).lastPushedAt;
    let done = false;
    const run = sync().then(() => (done = true));
    await vi.advanceTimersByTimeAsync(100);
    expect(done).toBe(false);
    expect((await mock.syncStatus()).syncInFlight).toBe(true);

    await vi.runAllTimersAsync();
    await run;
    const after = await mock.syncStatus();
    expect(after.syncInFlight).toBe(false);
    expect(after.lastPushedAt).not.toBe(before);
  }
  vi.useRealTimers();
});

/** 跑完 run 期间的所有计时器，返回 source 这一路收到的最后一个阶段。 */
async function lastPhase(source: string, run: () => Promise<unknown>): Promise<string> {
  const { SUMMARY_PROGRESS_EVENT } = await import("./api-mock");
  const { listen } = await import("./tauri/event");
  const phases: string[] = [];
  const unlisten = await listen<{ phase: string; source: string }>(SUMMARY_PROGRESS_EVENT, (e) => {
    if (e.payload.source === source) phases.push(e.payload.phase);
  });
  const done = run();
  await vi.runAllTimersAsync();
  await done;
  unlisten();
  return phases[phases.length - 1];
}

// 和应用一样：先逐天补今天以前缺的日报，再生成周报；补上的天在每日检查里算有日报
it("fills the missing daily reports before the weekly one", async () => {
  vi.stubGlobal("localStorage", { getItem: () => null, setItem: () => {} });
  vi.useFakeTimers();
  // 周日晚上：周六能补，今天不补
  vi.setSystemTime(new Date(2026, 10, 29, 21));
  const { api: mock, SUMMARY_PROGRESS_EVENT } = await import("./api-mock");
  const { listen } = await import("./tauri/event");
  const weekly: { phase: string; fillDate?: string | null }[] = [];
  const unlisten = await listen<{ phase: string; source: string; fillDate?: string | null }>(
    SUMMARY_PROGRESS_EVENT,
    (e) => {
      if (e.payload.source === "weekly") weekly.push(e.payload);
    },
  );

  const run = mock.generateWeekSummary("2026-11-23", false, true, null, true);
  await vi.runAllTimersAsync();
  await run;
  unlisten();
  vi.useRealTimers();

  expect(weekly.filter((p) => p.phase === "filling_daily").map((p) => p.fillDate)).toEqual([
    "2026-11-28",
  ]);
  expect(weekly[weekly.length - 1].phase).toBe("all_done");
  const days = (await mock.precheckWeekSummary("2026-11-23")).days;
  expect(days.map((d) => d.hasDaily)).toEqual([true, true, true, true, true, true, false]);
});

// 停止要真的停：日报、周报共用一个停止开关，收尾发 cancelled，不再写后面的段
it("stops a daily or weekly report when asked", async () => {
  vi.stubGlobal("localStorage", { getItem: () => null, setItem: () => {} });
  vi.useFakeTimers();
  const { api: mock } = await import("./api-mock");

  const daily = await lastPhase("daily", async () => {
    const run = mock.generateDaySummary("2026-11-20", true, null);
    await mock.cancelDaySummary();
    await run;
  });
  const weekly = await lastPhase("weekly", async () => {
    const run = mock.generateWeekSummary("2026-11-16", false, true);
    await mock.cancelDaySummary();
    await run;
  });
  vi.useRealTimers();

  expect(daily).toBe("cancelled");
  expect(weekly).toBe("cancelled");
  expect(await mock.getWeekSummary("2026-11-16")).toBeNull();
});

// 和应用一样：停止后问题留在会话里，回答不存
it("keeps the question but not the answer when a chat is stopped", async () => {
  vi.stubGlobal("localStorage", { getItem: () => null, setItem: () => {} });
  vi.useFakeTimers();
  const { api: mock } = await import("./api-mock");

  const run = mock.chatAsk("stop me", null, "en", "ask-1");
  expect(await mock.chatCancel("ask-1")).toBe(true);
  await vi.runAllTimersAsync();
  const result = await run;
  vi.useRealTimers();

  expect(result.cancelled).toBe(true);
  const messages = await mock.chatGetMessages(result.conversationId);
  expect(messages.map((m) => m.role)).toEqual(["user"]);
  expect(await mock.chatCancel("ask-1")).toBe(false);
});

// 演示的默认设置存的是中文。英文页面保存一次设置（比如确认隐私）后，示例值仍是英文；
// 访客自己写的内容原样保留
it("keeps the sample AI settings in the page language after a save", async () => {
  vi.stubGlobal("localStorage", { getItem: () => null, setItem: () => {} });
  const { api: mock } = await import("./api-mock");
  const { DEMO_PROFILE_ID } = await import("./fixtures");
  const i18n = (await import("@app/i18n")).default;
  await i18n.changeLanguage("en");

  const shown = await mock.getSettings();
  const saved = await mock.updateSettings({ chatPrivacyAcknowledged: true });
  expect(saved.ai.userBrief).toBe(shown.ai.userBrief);
  expect(saved.ai.segments).toEqual(shown.ai.segments);
  expect(saved.ai.promptLanguage).toBe("en");
  expect(saved.ai.visibility?.profiles?.[DEMO_PROFILE_ID]?.name).toBe(
    shown.ai.visibility?.profiles?.[DEMO_PROFILE_ID]?.name,
  );

  const edited = await mock.updateSettings({
    ai: {
      ...saved.ai,
      userBrief: "My own words",
      promptOverrides: { ...saved.ai.promptOverrides, systemEn: "My prompt" },
    },
  });
  expect(edited.ai.userBrief).toBe("My own words");
  expect(edited.ai.promptOverrides.systemEn).toBe("My prompt");
  await i18n.changeLanguage("zh-CN");
});

// 改过的段一直在：切走再回来时页面会重新读，读到的还是改过的文字；重新生成后回到示例
it("keeps an edited report segment until the report runs again", async () => {
  vi.stubGlobal("localStorage", { getItem: () => null, setItem: () => {} });
  const { api: mock } = await import("./api-mock");
  const d = new Date();
  const today = `${d.getFullYear()}-${String(d.getMonth() + 1).padStart(2, "0")}-${String(d.getDate()).padStart(2, "0")}`;

  const before = await mock.getDaySummary(today);
  await mock.editSummarySegment("daily", today, 1, "EDITMARK");
  const reread = await mock.getDaySummary(today);
  expect(reread[1].content).toBe("EDITMARK");
  expect(reread[0].content).toBe(before[0].content);

  vi.useFakeTimers();
  const run = mock.generateDaySummary(today, true, null);
  await vi.runAllTimersAsync();
  await run;
  vi.useRealTimers();
  expect((await mock.getDaySummary(today))[1].content).toBe(before[1].content);
});

// 下完的模型出现在「我的模型」里，删掉后消失
it("lists a downloaded model under My models until it is deleted", async () => {
  vi.stubGlobal("localStorage", { getItem: () => null, setItem: () => {} });
  vi.useFakeTimers();
  const { api: mock } = await import("./api-mock");

  const run = mock.downloadModel("demo/repo", "new-model.gguf", 1000);
  await vi.runAllTimersAsync();
  const path = await run;
  vi.useRealTimers();

  const listed = (await mock.listLocalModels()).find((m) => m.filename === "new-model.gguf");
  expect(listed).toMatchObject({ path, sizeBytes: 1000, isMmproj: false });
  await mock.deleteModel("new-model.gguf");
  expect((await mock.listLocalModels()).some((m) => m.filename === "new-model.gguf")).toBe(false);
});

// 暂停的下载留下半成品，界面据此显示「继续」；再下从断点接着下
it("pauses a model download and keeps what it got", async () => {
  vi.stubGlobal("localStorage", { getItem: () => null, setItem: () => {} });
  vi.useFakeTimers();
  const { api: mock } = await import("./api-mock");

  const run = mock.downloadModel("demo/repo", "paused.gguf", 2000);
  const failed = run.catch((e: unknown) => String(e));
  await vi.advanceTimersByTimeAsync(500);
  await mock.cancelModelDownload("paused.gguf");
  await vi.runAllTimersAsync();
  const error = await failed;

  expect(error).toMatch(/^download cancelled/);
  const partial = (await mock.listPartialDownloads()).find((p) => p.filename === "paused.gguf");
  expect(partial?.downloadedBytes).toBeGreaterThan(0);

  const resumed = mock.downloadModel("demo/repo", "paused.gguf", 2000);
  await vi.runAllTimersAsync();
  await resumed;
  vi.useRealTimers();
  expect((await mock.listPartialDownloads()).some((p) => p.filename === "paused.gguf")).toBe(false);
});

/** 今天往前数 `offset` 天的 "YYYY-MM-DD"。 */
function dayKey(offset: number): string {
  const d = new Date();
  d.setDate(d.getDate() + offset);
  const pad = (n: number) => String(n).padStart(2, "0");
  return `${d.getFullYear()}-${pad(d.getMonth() + 1)}-${pad(d.getDate())}`;
}

/** 只看 `offset` 那一天，别的都不筛。 */
function onDay(offset: number): HistoryFilter {
  const day = dayKey(offset);
  return { days: { from: day, to: day }, hours: null, apps: [], categories: [], deviceId: null };
}

// 颜色条上的段不能重叠，每张截图都要落在它那个应用的段里，否则搜索页会画出叠在一起的块
it("lays each demo day out as segments that do not overlap and hold the screenshots", async () => {
  vi.stubGlobal("localStorage", { getItem: () => null, setItem: () => {} });
  const { api: mock } = await import("./api-mock");

  const segments = await mock.getAppSegments({ from: dayKey(-6), to: dayKey(0) });
  expect([...new Set(segments.map((s) => s.startedAt.slice(0, 10)))]).toEqual(
    [-6, -5, -4, -3, -2, -1, 0].map(dayKey),
  );
  segments.forEach((s, i) => {
    expect(s.startedAt < s.endedAt).toBe(true);
    if (i > 0) expect(segments[i - 1].endedAt <= s.startedAt).toBe(true);
  });
  for (const shot of await mock.getScreenshots(onDay(-1))) {
    const at = segments.find((s) => s.startedAt <= shot.capturedAt && shot.capturedAt < s.endedAt);
    expect(at?.appId).toBe(shot.appId);
  }
});

// 每个应用的时长要和统计页里那台设备的一样；没选设备是本机
it("gives each app the same time on the color bar as on the stats page of the device", async () => {
  vi.stubGlobal("localStorage", { getItem: () => null, setItem: () => {} });
  const { api: mock } = await import("./api-mock");

  const today = { from: dayKey(0), to: dayKey(0) };
  for (const [device, stats] of [
    [undefined, "demo-self"],
    ["demo-mac", "demo-mac"],
  ] as const) {
    const onBar = new Map<string, number>();
    for (const s of await mock.getAppSegments(today, device)) {
      const minutes = (Date.parse(s.endedAt) - Date.parse(s.startedAt)) / 60000;
      onBar.set(s.appId, (onBar.get(s.appId) ?? 0) + minutes);
    }
    const apps = await mock.getDayApps(0, undefined, stats);
    expect(Object.fromEntries(onBar)).toEqual(
      Object.fromEntries(apps.map((a) => [a.groupId, a.minutes])),
    );
  }
});

// 本机搜到的每一条都要落在当天 chrome 那段上，否则橙点会标在别的应用上
it("puts every demo search hit of this device on a Chrome segment of its day", async () => {
  vi.stubGlobal("localStorage", { getItem: () => null, setItem: () => {} });
  const { api: mock } = await import("./api-mock");

  for (const query of ["backglance", "ocr", "rust"]) {
    const hits = (await mock.memorySearch(query)).hits.filter((h) => h.fromThisDevice);
    expect(hits.length).toBeGreaterThan(0);
    for (const h of hits) {
      const day = h.startedAt.slice(0, 10);
      const at = (await mock.getAppSegments({ from: day, to: day })).find(
        (s) => s.startedAt <= h.startedAt && h.endedAt <= s.endedAt,
      );
      expect(at?.appId).toBe("chrome.exe");
    }
  }
});

// 截图按时段、应用筛；别的设备的截图不在这台电脑上，一张也没有
it("filters the demo screenshots by hours, app and device", async () => {
  vi.stubGlobal("localStorage", { getItem: () => null, setItem: () => {} });
  const { api: mock } = await import("./api-mock");
  const hourOf = (ts: string) => parseInt(ts.slice(11, 13), 10);

  const all = await mock.getScreenshots(onDay(0));
  const some = await mock.getScreenshots({
    ...onDay(0),
    hours: { from: "08:00", to: "12:00" },
    apps: ["chrome.exe"],
  });

  expect(some).toEqual(
    all.filter(
      (s) => s.appId === "chrome.exe" && hourOf(s.capturedAt) >= 8 && hourOf(s.capturedAt) < 12,
    ),
  );
  // 落在真截图那段里的，用那张真截图
  expect(some[0].screenshotPath).toBe("/demo/screenshots/github-files.jpg");
  expect(await mock.getScreenshots({ ...onDay(0), deviceId: "demo-mac" })).toEqual([]);
});

// 图片文件名写错，演示里就是一张裂图
it("has a picture file for every demo screenshot", async () => {
  vi.stubGlobal("localStorage", { getItem: () => null, setItem: () => {} });
  const { api: mock } = await import("./api-mock");
  const files = Object.keys(import.meta.glob("./public/screenshots/*.jpg")).map((f) =>
    f.replace("./public", "/demo"),
  );

  const used = new Set<string>();
  for (let day = 0; day > -14; day--) {
    for (const s of await mock.getScreenshots(onDay(day))) used.add(s.screenshotPath);
  }
  expect([...used].filter((path) => !files.includes(path))).toEqual([]);
  expect(files.filter((path) => !used.has(path))).toEqual([]);
});

// 关键词搜索加日期、时段、设备；marks 是全部命中，只有第一页带
it("narrows a demo search by day, hours and device, and marks every hit", async () => {
  vi.stubGlobal("localStorage", { getItem: () => null, setItem: () => {} });
  const { api: mock } = await import("./api-mock");
  const anywhere = { ...onDay(0), days: null };

  const page = await mock.memorySearch("backglance", 1, 0);
  expect(page.hits).toHaveLength(1);
  expect(page.marks).toHaveLength(page.total);
  expect(page.total).toBeGreaterThan(1);
  expect((await mock.memorySearch("backglance", 1, 1)).marks).toEqual([]);

  // 「ocr」那几条都是昨天的
  expect((await mock.memorySearch("ocr", 30, 0, onDay(0))).total).toBe(0);
  const noon = await mock.memorySearch("rust", 30, 0, {
    ...anywhere,
    hours: { from: "12:00", to: "00:00" },
  });
  expect(noon.total).toBe(0);
  const mac = await mock.memorySearch("ocr", 30, 0, { ...anywhere, deviceId: "demo-mac" });
  expect(mac.hits.map((h) => [h.fromThisDevice, h.screenshotPath])).toEqual([[false, null]]);
});

// 和真的命令一样，颜色条一次最多 31 天，截图一次刚好一天
it("refuses more than 31 days of color bars, and more than one day of screenshots", async () => {
  vi.stubGlobal("localStorage", { getItem: () => null, setItem: () => {} });
  const { api: mock } = await import("./api-mock");

  const month = await mock.getAppSegments({ from: dayKey(-30), to: dayKey(0) });
  expect(month.length).toBeGreaterThan(0);
  await expect(mock.getAppSegments({ from: dayKey(-31), to: dayKey(0) })).rejects.toMatch(/31/);
  const twoDays = { from: dayKey(-1), to: dayKey(0) };
  await expect(mock.getScreenshots({ ...onDay(0), days: twoDays })).rejects.toMatch(/one day/);
});
