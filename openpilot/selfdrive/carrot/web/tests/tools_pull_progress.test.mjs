import test from "node:test";
import assert from "node:assert/strict";
import { pullView, pullMarkup } from "../src/features/tools/pull_progress.js";

const staged = { phase: "staged", percent: 100 };
test("manual Pull begins with two independent progress bars", () => {
  assert.equal(pullMarkup().match(/role="progressbar"/g).length, 2);
  assert.deepEqual(pullView({}).devices.map(d => d.phase), ["checking", "waiting"]);
  for (const lang of ["ko","en","zh"]) assert.deepEqual(pullView({}, lang).devices.map(d => d.name), ["COMMA4", "JetSON"]);
});
test("staging is distinct from activation and byte counts are per device", () => {
  const view = pullView({ comma_update: staged, jetson_progress: {
    phase: "transferring", percent: 70, bytes: 108650000, total: 217300000 } });
  assert.match(view.devices[0].status, /재부팅 후 적용/);
  assert.equal(view.devices[1].amount, "108.7 / 217.3 MB");
  assert.equal(view.devices[1].percent, 70);
  assert.equal(view.button, "최소화");
});
test("only confirmed successful phases reach 100", () => {
  for (const phase of ["downloading", "verifying", "installing", "reconnecting", "deferred", "failed"]) {
    assert.equal(pullView({ jetson_progress: { phase, percent: 100 } }).devices[1].percent, 99);
  }
  for (const phase of ["done", "current"]) {
    const v = pullView({done:true, result:{ok:true}, comma_update:staged, jetson_progress:{phase}});
    assert.equal(v.devices[1].percent, 100);
    assert.equal(v.button, "닫기");
  }
});
test("unpaired, disconnected and deferred are not success", () => {
  assert.equal(pullView({jetson_progress:{phase:"unpaired"}}).devices[1].percent, null);
  assert.match(pullView({disconnected:true}).note, /연결/);
  const v = pullView({done:true, result:{ok:true,jetson_pending:true,jetson_update:"Check Park"},comma_update:staged});
  assert.equal(v.devices[1].state, "error");
  assert.equal(v.note, "Check Park");
  assert.equal(pullView({}, "en").title, "Updating devices");
  assert.equal(pullView({}, "zh").devices[1].status, "等待中");
});

test("no reboot advice for current versions, no success for interrupted reconnect", () => {
  const current = { done: true, result: { ok: true }, comma_update: { phase: "current" } };
  assert.equal(pullView({ ...current, jetson_progress: { phase: "done" } }).note, "");
  const interrupted = pullView({ ...current, jetson_progress: { phase: "unknown", percent: 95 } });
  assert.equal(interrupted.devices[1].percent, 95);
  assert.equal(interrupted.devices[1].status, "상태 확인 필요");
  assert.equal(interrupted.title, "확인이 필요합니다");
  assert.equal(interrupted.canRetry, false);
});

test("resume/retry button appears only for deferred or failed states and downloading text relaxes Park notice", () => {
  assert.match(pullMarkup(), /class="pull-retry"/);
  assert.equal(
    pullView({ done: true, comma_update: staged, jetson_progress: { phase: "deferred", percent: 50 },
      result: { ok: true, jetson_pending: true, jetson_update: "deferred" } }).canRetry,
    true,
  );
  assert.equal(
    pullView({ done: true, comma_update: { phase: "failed", percent: 40 }, jetson_progress: { phase: "waiting" },
      result: { ok: false } }).canRetry,
    true,
  );
  assert.equal(
    pullView({ done: true, disconnected: true, comma_update: { phase: "failed", percent: 40 } }).canRetry,
    false,
  );
  assert.equal(
    pullView({ done: true, comma_update: staged, jetson_progress: { phase: "done" }, result: { ok: true } }).canRetry,
    false,
  );
  assert.match(
    pullView({ comma_update: { phase: "downloading", percent: 20 }, jetson_progress: { phase: "waiting" } }).note,
    /다운로드/,
  );
  assert.match(
    pullView({ comma_update: staged, jetson_progress: { phase: "transferring", percent: 70 } }).note,
    /P단/,
  );
});

