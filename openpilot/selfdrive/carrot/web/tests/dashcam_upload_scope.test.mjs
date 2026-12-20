import assert from "node:assert/strict";
import { readFile } from "node:fs/promises";
import test from "node:test";
import vm from "node:vm";
import { dashcamUploadStats } from "../src/features/logs/upload_summary.js";

const source = await readFile(new URL("../src/features/logs/dashcam.js", import.meta.url), "utf8");
const uploadFunction = source.slice(source.indexOf("async function uploadDashcamSegments("), source.indexOf("async function uploadRecentDashcamSegments("));
const resultFunctions = source.slice(source.indexOf("function dashcamUploadResultMessage("), source.indexOf("function makeDashcamUploadCanceledError("));
const resumeFunction = source.slice(source.indexOf("async function resumeDashcamUploadJobIfNeeded("), source.indexOf("async function uploadDashcamSegments("));

async function runUpload(scope, confirm = true, extra = [], receiver = "https://lunabox.myqnapcloud.com:18443") {
  const requests = [];
  const summaries = [];
  const dialogs = [];
  const context = vm.createContext({
    dashcamUploadActiveJobId: null,
    getRememberedDashcamUploadJob: () => null,
    getUIText: (_key, fallback) => fallback,
    showAppToast: (message) => { throw new Error(message); },
    openAppDialog: async (options) => {
      assert.equal(options.choices[0].value, "default");
      assert.equal(options.choices[0].current, true);
      return scope;
    },
    escapeHtml: value => value,
    appConfirm: async (_, dialog) => { dialogs.push(dialog); return confirm; },
    dashcamUploadConfirmHtml: (stats) => { summaries.push(stats); return "summary"; },
    dashcamUploadStats,
    postJson: async (url, body) => {
      requests.push({ url, ...body });
      if (url.endsWith("summary")) return { receiver, summaries: [{
        segment: "route--0",
        files: [
          { name: "qcamera.ts", size: 10 }, { name: "rlog.zst", size: 20 },
          ...extra,
          ...(body.includeAllFiles ? [{ name: "ecamera.hevc", size: 100 }, { name: "fcamera.hevc", size: 200 }] : []),
        ],
      }] };
      return { job_id: "job" };
    },
    rememberDashcamUploadJob() {},
    clearRememberedDashcamUploadJob() {},
    pollDashcamUploadJob: async () => ({ ok: true, uploaded: 1, total: 1, results: [] }),
    isDashcamUploadCanceledError: () => false,
  });
  vm.runInContext(uploadFunction, context);
  await context.uploadDashcamSegments(["route--0"], {
    showProgress: false, showResult: false, showSuccessToast: false,
  });
  return { requests, summaries, dialogs };
}

for (const scope of ["default", "all"]) {
  test(`upload ${scope} uses the same scope for confirmation and transfer`, async () => {
    const { requests, summaries, dialogs } = await runUpload(scope);
    assert.equal(dialogs[0].confirmLabel, "Send");
    assert.equal(requests.length, 2);
    assert.equal(requests[0].includeAllFiles, scope === "all");
    assert.equal(requests[1].includeAllFiles, scope === "all");
    assert.equal(summaries[0].files, scope === "all" ? 4 : 2);
    assert.equal(summaries[0].bytes, scope === "all" ? 330 : 30);
  });
}

test("canceling file selection sends no request", async () => {
  assert.equal((await runUpload(null)).requests.length, 0);
});

test("canceling size confirmation never starts an upload", async () => {
  const { requests } = await runUpload("all", false);
  assert.equal(requests.length, 1);
  assert.equal(requests[0].url, "/api/dashcam/upload/summary");
});

