//! 主题状态纯逻辑单测：默认值、非法值回落、系统解析、保存与 dataset 应用。
//! 运行：node --experimental-strip-types --test src/lib/theme.test.ts

import test from "node:test";
import assert from "node:assert/strict";
import {
  DEFAULT_THEME,
  THEME_STORAGE_KEY,
  applyTheme,
  installThemeSync,
  isThemePreference,
  loadTheme,
  resolveTheme,
  saveTheme,
} from "./theme.ts";
import type { ThemePreference } from "./theme.ts";

/** 测试用全局对象槽位；只替换本文件需要的 window/document，结束后完整还原。 */
interface GlobalSlots {
  window?: unknown;
  document?: unknown;
}

/** 内存版 localStorage；throws 置 true 时模拟隐私模式抛错。 */
function makeStorage(initial: Record<string, string> = {}, throws = false) {
  const store = new Map<string, string>(Object.entries(initial));
  return {
    store,
    getItem(key: string) {
      if (throws) throw new Error("storage disabled");
      return store.get(key) ?? null;
    },
    setItem(key: string, value: string) {
      if (throws) throw new Error("storage disabled");
      store.set(key, value);
    },
  };
}

/** 套用假 window/document 跑一段测试，并在 finally 中还原全局状态。 */
function withGlobals<T>(slots: GlobalSlots, run: () => T): T {
  const g = globalThis as GlobalSlots;
  const prev = { window: g.window, document: g.document };
  if ("window" in slots) g.window = slots.window;
  else delete g.window;
  if ("document" in slots) g.document = slots.document;
  else delete g.document;
  try {
    return run();
  } finally {
    if (prev.window === undefined) delete g.window;
    else g.window = prev.window;
    if (prev.document === undefined) delete g.document;
    else g.document = prev.document;
  }
}

/** 构造只记录 dataset 的假 document。 */
function fakeDocument() {
  return { documentElement: { dataset: {} as Record<string, string> } };
}

/** 构造带 localStorage 与 matchMedia 的假 window。 */
function fakeWindow(options: {
  storage?: ReturnType<typeof makeStorage>;
  prefersDark?: boolean;
  listeners?: {
    media: Set<(event: { matches: boolean }) => void>;
    removed: number;
  };
}) {
  const storage = options.storage ?? makeStorage();
  const listeners = options.listeners ?? { media: new Set(), removed: 0 };
  const media = {
    matches: options.prefersDark ?? false,
    media: "(prefers-color-scheme: dark)",
    addEventListener: (_type: string, cb: (event: { matches: boolean }) => void) => {
      listeners.media.add(cb);
    },
    removeEventListener: (_type: string, cb: (event: { matches: boolean }) => void) => {
      if (listeners.media.delete(cb)) listeners.removed += 1;
    },
  };
  return {
    localStorage: storage,
    matchMedia: () => media,
    dispatchEvent: () => true,
  };
}

test("loadTheme：无记录、非法值与存储不可用都回落到跟随系统", () => {
  assert.equal(DEFAULT_THEME, "system");

  withGlobals({ window: fakeWindow({ storage: makeStorage() }) }, () => {
    assert.equal(loadTheme(), "system");
  });

  withGlobals({ window: fakeWindow({ storage: makeStorage({ [THEME_STORAGE_KEY]: "neon" }) }) }, () => {
    assert.equal(loadTheme(), "system");
  });

  withGlobals({ window: fakeWindow({ storage: makeStorage({ [THEME_STORAGE_KEY]: "dark" }) }) }, () => {
    assert.equal(loadTheme(), "dark");
  });

  withGlobals({ window: fakeWindow({ storage: makeStorage({}, true) }) }, () => {
    assert.equal(loadTheme(), "system");
  });
});

test("isThemePreference：只认 light / dark / system", () => {
  assert.equal(isThemePreference("light"), true);
  assert.equal(isThemePreference("dark"), true);
  assert.equal(isThemePreference("system"), true);
  assert.equal(isThemePreference("auto"), false);
  assert.equal(isThemePreference(null), false);
  assert.equal(isThemePreference(undefined), false);
});

