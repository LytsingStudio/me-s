"use strict";
const { test, expect } = require("bun:test");
const { readFileSync } = require("node:fs");
const app = readFileSync(new URL("../src/webui/app.js", import.meta.url), "utf8");
const css = readFileSync(new URL("../src/webui/style.css", import.meta.url), "utf8");
function fn(name) {
  const start = app.search(new RegExp(`^(?:async )?function ${name}\\(`, "m"));
  if (start < 0) throw new Error(name);
  const end = app.slice(start + 1).search(/\n(?:async )?function /);
  return app.slice(start, end < 0 ? undefined : start + 1 + end);
}
const escapeHtml = (text) => String(text).replaceAll("&", "&amp;").replaceAll("<", "&lt;").replaceAll(">", "&gt;").replaceAll('"', "&quot;");
const render = new Function("messageIsVisible", "escapeHtml", "promptImageGalleryHtml", "formatTurnElapsed", "formatTurnTokens", "formatTurnCompletedAt", `${fn("renderMessageHtml")} return renderMessageHtml;`)(() => true, escapeHtml, () => "", () => "1s", () => "100", () => "now");

test("agent prompts retain full escaped text and source using the shared user card", () => {
  const content = "long <script>\n".repeat(200);
  const html = render({ kind: "user", content, sourceSessionId: "s-a1b2c3d4" });
  expect(html).toContain('class="message-block user agent-prompt"');
  expect(html).toContain("来自会话 s-a1b2c3d4");
  expect(html).toContain(escapeHtml(content));
  expect(html).not.toContain("<script>");
  expect(render({ kind: "user", content: "user" })).not.toContain("agent-prompt");
  expect(css).toContain("#c9b5f4"); expect(css).toContain("#8060a6");
});

test("normal finals keep cloning but omit regeneration only for agent-root turns", () => {
  const html = render({ kind: "turn-toolbar", targetSessionId: "s-a1b2c3d4" });
  expect(html).toContain("回复给会话 s-a1b2c3d4 · 用时 1s");
  expect(html).not.toContain("session-answer-target");
  expect(html).toContain("clone-turn"); expect(html).not.toContain("regenerate-turn");
  expect(render({ kind: "turn-toolbar" })).toContain("regenerate-turn");
  const estimate = new Function("messageIsVisible", "elements", `${fn("estimateTranscriptMessageHeight")} return estimateTranscriptMessageHeight;`)(() => true, {});
  expect(estimate({ kind: "turn-toolbar", targetSessionId: "s-a1b2c3d4" })).toBe(40);
  expect(estimate({ kind: "turn-toolbar" })).toBe(40);
});

test("copy confirmation captures the clicked ID, cancels without copying, and copies only on confirmation", async () => {
  let meta = { session_id: "s-a1b2c3d4" }, confirm, dialog;
  const copied = [];
  const click = new Function("agentMeta", "openConfirm", "copyTextToClipboard", "toast", `${fn("confirmSessionIdCopy")} return confirmSessionIdCopy;`)(() => meta, (...args) => { dialog = args; confirm = args[3]; }, async (id) => copied.push(id), () => {});
  click(); expect(dialog.slice(0, 3)).toEqual(["复制会话 ID", "是否复制会话 ID“s-a1b2c3d4”？", "复制"]);
  expect(copied).toEqual([]); // Closing the dialog never invokes its confirm callback.
  click(); meta = { session_id: "s-eeeeeeee" }; await confirm();
  expect(copied).toEqual(["s-a1b2c3d4"]);
  meta = {}; confirm = null; click(); expect(confirm).toBeNull();
  const html = readFileSync(new URL("../src/webui/index.html", import.meta.url), "utf8");
  expect(html.indexOf('id="status-session-id"')).toBeLessThan(html.indexOf('id="status-context-trigger"'));
  expect(app).toContain('elements.statusSessionId.addEventListener("click", confirmSessionIdCopy)');
});

test("all four Session cards show readable inputs and ordered source-aware answers", () => {
  new Function(readFileSync(new URL("../src/webui/tool-presenters.js", import.meta.url), "utf8"))();
  const p = globalThis.MeToolPresenters;
  const output = (value) => ({ result: { state: "Succeeded", value } });
  for (const name of ["Find", "GetInfo", "Ask", "ViewChatHistory"]) expect(p.has(`Session.${name}`)).toBe(true);
  expect(p.summarize("Session.Find", {}).summary).toBe("全部会话");
  const ask = p.renderDetails(p.describe("Session.Ask", { session_id: "s-a1b2c3d4", prompt: "review" }, output({ session_id: "s-a1b2c3d4", reply: "<reply>\nfull" })));
  expect(ask).toContain("询问内容"); expect(ask).toContain("&lt;reply&gt;\nfull");
  const history = p.renderDetails(p.describe("Session.ViewChatHistory", { session_id: "s-a1b2c3d4" }, output({ turns: [
    { turn: 2, state: "completed", inputs: [{ kind: "agent_prompt", source_session_id: "s-eeeeeeee", content: "agent text" }, { kind: "user_follow_up", content: "follow" }], answer: "final" },
    { turn: 3, state: "interrupted", inputs: [{ kind: "user_prompt", content: "unfinished" }], answer: null },
  ] })));
  for (const text of ["第 2 轮", "第 3 轮", "来自会话 s-eeeeeeee", "用户追问", "已中断", "unfinished"]) expect(history).toContain(text);
  expect(history.indexOf("agent text")).toBeLessThan(history.indexOf("unfinished"));
});
