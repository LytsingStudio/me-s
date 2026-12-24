"use strict";

const { describe, expect, test } = require("bun:test");
const { readFileSync } = require("node:fs");
const { join } = require("node:path");

const source = readFileSync(join(import.meta.dir, "../src/webui/tool-presenters.js"), "utf8");
new Function(source)();
const presenters = globalThis.MeToolPresenters;

function succeeded(value, updates = []) {
  return {
    text: "",
    updates,
    result: { state: "Succeeded", exitCode: null, value, rawDetail: JSON.stringify(value) },
  };
}

describe("shared WebUI tool presenters", () => {
  test("image attachment metadata tolerates missing or malformed formats without exposing source data", () => {
    const image = { sha256: "a".repeat(64), width: 2, height: 3, source: "/private.png" };
    for (const format of [undefined, null, 123, "../../png", "PNG"]) {
      const [attachment] = presenters.imageAttachments("Image.View", succeeded({ image: { ...image, format } }));
      expect(attachment).toEqual({ sha256: image.sha256, width: 2, height: 3, format: format === "PNG" ? "png" : "img" });
    }
    expect(presenters.imageAttachments("Image.Send", succeeded({ images: [{ image: { ...image, width: 0 } }, { image: { ...image, sha256: "bad" } }] }))).toEqual([]);
  });

  test("File.Send exposes only ordered file metadata and never image attachments", () => {
    const files = [{ path: "/output/photo.png", name: "photo.png", size: 0 }, { path: "/output/report.zip", name: "report.zip", size: 1024 }];
    expect(presenters.fileAttachments("File.Send", succeeded({ files }))).toEqual(files);
    expect(presenters.imageAttachments("File.Send", succeeded({ files }))).toEqual([]);
    expect(presenters.fileAttachments("File.Send", undefined)).toEqual([]);
    expect(presenters.fileAttachments("File.Send", { result: { state: "Failed", value: { files } } })).toEqual([]);
    expect(presenters.fileAttachments("File.Stat", succeeded({ files }))).toEqual([]);
    expect(presenters.fileAttachments("File.Send", succeeded({ files: [null, {}, { ...files[0], size: -1 }, { ...files[0], name: null }] }))).toEqual([]);
    expect(presenters.summarize("File.Send", { paths: ["a", "b"] })).toMatchObject({ title: "发送文件", summary: "2 个文件" });
  });

  test("explicitly covers every first-party and historical compatibility tool", () => {
    expect(presenters.KNOWN_TOOLS).toHaveLength(75);
    expect(new Set(presenters.KNOWN_TOOLS).size).toBe(75);
    expect(presenters.names().sort()).toEqual([...presenters.KNOWN_TOOLS].sort());
    for (const name of presenters.KNOWN_TOOLS) expect(presenters.has(name)).toBe(true);
  });

  test("GAIS discovery lists identities and other tools keep the selected server visible", () => {
    const result = succeeded({ servers: [{ id: "03a7f2bc", name: "图像 服务" }, { id: "abc12345", name: "图像 服务" }], unavailable: 1 });
    const html = presenters.renderDetails(presenters.describe("GAIS.Available", {}, result));
    for (const value of ["无参数", "可用服务", "03a7f2bc", "abc12345", "图像 服务", "暂不可用"]) expect(html).toContain(value);
    expect(presenters.summarize("GAIS.Models", { id: "03a7f2bc" }).summary).toBe("03a7f2bc");
    const model = presenters.renderDetails(presenters.describe("GAIS.Models", { id: "03a7f2bc" }, succeeded({ data: { server_id: "03a7f2bc", server_name: "图像 服务", models: [] } })));
    expect(model).toContain("服务 ID"); expect(model).toContain("图像 服务");
  });

  test("GAIS discovery shows detailed failures as escaped text", () => {
    const html = presenters.renderDetails(presenters.describe("GAIS.Available", {}, succeeded({ servers: [], unavailable: 1,
      failures: [{ target: "http://service", attempts: 4, code: "gais_connection", message: "Connection refused <script>" }] })));
    expect(html).toContain("连接失败"); expect(html).toContain("尝试次数");
    expect(html).toContain("http://service"); expect(html).toContain("Connection refused &lt;script&gt;");
    expect(html).not.toContain("<script>");
  });

  test("GAIS models display ordered descriptions as text and tolerate historical records without them", () => {
    const result = succeeded({ protocol_version: "1.0", ok: true, data: {
      server_id: "03a7f2bc", server_name: "图像 服务",
      models: [
        { model: "MOSS-Image-Base", type: "image", description: '有序参考图编辑 <img src=x onerror="alert(1)">' },
        { model: "Older-Model", type: "video" },
      ],
    } });
    const details = presenters.describe("GAIS.Models", { id: "03a7f2bc" }, result);
    const html = presenters.renderDetails(details);
    const primary = html.split('<details class="tool-raw"')[0];
    expect(primary).toContain("简介");
    expect(primary).toContain("有序参考图编辑 &lt;img");
    expect(primary).not.toContain("<img");
    expect(primary).not.toContain("undefined");
    expect(primary.indexOf("MOSS-Image-Base")).toBeLessThan(primary.indexOf("Older-Model"));
    expect(result.result.value.data.models[0].description).toContain("<img");
  });

  test("keeps every input summary on one stable line", () => {
    for (const name of presenters.KNOWN_TOOLS) {
      const first = presenters.summarize(name, {});
      const second = presenters.summarize(name, {});
      expect(first).toEqual(second);
      expect(first.title).not.toBe("");
      expect(first.summary).not.toMatch(/[\r\n]/);
    }
  });

  test("omits output blocks until output actually exists", () => {
    for (const name of presenters.KNOWN_TOOLS) {
      const pending = presenters.describe(name, {}, undefined);
      expect(pending.inputBlocks.length).toBeGreaterThan(0);
      expect(pending.outputBlocks).toEqual([]);
      expect(presenters.renderDetails(pending)).not.toContain("tool-output-section");

      const completed = presenters.describe(name, {}, succeeded({}));
      expect(completed.outputBlocks.length).toBeGreaterThan(0);
      expect(presenters.renderDetails(completed)).toContain("tool-output-section");
    }
  });

  test("renders CurrentTime as one no-argument instant with all result fields", () => {
    expect(presenters.summarize("CurrentTime", {})).toMatchObject({
      title: "查询当前时间", summary: "",
    });
    const details = presenters.describe("CurrentTime", {}, succeeded({
      local_rfc3339: "2026-08-25T12:34:56.789+08:00",
      utc_rfc3339: "2026-08-25T04:34:56.789Z",
      utc_offset: "+08:00",
      weekday: "Tuesday",
      unix_timestamp_ms: 1787632496789,
    }));
    const html = presenters.renderDetails(details);
    expect(html).toContain("无参数");
    expect(html).toContain("2026-08-25T12:34:56.789+08:00");
    expect(html).toContain("2026-08-25T04:34:56.789Z");
    expect(html).toContain("+08:00");
    expect(html).toContain("Tuesday");
    expect(html).toContain("1787632496789");
  });

  test("renders File.Read as line-numbered content instead of result JSON", () => {
    const input = { path: "src/app.js", start_line: 10, end_line: 11 };
    const summary = presenters.summarize("File.Read", input);
    expect(summary).toMatchObject({ title: "读取文件", summary: "src/app.js · 第 10–11 行" });
    const details = presenters.describe("File.Read", input, succeeded({
      path: "src/app.js", lines: { "10": "const a = 1;", "11": "const b = 2;" },
      editable_ranges: [{ start_line: 10, end_line: 11 }], start_line: 10, end_line: 11,
      total_lines: 30, eof: false, truncated: true, hash: "0123abcd", size: 300,
      encoding: "utf-8", encoding_confidence: 1, bom: false,
    }));
    const html = presenters.renderDetails(details);
    expect(html).toContain("文件内容");
    expect(html).toContain("const a = 1;");
    expect(html).toContain("已授权编辑范围");
  });

  test("renders Terminal updates as terminal text rather than patch JSON", () => {
    const output = succeeded({ session_id: "pty-10", sequence: 2, state: "running", exit_code: null, truncated: false }, [
      { kind: "terminal", value: { rows: [{ row: 2, runs: [{ col: 0, width: 5, text: "hello" }] }] } },
    ]);
    const details = presenters.describe("Terminal.Interact", {
      session_id: "pty-10", input: [{ type: "text", text: "echo hello" }, { type: "key", key: "enter" }],
    }, output);
    const html = presenters.renderDetails(details);
    const primary = html.slice(0, html.indexOf('<details class="tool-raw"'));
    expect(html).toContain("echo hello");
    expect(html).toContain("本次终端更新");
    expect(html).toContain("hello");
    expect(primary).not.toContain("&quot;runs&quot;");
    expect(html).toContain("&quot;runs&quot;");
  });

  test("distinguishes command completion, success and whole-terminal exit", () => {
    for (const [reason, label] of Object.entries({ shell_ready: "终端已就绪", command_completed: "命令已结束", output_idle: "输出暂时静止", max_wait: "已达到最长等待", follow_up: "等待因追问提前结束", session_ended: "终端已结束" })) {
      const html = presenters.renderDetails(presenters.describe("Terminal.Interact", {}, succeeded({
        state: "running", wait_reason: reason, exit_code: null,
        command_exit_code: reason === "command_completed" ? 7 : null,
        command_succeeded: reason === "command_completed" ? false : null,
      })));
      const primary = html.slice(0, html.indexOf('<details class="tool-raw"'));
      expect(primary).toContain(label);
      if (reason === "command_completed") {
        expect(primary).toContain("失败");
        expect(primary).toContain("命令退出码");
        expect(primary).toContain("7");
      } else expect(primary).not.toContain("命令结果");
    }
    const created = presenters.renderDetails(presenters.describe("Terminal.Create", {}, succeeded({ wait_reason: "shell_ready" })));
    expect(created).toContain("终端已就绪");
  });

  test("renders Desktop.Play operations, capture geometry, failure, and cleanup", () => {
    const input = { operations: [
      { kind: "key_down", key: "shift" },
      { kind: "delay", delay_ms: 250 },
      { kind: "capture", clip: { x: 100, y: 200, width: 640, height: 480 } },
    ] };
    expect(presenters.summarize("Desktop.Play", input)).toMatchObject({
      title: "操作桌面", summary: "3 个桌面操作 · 操作后截图",
    });
    const details = presenters.describe("Desktop.Play", input, succeeded({
      state: "failed", operation_count: 3, completed_operations: 3, failed_operation_index: null,
      captures: [{ operation_index: 2, path: ".me/tmp/desktop/capture-00ab12.png", width: 640, height: 480, full_width: 2560, full_height: 1440, clip: { x: 100, y: 200, width: 640, height: 480 } }],
      auto_released: ["key:shift"], cleanup_errors: [],
      error: { code: "desktop_input_failed", message: "release failed", retryable: false },
    }));
    const html = presenters.renderDetails(details);
    expect(html).toContain("执行顺序");
    expect(html).toContain(".me/tmp/desktop/capture-00ab12.png");
    expect(html).toContain("2560×1440");
    expect(html).toContain("(100, 200) 640×480");
    expect(html).toContain("key:shift");
    expect(html).toContain("desktop_input_failed");
  });

  test("renders browser snapshot tree, screenshot path, and browser events", () => {
    const details = presenters.describe("WebBrowser.Snapshot", { page_id: "p0000001", wait_ms: 1000, kind: "both" }, succeeded({
      page_id: "p0000001", snapshot_id: 2, url: "https://example.com", title: "Example", state: "complete",
      kind: "both", accessibility_tree: "- heading Example [ref=e1]", screen_path: ".me/example.png",
      browser_events: [{ kind: "console", level: "warning", message: "warning" }], dropped_browser_events: 0,
    }));
    const html = presenters.renderDetails(details);
    expect(html).toContain("Accessibility Tree");
    expect(html).toContain("heading Example");
    expect(html).toContain(".me/example.png");
    expect(html).toContain("浏览器事件");
  });

  test("shows a clear failure block and keeps raw data collapsed", () => {
    const output = {
      text: "",
      updates: [],
      result: { state: "Failed", exitCode: null, value: { code: "not_found", message: "missing", tip: "check path" }, rawDetail: "{\"code\":\"not_found\",\"message\":\"missing\",\"tip\":\"check path\"}" },
    };
    const html = presenters.renderDetails(presenters.describe("File.Read", { path: "missing.txt" }, output));
    expect(html).toContain("执行失败");
    expect(html).toContain("missing");
    expect(html).toContain("错误码：not_found");
    expect(html).toContain("<details class=\"tool-raw\"");
    expect(html).not.toMatch(/<details[^>]*\sopen(?:[=>\s])/);
  });

  test("uses a safe structured fallback for custom tools", () => {
    const summary = presenters.summarize("Custom.Deploy", { path: "dist", force: true });
    expect(summary).toMatchObject({ title: "Custom.Deploy", summary: "dist", known: false });
    const html = presenters.renderDetails(presenters.describe("Custom.Deploy", { path: "<unsafe>", force: true }, succeeded({ ok: true })));
    expect(html).toContain("Path");
    expect(html).toContain("&lt;unsafe&gt;");
    expect(html).not.toContain("<unsafe>");
  });

  test("presents every WorkMap action and structured detail in direct Chinese", () => {
    const titles = {
      "WorkMap.Read": "查看工作图",
      "WorkMap.ReadHistory": "查看工作图历史",
      "WorkMap.Start": "创建目标",
      "WorkMap.UpdatePlanState": "更新计划",
      "WorkMap.AddNote": "添加笔记",
      "WorkMap.ChangePlan": "修改计划",
      "WorkMap.AddPlan": "添加计划",
      "WorkMap.CloseObjective": "关闭目标",
      "WorkMap.AddMemory": "添加记忆",
      "WorkMap.InvalidateMemory": "更新记忆",
    };
    for (const [name, title] of Object.entries(titles)) {
      expect(presenters.summarize(name, {}).title).toBe(title);
    }

    const current = presenters.describe("WorkMap.Read", {}, succeeded({
      memory: { facts: [{}], agreements: [{}] },
      current: {
        objective: { id: "objective-1", title: "目标", state: "active" },
        plans: [{ plan: { id: "plan-1", order: 1, title: "计划", state: "active" } }],
      },
    }));
    expect(current.outputBlocks.map((block) => block.title)).toEqual(["记忆", "目标", "计划"]);
    expect(current.outputBlocks[0].entries.map((entry) => entry.label)).toEqual(["事实", "约定"]);

    const note = presenters.describe("WorkMap.AddNote", {
      plan_id: "plan-1", kind: "finding", content: "发现内容",
    }, succeeded({ records: [{ kind: "note", record: { id: "note-1", content: "发现内容" } }] }));
    expect(presenters.summarize("WorkMap.AddNote", { plan_id: "plan-1", kind: "finding", content: "发现内容" }).summary).toContain("发现");
    expect(note.inputBlocks[0].title).toBe("笔记");
    expect(note.inputBlocks[0].entries.map((entry) => entry.label)).toEqual(["计划", "类型"]);
    expect(note.outputBlocks[0].title).toBe("已添加笔记");
    expect(note.outputBlocks[0].rows[0].kind).toBe("笔记");

    const memory = presenters.describe("WorkMap.InvalidateMemory", {
      memory_id: "memory-1", reason: "已变化", replacement: { kind: "fact", content: "新内容" },
    }, succeeded({ records: [{ kind: "memory", record: { id: "memory-2", content: "新内容" } }] }));
    expect(presenters.summarize("WorkMap.InvalidateMemory", { memory_id: "memory-1", replacement: {} }).summary).toContain("替换");
    expect(memory.inputBlocks.map((block) => block.title)).toEqual(["原记忆", "替换内容"]);
    expect(memory.outputBlocks[0].title).toBe("记忆已更新");
    expect(memory.outputBlocks[0].rows[0].kind).toBe("记忆");
  });

  test("diff cards are conditional on successful supported tool results and preserve legacy output", () => {
    const diff = {path:"a.txt",kind:"text",change:"modified",added:1,removed:1,patch:"@@ -1 +1 @@\n-old\n+new\n"};
    for (const name of ["File.Create", "File.Edit", "File.EditBytes", "File.Append", "File.Replace", "File.Delete"]) {
      expect(presenters.fileDiff(name, succeeded({diff}))).toBe(diff);
      expect(presenters.fileDiff(name, succeeded({path:"a.txt"}))).toBeNull();
      expect(presenters.fileDiff(name, {result:{state:"Failed",value:{diff}}})).toBeNull();
    }
    expect(presenters.fileDiff("Terminal.Interact", succeeded({diff}))).toBeNull();
    expect(presenters.fileDiff("File.Edit", undefined)).toBeNull();
    expect(presenters.fileDiff("File.Edit", succeeded({diff:{...diff,added:-1}}))).toBeNull();
    expect(presenters.renderFileDiff(null)).toBe("");
  });

  test("Git style diffs render hunks, old/new line numbers, signs, missing newlines and escaped text", () => {
    const patch = "diff --git a/test b/test\n--- a/test\n+++ b/test\n@@ -10,2 +10,2 @@\n context\n-<old>\n+<script>bad()</script>\n\\ No newline at end of file\n@@ -30 +30 @@\n-+++literal\n++++literal\n";
    const html = presenters.renderFileDiff({path:'<file>.txt',kind:"text",change:"modified",added:2,removed:2,patch}, 42);
    expect(html).toContain('data-diff-revision="42"');
    expect(html).toContain('class="diff-hunk"');
    expect(html).toContain('class="diff-add"');
    expect(html).toContain('class="diff-remove"');
    expect(html).toContain('class="diff-number">10</td>');
    expect(html).toContain('class="diff-number">11</td>');
    expect(html).toContain('class="diff-number">30</td>');
    expect(html).toContain('&lt;script&gt;bad()&lt;/script&gt;');
    expect(html).not.toContain('<script>');
    expect(html).toContain('No newline at end of file');
    expect(html).toContain('+++literal');
    expect(html).toContain('&lt;file&gt;.txt');
  });

  test("large diff cards retain the final changed line and use bounded internal scrolling", () => {
    const patch = "@@ -0,0 +1,4000 @@\n" + Array.from({length:4000}, (_, i) => `+line ${i}\n`).join("");
    const html = presenters.renderFileDiff({path:"large.txt",kind:"text",change:"created",added:4000,removed:0,patch});
    expect(html).toContain('line 3999');
    expect(html.match(/class="diff-add"/g)).toHaveLength(4000);
    const css = readFileSync(join(import.meta.dir, "../src/webui/style.css"), "utf8");
    expect(css).toMatch(/\.tool-diff-scroll\s*\{[^}]*max-height:\s*260px;[^}]*overflow:\s*auto/);
    const app = readFileSync(join(import.meta.dir, "../src/webui/app.js"), "utf8");
    expect(app).toContain('${toolDiffHtml(tool)}');
    expect(app).toContain('updateToolDiff(node, tool);');
    expect(app).toContain('.tool-details, .tool-files, .tool-diff');
  });

  test("binary and empty file changes are explicitly represented", () => {
    const binary = presenters.renderFileDiff({path:"data.bin",kind:"binary",change:"deleted",added:null,removed:null,patch:"Binary files a/data.bin and /dev/null differ\n"});
    expect(binary).toContain('二进制文件');
    expect(binary).toContain('删除文件');
    expect(binary).not.toContain('diff-add"');
    for (const change of ["created", "deleted", "modified"]) {
      const html = presenters.renderFileDiff({path:"empty.txt",kind:"text",change,added:0,removed:0,patch:""});
      expect(html).toContain(({created:"已创建空文件",deleted:"已删除空文件",modified:"无内容变化"})[change]);
    }
  });

  test("updating the same immutable diff result does not rebuild the scrolled subtree", () => {
    const app = readFileSync(join(import.meta.dir, "../src/webui/app.js"), "utf8");
    const fn = app.slice(app.indexOf('function updateToolDiff('), app.indexOf('function renderToolCard('));
    const update = new Function('MeToolPresenters', 'toolPresentationOutput', 'document', `${fn}; return updateToolDiff;`)(
      presenters, (tool) => tool.output, {createElement(){ throw new Error('unchanged diff must retain its DOM'); }},
    );
    const existing = {dataset:{diffRevision:"42"},scrollTop:85,scrollLeft:30};
    const diff = {path:"a",kind:"text",change:"modified",added:1,removed:0,patch:"@@ -0,0 +1 @@\n+new\n"};
    update({querySelector:() => existing}, {name:"File.Edit",result:{finished:42},output:succeeded({diff})});
    expect(existing.scrollTop).toBe(85);
    expect(existing.scrollLeft).toBe(30);
  });
});
