"use strict";

const { describe, expect, test } = require("bun:test");
const { readFileSync } = require("node:fs");
const { join } = require("node:path");
const { installDirectFrontendRuntime } = require("./webui_runtime_stub.js");

function loadSendShortcutRuntime(cookie = "", location = { protocol: "http:", port: "38199" }) {
  installDirectFrontendRuntime();
  const source = readFileSync(join(import.meta.dir, "../src/webui/app.js"), "utf8");
  const eventBindings = source.indexOf("\nelements.tabs.querySelectorAll");
  if (eventBindings < 0) throw new Error("could not isolate WebUI send shortcut runtime");
  const factory = new Function("document", "performance", "matchMedia", "localStorage", `${source.slice(0, eventBindings)}
    return { state, browserPort, BROWSER_PORT, portScopedCookieName, SEND_SHORTCUT_COOKIE,
      readSendShortcutCookie, sendShortcutHint, sendShortcutPressed };`);
  const input = { value: "", style: {}, scrollHeight: 0 };
  const storage = new Map();
  return factory(
    {
      cookie, location, querySelector: (selector) => selector === "#prompt-input" ? input : null,
      documentElement: { classList: { toggle() {} } },
    },
    { now: () => 0 },
    () => ({ matches: false, addEventListener: () => {} }),
    { getItem: (key) => storage.get(key) ?? null, setItem: (key, value) => storage.set(key, value) },
  );
}

function key(overrides = {}) {
  return { key: "Enter", shiftKey: false, altKey: false, ctrlKey: false, metaKey: false, ...overrides };
}

describe("WebUI port-local send shortcut preference", () => {
  test("the default keeps plain Enter multiline and modifiers submit", () => {
    const { state, sendShortcutHint, sendShortcutPressed } = loadSendShortcutRuntime();
    expect(state.sendShortcut).toBe("modified-enter");
    expect(sendShortcutHint()).toBe("Enter 换行 · Shift/Alt+Enter 发送");
    expect(sendShortcutPressed(key(), state.sendShortcut)).toBe(false);
    expect(sendShortcutPressed(key({ shiftKey: true }), state.sendShortcut)).toBe(true);
    expect(sendShortcutPressed(key({ altKey: true }), state.sendShortcut)).toBe(true);
  });

  test("migrates the matching port's old preference into origin-local storage", () => {
    const first = loadSendShortcutRuntime("me_send_shortcut_p38199=enter");
    const second = loadSendShortcutRuntime(
      "me_send_shortcut_p38199=enter; me_send_shortcut_p38201=modified-enter",
      { protocol: "http:", port: "38201" },
    );
    expect(first.SEND_SHORTCUT_COOKIE).toBe("me_send_shortcut_p38199");
    expect(first.state.sendShortcut).toBe("enter");
    expect(second.SEND_SHORTCUT_COOKIE).toBe("me_send_shortcut_p38201");
    expect(second.state.sendShortcut).toBe("modified-enter");
    expect(loadSendShortcutRuntime("me_send_shortcut=enter").state.sendShortcut)
      .toBe("modified-enter");
  });

  test("uses protocol defaults when the URL omits its port", () => {
    const runtime = loadSendShortcutRuntime();
    expect(runtime.portScopedCookieName("me_send_shortcut", { protocol: "http:", port: "" }))
      .toBe("me_send_shortcut_p80");
    expect(runtime.portScopedCookieName("me_send_shortcut", { protocol: "https:", port: "" }))
      .toBe("me_send_shortcut_p443");
    expect(runtime.BROWSER_PORT).toBe(38199);
    expect(runtime.browserPort({ protocol: "http:", port: "" })).toBe(80);
    expect(runtime.browserPort({ protocol: "https:", port: "" })).toBe(443);
  });

  test("the migrated preference can make plain Enter submit and modifiers multiline", () => {
    const runtime = loadSendShortcutRuntime("other=value; me_send_shortcut_p38199=enter; session=opaque");
    expect(runtime.state.sendShortcut).toBe("enter");
    expect(runtime.sendShortcutHint()).toBe("Enter 发送 · Shift/Alt+Enter 换行");
    expect(runtime.sendShortcutPressed(key(), "enter")).toBe(true);
    expect(runtime.sendShortcutPressed(key({ shiftKey: true }), "enter")).toBe(false);
    expect(runtime.sendShortcutPressed(key({ altKey: true }), "enter")).toBe(false);
  });

  test("unknown legacy values fall back safely and new preference writes stay off the wire", () => {
    const runtime = loadSendShortcutRuntime("me_send_shortcut_p38199=unknown");
    expect(runtime.state.sendShortcut).toBe("modified-enter");
    expect(runtime.readSendShortcutCookie("me_send_shortcut_p38199=%E0%A4%A"))
      .toBe("modified-enter");
    expect(runtime.sendShortcutPressed(key({ ctrlKey: true, shiftKey: true }), "modified-enter")).toBe(false);
    expect(runtime.sendShortcutPressed(key({ metaKey: true }), "enter")).toBe(false);
    expect(runtime.sendShortcutPressed({ ...key(), key: "a" }, "enter")).toBe(false);
    const source = readFileSync(join(import.meta.dir, "../src/webui/app.js"), "utf8");
    expect(source.includes("localStorage.setItem(SEND_SHORTCUT_PREFERENCE, state.sendShortcut)")).toBe(true);
    expect(source.includes("Max-Age=31536000; Path=/; SameSite=Lax")).toBe(false);
  });
});
function loadEscapeRuntime(turn, options = {}) {
  const source = readFileSync(join(import.meta.dir, "../src/webui/app.js"), "utf8");
  const start = source.indexOf("async function escapeAction()");
  const end = source.indexOf("\nfunction saveDraft()", start);
  if (start < 0 || end < 0) throw new Error("could not isolate WebUI Escape action");
  const input = { value: "保留草稿\n  indented text 🦀", selectionStart: 2, selectionEnd: 5 };
  const state = { selectedAgent: options.noAgent ? null : "main", drafts: new Map([["main", input.value]]) };
  const calls = [], messages = [], draftWrites = [];
  const action = new Function("state", "agentMeta", "currentStore", "flushPendingRender",
    "currentProjection", "sendCommand", "toast", "elements", "saveDraft", "autoSizeInput",
    `${source.slice(start, end)} return escapeAction;`)(
    state, () => ({ kind: options.readonly ? "sub-agent" : "interactive" }),
    () => ({ pendingPromptSubmission: options.pending }), () => {},
    () => ({ turnState: turn }), async (command) => calls.push(command),
    (message) => messages.push(message), { input },
    () => { draftWrites.push(input.value); state.drafts.set("main", input.value); },
    () => draftWrites.push("resize"),
  );
  return { action, input, state, calls, messages, draftWrites };
}