test("resolveTheme：显式选择优先于系统，system 跟随 prefersDark", () => {
  assert.equal(resolveTheme("light", true), "light");
  assert.equal(resolveTheme("light", false), "light");
  assert.equal(resolveTheme("dark", false), "dark");
  assert.equal(resolveTheme("dark", true), "dark");
  assert.equal(resolveTheme("system", true), "dark");
  assert.equal(resolveTheme("system", false), "light");
});

test("saveTheme：写入 ui.theme.v1 并返回规范化后的值；存储失败也不阻断", () => {
  const storage = makeStorage();
  withGlobals({ window: fakeWindow({ storage }) }, () => {
    assert.equal(saveTheme("dark"), "dark");
    assert.equal(storage.store.get(THEME_STORAGE_KEY), "dark");
    assert.equal(loadTheme(), "dark");
    assert.equal(saveTheme("light"), "light");
    assert.equal(storage.store.get(THEME_STORAGE_KEY), "light");
  });

  // 运行时若混入非法值，按默认值保存而不是写坏存储。
  const fallbackStorage = makeStorage();
  withGlobals({ window: fakeWindow({ storage: fallbackStorage }) }, () => {
    assert.equal(saveTheme("invalid" as ThemePreference), "system");
    assert.equal(fallbackStorage.store.get(THEME_STORAGE_KEY), "system");
  });

  withGlobals({ window: fakeWindow({ storage: makeStorage({}, true) }) }, () => {
    assert.equal(saveTheme("dark"), "dark");
  });
});

test("applyTheme：把解析后的主题写入 documentElement.dataset.theme", () => {
  const doc = fakeDocument();
  const win = fakeWindow({ prefersDark: true });
  withGlobals({ window: win, document: doc }, () => {
    assert.equal(applyTheme("dark"), "dark");
    assert.equal(doc.documentElement.dataset.theme, "dark");

    assert.equal(applyTheme("light"), "light");
    assert.equal(doc.documentElement.dataset.theme, "light");

    // system 实时读取 matchMedia（这里为深色）。
    assert.equal(applyTheme("system"), "dark");
    assert.equal(doc.documentElement.dataset.theme, "dark");
  });

  // 显式传 prefersDark 时以传入值为准。
  const doc2 = fakeDocument();
  withGlobals({ window: win, document: doc2 }, () => {
    assert.equal(applyTheme("system", false), "light");
    assert.equal(doc2.documentElement.dataset.theme, "light");
  });
});

test("installThemeSync：system 模式下随系统事件自动切换，手动模式不覆盖", () => {
  const storage = makeStorage({ [THEME_STORAGE_KEY]: "system" });
  const listeners = { media: new Set<(event: { matches: boolean }) => void>(), removed: 0 };
  const doc = fakeDocument();
  const win = fakeWindow({ storage, prefersDark: false, listeners });

  withGlobals({ window: win, document: doc }, () => {
    const uninstall = installThemeSync();
    assert.equal(listeners.media.size, 1);
    // 初始尚未应用时 dataset 为空，模拟系统切换后由监听器写入。
    for (const listener of listeners.media) listener({ matches: true });
    assert.equal(doc.documentElement.dataset.theme, "dark");
    for (const listener of listeners.media) listener({ matches: false });
    assert.equal(doc.documentElement.dataset.theme, "light");

    // 用户手动选浅色后，系统变深色不应覆盖显式选择。
    storage.setItem(THEME_STORAGE_KEY, "light");
    doc.documentElement.dataset.theme = "light";
    for (const listener of listeners.media) listener({ matches: true });
    assert.equal(doc.documentElement.dataset.theme, "light");

    uninstall();
    assert.equal(listeners.media.size, 0);
    assert.equal(listeners.removed, 1);
  });
});

test("installThemeSync：没有 matchMedia 时返回空解绑函数", () => {
  withGlobals({ window: { localStorage: makeStorage() } }, () => {
    const uninstall = installThemeSync();
    assert.equal(typeof uninstall, "function");
    uninstall();
  });
});
