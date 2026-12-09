"use strict";
const { test, expect } = require("bun:test");
const { readFileSync } = require("node:fs");
const { join } = require("node:path");
const source = readFileSync(join(import.meta.dir, "../src/webui/app.js"), "utf8");

function reloadEditor(request) {
  let click;
  const original = { default_model: "old", models: [] };
  const state = { modal: { settings: original, busy: false } };
  const button = { addEventListener(_, handler) { click = handler; } };
  const elements = { modalConfirm: {}, modalCancel: {}, modalClose: {} };
  const notices = [], refreshes = [];
  const bind = new Function("state", "elements", "api", "renderSettingsModal", "requestHttpSyncNow", "scheduleBackgroundWorkspaceSync", "toast", `${source.slice(source.indexOf("function bindSettingsReload("), source.indexOf("function openLocalSettings("))}; return bindSettingsReload;`)(
    state, elements, request, () => refreshes.push("editor"), () => refreshes.push("selected"), () => refreshes.push("background"), (...args) => notices.push(args),
  );
  bind({ querySelector: () => button });
  return { state, original, button, elements, notices, refreshes, click: () => click() };
}

test("reload applies the file response, refreshes all workspace views and releases controls", async () => {
  const loaded = { default_model: "new", models: [{ name: "new" }] };
  const ui = reloadEditor(async (path, options) => {
    expect(path).toBe("/api/settings/reload");
    expect(options.method).toBe("POST");
    return loaded;
  });
  await ui.click();
  expect(ui.state.modal.settings).toBe(loaded);
  expect(ui.refreshes).toEqual(["editor", "selected", "background"]);
  expect(ui.notices).toEqual([["配置已重新加载"]]);
  expect(ui.state.modal.busy).toBe(false);
  expect(ui.elements.modalConfirm.disabled).toBe(false);
});

test("reload failure retains editor contents and reports failure without claiming success", async () => {
  const ui = reloadEditor(async () => { throw new Error("重新加载失败：配置文件格式或内容无效"); });
  await ui.click();
  expect(ui.state.modal.settings).toBe(ui.original);
  expect(ui.refreshes).toEqual([]);
  expect(ui.notices).toEqual([["重新加载失败：配置文件格式或内容无效", true]]);
  expect(ui.button.textContent).toBe("重新加载");
  expect(ui.button.disabled).toBe(false);
  expect(ui.state.modal.busy).toBe(false);
});

test("repeated clicks cannot start overlapping reloads", async () => {
  let release, calls = 0;
  const ui = reloadEditor(() => { calls++; return new Promise(resolve => { release = resolve; }); });
  const pending = ui.click();
  expect(ui.state.modal.busy).toBe(true);
  expect(ui.button.disabled).toBe(true);
  await ui.click();
  expect(calls).toBe(1);
  release({ default_model: "new", models: [] });
  await pending;
  expect(ui.state.modal.busy).toBe(false);
});

test("saving applies immediately and refreshes the same shared workspace views", async () => {
  let modal;
  const draft = { default_model: "new", models: [{ name: "new" }] };
  const requests = [], refreshes = [], notices = [];
  const open = new Function("api", "openModal", "renderSettingsModal", "collectSettings", "requestHttpSyncNow", "scheduleBackgroundWorkspaceSync", "toast", `${source.slice(source.indexOf("async function openGatewaySettings("), source.indexOf("async function closeExternalWorkspace("))}; return openGatewaySettings;`)(
    async (path, options) => { requests.push([path, options]); return draft; }, value => { modal = value; }, () => {}, () => draft,
    () => refreshes.push("selected"), () => refreshes.push("background"), (...args) => notices.push(args),
  );
  await open();
  await modal.onConfirm();
  expect(JSON.parse(requests[1][1].body)).toEqual(draft);
  expect(refreshes).toEqual(["selected", "background"]);
  expect(notices).toEqual([["设置已保存并应用"]]);
  expect(source).toContain("保存后立即应用。正在进行的请求不受影响。");
  expect(source).not.toContain("重启 ME Gateway 后生效");
});