describe("WebUI composer Escape", () => {
  test("idle and completed turns retain the exact text, selection and synchronized draft", async () => {
    for (const turn of [null, { state: "completed" }]) {
      const runtime = loadEscapeRuntime(turn);
      const before = { ...runtime.input };
      await runtime.action();
      expect(runtime.input).toEqual(before);
      expect(runtime.state.drafts.get("main")).toBe(before.value);
      expect(runtime.draftWrites).toEqual([]);
      expect(runtime.calls).toEqual([]);
      expect(runtime.messages).toEqual([]);
    }
  });

  test("active abort, aborting notice and aborted rewind keep their existing behavior", async () => {
    for (const turn of ["active", "aborting", "aborted"]) {
      const runtime = loadEscapeRuntime({ state: turn, promptId: 42 });
      const before = runtime.input.value;
      await runtime.action();
      expect(runtime.input.value).toBe(before);
      expect(runtime.draftWrites).toEqual([]);
      expect(runtime.calls).toEqual(turn === "active" ? [{ command: "abort_turn", agent_id: "main" }]
        : turn === "aborted" ? [{ command: "rewind_context", agent_id: "main", event_id: 42 }] : []);
      expect(runtime.messages.length).toBe(turn === "aborting" ? 1 : 0);
    }
  });

  test("pending submission, readonly and unselected sessions never clear or submit", async () => {
    for (const options of [{ pending: true }, { readonly: true }, { noAgent: true }]) {
      const runtime = loadEscapeRuntime({ state: "active" }, options);
      const before = runtime.input.value;
      await runtime.action();
      expect(runtime.input.value).toBe(before);
      expect(runtime.state.drafts.get("main")).toBe(before);
      expect(runtime.draftWrites).toEqual([]);
      expect(runtime.calls).toEqual([]);
    }
  });
});