test("post-transfer verification always requires Park", () => {
  for (const percent of [55, 85, 99]) {
    assert.match(pullView({ comma_update: staged, jetson_progress: { phase: "verifying", percent } }).note, /P단과 전원/);
  }
  for (const phase of ["downloading", "verifying"]) {
    assert.match(pullView({ comma_update: staged, jetson_progress: { phase, percent: 42 } }).note, /다운로드/);
  }
  assert.equal(pullView({ comma_update: staged, jetson_progress: { phase: "deferred" } }).canRetry, false);
});

test("manual polling updates the dialog before reboot handling and preserves pending status", async () => {
  const { readFileSync } = await import("node:fs");
  const { runInNewContext } = await import("node:vm");
  const source = readFileSync(new URL("../src/features/tools/runtime.js", import.meta.url), "utf8");
  const run = source.slice(source.indexOf("async function runToolNow"), source.indexOf("function didGitPullUpdate"));
  const noop = () => {};
  const frames = [], bars = [];
  const snapshots = [
    { comma_update: staged, jetson_progress: { phase: "installing", percent: 88 } },
    { done: true, comma_update: staged, jetson_progress: { phase: "unknown", percent: 95 },
      result: { ok: true, jetson_pending: true } },
  ];
  const execute = runInNewContext(run + "\nrunToolNow", {
    LANG: "ko", activeToolRunToken: 0, getActionLabel: () => ({}), getToolCommandPreview: noop,
    toolsMetaSet: noop, toolsProgressSet: value => bars.push(value), upsertToolNotificationJob: noop,
    pulseToolsLogPanel: noop, renderToolsOut: noop, updateToolsRunningState: noop, waitMs: noop,
    postJson: async () => ({ job_id: "a" }), getJson: async () => snapshots.shift(),
    showPull: (job, lang, open) => frames.push([pullView(job, lang).devices[1].phase, !!open]),
    waitForPullDismissal: async () => frames.push("dismiss"), refreshToolsNotificationJobs: async () => {},
    window: { setTimeout: noop },
  });
  const result = await execute("git_pull", { jetson_update: true });
  assert.deepEqual(frames, [["waiting", true], ["installing", false], ["unknown", false], "dismiss"]);
  assert.equal(result.jetson_pending, true);
  assert.equal(bars.includes(100), false);
});

test("retry click is delivered once before closing the result dialog", async () => {
  const { setPullRetryHandler, showPull, waitForPullDismissal } = await import("../src/features/tools/pull_progress.js?dialog");
  const calls = [];
  const nodes = new Map();
  const node = () => ({
    dataset: {}, firstElementChild: { style: {} },
    setAttribute() {}, removeAttribute() {}, after() {},
    querySelector(selector) {
      if (!nodes.has(selector)) nodes.set(selector, node());
      return nodes.get(selector);
    },
    showModal() { this.open = true; },
    addEventListener(_, fn) { this.dismiss = fn; },
    close() { calls.push("close"); this.open = false; this.onclose(); this.dismiss(); },
  });
  const original = globalThis.document;
  globalThis.document = { createElement: node, body: { append() {} }, getElementById: node };
  try {
    setPullRetryHandler(() => calls.push("retry"));
    showPull({ done: true, comma_update: staged, jetson_progress: { phase: "deferred" },
      result: { ok: true, jetson_pending: true } }, "ko", true);
    const dismissed = waitForPullDismissal();
    const retry = nodes.get(".pull-retry");
    assert.equal(retry.hidden, false);
    retry.onclick();
    retry.onclick();
    await dismissed;
    assert.deepEqual(calls, ["retry", "close"]);
  } finally {
    globalThis.document = original;
  }
});
