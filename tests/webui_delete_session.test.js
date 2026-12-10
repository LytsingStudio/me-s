"use strict";
const { test, expect } = require("bun:test");
const { readFileSync } = require("node:fs");
const { join } = require("node:path");
const source = readFileSync(join(import.meta.dir, "../src/webui/app.js"), "utf8");
function deletion(payload) {
  const commands = [], notices = [], dialogs = [];
  const open = new Function("state", "api", "toast", "openConfirm", "sendCommand", "encodeURIComponent", `${source.slice(source.indexOf("async function openDeleteAgent("), source.indexOf("function openChoice("))}; return openDeleteAgent;`)(
    { selectedAgent: "selected", snapshot: { agents: [{ id: "selected", title: "当前会话" }, { id: "target", title: "目标会话" }] } },
    async path => { expect(path).toBe("/api/deletion-blocker/target"); return payload; },
    (...args) => notices.push(args), (...args) => dialogs.push(args), async command => commands.push(command), encodeURIComponent,
  );
  return { open: () => open("target"), commands, notices, dialogs };
}
test("running terminals show the exact warning and require explicit confirmation for the target session", async () => {
  const ui = deletion({ blocker: null, running_terminals: true });
  await ui.open();
  expect(ui.dialogs[0][0]).toContain("目标会话");
  expect(ui.dialogs[0][1]).toBe("此会话中仍有终端正在运行。删除会话将终止相关进程并销毁终端，是否继续？");
  expect(ui.dialogs[0][2]).toBe("终止终端并删除");
  expect(ui.commands).toEqual([]);
  await ui.dialogs[0][3]();
  expect(ui.commands).toEqual([{ command: "delete_agent", agent_id: "target", terminate_terminals: true }]);
});
test("cancelling the confirmation does not submit or terminate anything", async () => {
  const ui = deletion({ blocker: null, running_terminals: true });
  await ui.open();
  expect(ui.commands).toEqual([]);
});
test("a session without running terminals keeps the ordinary irreversible deletion confirmation", async () => {
  const ui = deletion({ blocker: null, running_terminals: false });
  await ui.open();
  expect(ui.dialogs[0][1]).toContain("此操作不可恢复");
  expect(ui.dialogs[0][2]).toBe("永久删除");
  await ui.dialogs[0][3]();
  expect(ui.commands[0].terminate_terminals).toBe(false);
});
test("non-terminal blockers still prohibit deletion", async () => {
  const ui = deletion({ blocker: "会话正在运行", running_terminals: true });
  await ui.open();
  expect(ui.dialogs[0][0]).toBe("无法删除会话");
  await ui.dialogs[0][3]();
  expect(ui.commands).toEqual([]);
});