test("Pin confirms HD, wide, low resolution and log before using the dedicated route", async () => {
  const files = [{ name: "fcamera.hevc", size: 200 }, { name: "ecamera.hevc", size: 100 }];
  const { requests, dialogs, summaries } = await runUpload("pin", true, files);
  assert.deepEqual(requests.map(r => r.url), ["/api/dashcam/upload/pin-summary", "/api/dashcam/upload/pin-start"]);
  assert.ok(requests.every(r => !("includeAllFiles" in r)));
  assert.equal(summaries[0].bytes, 330);
  assert.equal(dialogs[0].confirmLabel, "Send originals");
  assert.match(dialogs[0].messageHtml, /lunabox.myqnapcloud.com:18443/);
  assert.match(dialogs[0].messageHtml, /ecamera × 1/);
  assert.match(dialogs[0].messageHtml, /qcamera × 1/);
  assert.match(dialogs[0].messageHtml, /vehicle name, model year and device identifier/);
  assert.match(dialogs[0].messageHtml, /Cabin camera files are excluded/);
  const canceled = await runUpload("pin", false, files.slice(0, 1));
  assert.equal(canceled.requests.length, 1);
  assert.match(canceled.dialogs[0].messageHtml, /ecamera × 0/);
});

test("Pin refuses missing HD and unexpected cabin files", async () => {
  await assert.rejects(runUpload("pin"), /Check the road video/);
  await assert.rejects(runUpload("pin", true, [
    { name: "fcamera.hevc", size: 2 }, { name: "dcamera.hevc", size: 5 },
  ]), /Check the road video/);
});

test("original upload refuses a different receiver", async () => {
  await assert.rejects(runUpload("pin", true, [{ name: "fcamera.hevc", size: 2 }], "https://example.com"), /unavailable/);
});

test("failed completion stays visible after sending and after returning to the page", async () => {
  const result = {
    ok: false, webComplete: { ok: false }, uploaded: 1, total: 1,
    results: [{ ok: true, segment: "route--0", files: [] }],
    shareText: "Completion unconfirmed\nroute--0 OK",
  };
  for (const mode of ["new", "running", "done"]) {
    const dialogs = [];
    const toasts = [];
    const context = vm.createContext({
      dashcamUploadActiveJobId: null,
      dashcamUploadResumePromise: null,
      DASHCAM_UPLOAD_RESULT_VISIBLE_LIMIT: 5,
      getRememberedDashcamUploadJob: () => mode === "new" ? null : "job",
      rememberDashcamUploadJob() {},
      clearRememberedDashcamUploadJob() {},
      getUIText: (_key, fallback) => fallback,
      escapeHtml: String,
      dashcamUploadStats,
      dashcamUploadSummaryLabel: () => "3 files",
      dashcamUploadConfirmHtml: () => "summary",
      openAppDialog: async (options) => options.choices ? "pin" : dialogs.push(options),
      appConfirm: async () => true,
      showAppToast: (message, options) => toasts.push({ message, tone: options.tone }),
      openDashcamUploadProgress: () => ({ update() {}, setSummary() {}, settle() {}, close() {} }),
      getJson: async () => ({ done: mode === "done", step_total: 1, result }),
      postJson: async (url) => url.endsWith("summary") ? {
        receiver: "https://lunabox.myqnapcloud.com:18443",
        summaries: [{ segment: "route--0", files: ["fcamera.hevc", "qcamera.ts", "rlog"].map(name => ({ name, size: 1 })) }],
      } : { job_id: "job" },
      pollDashcamUploadJob: async () => result,
      isDashcamUploadCanceledError: () => false,
    });
    vm.runInContext(resultFunctions + resumeFunction + uploadFunction, context);
    if (mode === "new") await context.uploadDashcamSegments(["route--0"]);
    else await context.resumeDashcamUploadJobIfNeeded();
    assert.equal(dialogs.length, 1);
    assert.match(dialogs[0].messageHtml, /did not confirm completion/);
    assert.match(dialogs[0].messageHtml, /Files sent/);
    assert.doesNotMatch(dialogs[0].messageHtml, /Upload complete/);
    assert.equal(dialogs[0].copyText, result.shareText);
    assert.equal(toasts.length, mode === "done" ? 0 : 1);
    if (toasts.length) {
      assert.equal(toasts[0].tone, "error");
      assert.match(toasts[0].message, /did not confirm completion/);
    }
  }
});
