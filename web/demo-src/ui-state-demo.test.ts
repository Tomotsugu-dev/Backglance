import { afterEach, expect, it, vi } from "vitest";

afterEach(() => {
  vi.unstubAllGlobals();
  vi.resetModules();
});

function stubLocalStorage(entries: Record<string, string>) {
  const store = new Map(Object.entries(entries));
  vi.stubGlobal("localStorage", {
    get length() {
      return store.size;
    },
    key: (i: number) => [...store.keys()][i] ?? null,
    getItem: (k: string) => store.get(k) ?? null,
    setItem: (k: string, v: string) => void store.set(k, v),
    removeItem: (k: string) => void store.delete(k),
  });
  return store;
}

it("shows no 「新」 badge on a first visit: the plugins count as seen", async () => {
  stubLocalStorage({});

  await import("./ui-state-demo");

  const { getUiState } = await import("@app/state/uiState");
  expect(getUiState("hindsight.plugins.seen")).toBe("1");
});

it("keeps what the visitor saved on an earlier visit", async () => {
  stubLocalStorage({ "hindsight.sidebar.style": "icons" });

  await import("./ui-state-demo");

  const { getUiState } = await import("@app/state/uiState");
  expect(getUiState("hindsight.sidebar.style")).toBe("icons");
});
