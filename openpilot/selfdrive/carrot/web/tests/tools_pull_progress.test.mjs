import test from "node:test";
import assert from "node:assert/strict";
import { paintPull, pullView, pullMarkup } from "../src/features/tools/pull_progress.js";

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

test("an offline Pull shows the comma as not checked, never as current, updated or failed", () => {
  const skipped = { phase: "skipped", percent: 0 };
  for (const [lang, status] of [["ko", /오프라인/], ["en", /not checked/], ["zh", /离线/]]) {
    const view = pullView({ done: true, result: { ok: true, comma_offline: true }, comma_update: skipped,
      jetson_progress: { phase: "done" } }, lang);
    const [comma, jetson] = view.devices;
    assert.match(comma.status, status);
    assert.deepEqual([comma.phase, comma.state, comma.percent], ["skipped", "idle", null]);
    assert.equal(jetson.percent, 100);
    assert.equal(view.canRetry, false);
    assert.match(view.note, /COMMA4/);
    assert.doesNotMatch(view.note, /재부팅|reboot|重启/i);
  }
  // The Jetson step keeps its own warnings, reasons and retry.
  const running = phase => pullView({ comma_update: skipped, jetson_progress: { phase, percent: 40, start_mode: "driving" } });
  assert.match(running("verifying").note, /주행 중에는/);
  assert.match(pullView({ comma_update: skipped, jetson_progress: { phase: "transferring", percent: 70 } }).note, /P단과 전원/);
  const held = pullView({ done: true, comma_update: skipped, result: { ok: true, comma_offline: true, jetson_pending: true },
    jetson_progress: { phase: "deferred", percent: 55, start_mode: "driving", reason: "운행 중 시작" } });
  assert.equal(held.devices[1].state, "ready");
  assert.equal(held.canRetry, true);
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

// Records of the comma's jetson_progress for each approved scenario.
const USB_WAIT = "젯슨 / CCNC USB 대기 중";
const usbPending = { phase: "downloading", percent: 24, bytes: 312400000, total: 793400000,
  start_mode: "parked", notice: "usb_pending", reason: USB_WAIT };
const deferred = extra => ({ done: true, comma_update: { phase: "current" },
  jetson_progress: { phase: "deferred", percent: 55, bytes: 793400000, total: 793400000, notice: null, reason: null, ...extra },
  result: { ok: true, jetson_pending: true, jetson_update: "server message" } });
const languages = ["ko", "en", "zh"];

test("USB still booting at 1% downloads ahead with a sky card, in all languages", () => {
  const view = pullView({ comma_update: { phase: "current" }, jetson_progress: usbPending });
  assert.deepEqual(view.mode, { tone: "green", text: "P단 정차 시작" });
  assert.equal(view.title, "업데이트 진행 중");
  assert.equal(view.devices[1].status, "선다운로드 중 (USB 대기)");
  assert.equal(view.devices[1].amount, "312.4 / 793.4 MB");
  assert.equal(view.note, "P단 정차 상태에서 시작했습니다. 다운로드 중에도 P단을 유지해 주세요.");
  assert.equal(view.side.tone, "sky");
  assert.equal(view.side.kicker, "USB 준비 대기 · 선다운로드");
  assert.equal(view.side.title, "먼저 파일부터 받습니다");
  assert.equal(view.side.body, "젯슨 USB 연결이 아직 준비되지 않아 1%에서 멈추지 않고 다운로드·검증을 먼저 진행합니다.");
  assert.equal(view.side.label + view.side.reason, "현재 상태: " + USB_WAIT);
  assert.match(pullView({ jetson_progress: usbPending }, "en").side.reason, /Waiting for Jetson/);
  assert.match(pullView({ jetson_progress: usbPending }, "zh").side.reason, /正在等待/);
});

test("a parked start shows a green card through download and installation", () => {
  for (const [phase, percent] of [["checking", 1], ["downloading", 30], ["transferring", 72], ["verifying", 85], ["installing", 88]]) {
    const view = pullView({ comma_update: staged,
      jetson_progress: { phase, percent, start_mode: "parked", notice: null, reason: null } });
    assert.equal(view.mode.text, "P단 정차 시작");
    assert.deepEqual([view.side.tone, view.side.kicker, view.side.title], ["green", "P단 유지 확인됨", "설치까지 자동 진행"]);
    assert.match(view.side.hint, /기어 변경이나 전원 차단/);
    assert.match(view.note, percent < 55 ? /P단/ : /P단과 전원을 유지/);
  }
  // Park is only known from the start while the comma package is staged.
  assert.equal(pullView({ jetson_progress: { phase: "waiting", percent: 0, start_mode: "parked" } }).side.kicker, "P단 정차 시작 확인됨");
});

test("a driving start or lost Park never claims that installation follows", () => {
  const driving = pullView({ comma_update: staged,
    jetson_progress: { ...usbPending, start_mode: "driving", notice: null, reason: "P단 아님" } });
  assert.deepEqual(driving.mode, { tone: "amber", text: "운행 중(D/N/R) 시작" });
  assert.equal(driving.side.tone, "amber");
  assert.equal(driving.side.reason, "P단 아님");
  assert.match(driving.note, /주행 중에는 다운로드/);
  const lost = pullView({ comma_update: staged,
    jetson_progress: { ...usbPending, notice: "park_lost", reason: "|vEgo|>=0.01" } });
  assert.equal(lost.mode.tone, "green");
  assert.equal(lost.side.tone, "amber");
  assert.equal(lost.side.reason, "속도>0");
  assert.match(lost.note, /주행 중에는 다운로드/);
});

test("a 55% deferral is a finished download, not a failure", () => {
  const view = pullView(deferred({ start_mode: "driving", reason: "P단 아님" }));
  assert.equal(view.title, "다운로드 완료 · P단 대기");
  assert.deepEqual([view.devices[1].state, view.devices[1].percent, view.devices[1].status],
    ["ready", 55, "다운로드·검증 완료 (재다운로드 없음)"]);
  assert.equal(view.mode.text, "운행 중(D/N/R) 시작");
  assert.equal(view.note, "운행 중(D/N/R)에 시작해 안전을 위해 55%에서 설치를 보류했습니다.");
  assert.deepEqual([view.canRetry, view.retryLabel, view.button], [true, "P단 정차 후 이어하기", "닫기"]);
  assert.deepEqual(view.side, { tone: "amber", kicker: "실패 아님 · 수동 설치 대기", title: "793.4 MB 준비 완료",
    body: "파일 다운로드와 검증이 모두 끝났습니다. 다시 받지 않고 바로 USB 전송(55→100%)부터 이어갑니다.",
    label: "보류 사유: ", reason: "P단 아님", hint: "(시작: 운행 중 D/N/R)" });

  const lost = pullView(deferred({ start_mode: "parked", notice: "park_lost", reason: "주행 보조 활성" }));
  assert.equal(lost.side.reason + " " + lost.side.hint, "주행 보조 켜짐 (시작: P단 정차)");
  assert.match(lost.note, /도중에 정차 조건이 풀려/);

  const usb = pullView(deferred({ start_mode: "parked", notice: "usb_pending", reason: USB_WAIT }));
  assert.deepEqual([usb.title, usb.side.tone, usb.side.reason, usb.retryLabel, usb.devices[1].state],
    ["다운로드 완료 · USB 대기", "sky", USB_WAIT, "이어하기 / 재시도", "ready"]);

  const receiver = pullView(deferred({ start_mode: "parked", reason: "젯슨 수신기 업데이트 필요" }));
  assert.equal(receiver.title, "다운로드 완료 · 젯슨 수신기 업데이트 필요");
  assert.equal(receiver.retryLabel, "이어하기 / 재시도");
  assert.match(receiver.note, /수신기를 한 번 업데이트하거나, P단 정차 중 LS2 Nav v2 A0로/);
});

test("older jobs, early refusals and real failures keep their previous display", () => {
  const old = pullView(deferred({ notice: undefined, reason: undefined }));
  assert.equal(old.mode, null);
  assert.equal(old.note, "server message");
  assert.equal(old.devices[1].state, "ready");
  assert.equal(old.side.label + old.side.reason + old.side.hint, "");
  assert.equal(pullView({ comma_update: staged, jetson_progress: { phase: "downloading", percent: 24 } }).side, null);

  // JetlinkMode refuses before any download. The gear says nothing about it.
  const blocked = pullView(deferred({ percent: 1, total: undefined, start_mode: "driving", reason: "JetlinkMode!=0" }));
  assert.equal(blocked.mode, null);
  assert.deepEqual([blocked.title, blocked.devices[1].state, blocked.side.reason, blocked.note],
    ["확인이 필요합니다", "error", "JetlinkMode가 0이 아님", "server message"]);

  // HOLD was entered, so this is not a plain wait for Park.
  const held = pullView(deferred({ percent: 88, start_mode: "parked", notice: "park_lost", reason: "P단 아님" }));
  assert.equal(held.devices[1].state, "error");
  assert.equal(held.title, "확인이 필요합니다");
  assert.equal(held.side.reason, "P단 아님");
  for (const phase of ["failed", "unknown"]) {
    const failed = pullView(deferred({ phase, start_mode: "parked", notice: "usb_pending", reason: USB_WAIT }));
    assert.deepEqual([failed.devices[1].state, failed.side, failed.title], ["error", null, "확인이 필요합니다"]);
  }
  assert.equal(pullView({ jetson_progress: usbPending, disconnected: true }).side, null);
  assert.equal(pullView({ jetson_progress: { phase: "unpaired", start_mode: "parked" } }).side, null);
});

test("an unknown start or an unpaired Jetson shows no start badge", () => {
  for (const reason of ["carState 없음/무효", "carState 지연(>=500ms)", "selfdriveState 없음/무효",
    "selfdriveState 지연(>=500ms)", "park-lock"]) {
    const running = pullView({ comma_update: staged,
      jetson_progress: { ...usbPending, start_mode: "unknown", notice: null, reason } });
    assert.equal(running.mode, null);
    assert.deepEqual([running.side.tone, running.side.title], ["amber", "설치는 P단에서 따로 진행합니다"]);
    const held = pullView(deferred({ start_mode: "unknown", reason }));
    assert.equal(held.mode, null);
    assert.deepEqual([held.title, held.side.hint, held.note], ["다운로드 완료 · P단 대기", "", "server message"]);
    assert.doesNotMatch(JSON.stringify([running, held]), /운행 중|D\/N\/R/);
  }
  // Parked by the end, but the start was never confirmed.
  const late = pullView(deferred({ start_mode: "unknown", reason: "운행 중 시작" }));
  assert.equal(late.side.reason, "시작할 때 정차 상태를 확인하지 못해 P단에서 재실행 필요");
  assert.doesNotMatch(JSON.stringify(late), /운행 중/);
  for (const start_mode of ["parked", "driving", "unknown", undefined]) {
    const view = pullView({ comma_update: staged, jetson_progress: { phase: "unpaired", start_mode } });
    assert.deepEqual([view.mode, view.side], [null, null]);
  }
});

test("an offroad start installs without a Park signal and is never called Park or driving", () => {
  const progress = { ...usbPending, start_mode: "offroad", notice: null, reason: null };
  for (const [phase, percent, note] of [["checking", 1, /시동을 켜지 말고/], ["downloading", 30, /다운로드 중에도 전원/],
    ["transferring", 72, /시동을 켜지 말고/], ["installing", 88, /시동을 켜지 말고/]]) {
    const view = pullView({ comma_update: staged, jetson_progress: { ...progress, phase, percent } });
    assert.deepEqual(view.mode, { tone: "green", text: "시동 꺼짐·차량 분리 시작" });
    assert.deepEqual([view.side.tone, view.side.kicker], ["green", "시동 꺼짐·차량 분리 확인됨"]);
    assert.match(view.note, note);
    assert.doesNotMatch(JSON.stringify(view), /운행 중|D\/N\/R|P단 정차|P단을 유지|P단과 전원/);
  }
  const usb = pullView({ comma_update: staged, jetson_progress: { ...progress, notice: "usb_pending", reason: USB_WAIT } });
  assert.equal(usb.side.tone, "sky");
  assert.match(usb.side.hint, /시동이 꺼져 있으면/);
  const lost = pullView(deferred({ start_mode: "offroad", notice: "park_lost", reason: "carState 없음/무효" }));
  assert.equal(lost.side.hint, "(시작: 시동 꺼짐·차량 분리)");
  assert.match(lost.note, /도중에 상태가 바뀌어 55%/);
  assert.equal(lost.canRetry, true);
  // Nothing inherited from Object may pass as a start.
  for (const start_mode of ["constructor", "toString", "__proto__", 1, {}]) {
    assert.equal(pullView({ comma_update: staged, jetson_progress: { ...progress, start_mode } }).mode, null);
  }
});

test("JetlinkMode changed during the download asks for JetlinkMode 0, not for Park", () => {
  const MODE = "JetlinkMode!=0";
  const running = pullView({ comma_update: staged, jetson_progress: { ...usbPending, notice: null, reason: MODE } });
  assert.deepEqual([running.side.tone, running.side.title, running.side.reason],
    ["amber", "JetlinkMode를 0으로 바꿔 주세요", "JetlinkMode가 0이 아님"]);
  // Not downloading yet: this Pull is about to be refused, so nothing is promised.
  assert.equal(pullView({ jetson_progress: { phase: "waiting", percent: 0, start_mode: "unknown", reason: MODE } }).side, null);
  for (const start_mode of ["parked", "driving", "unknown"]) for (const notice of [null, "park_lost", "usb_pending"]) {
    const view = pullView(deferred({ start_mode, notice, reason: MODE }));
    assert.equal(view.title, "다운로드 완료 · JetlinkMode 0 필요");
    assert.match(view.note, /^JetlinkMode가 0이 아니어서 55%에서/);
    assert.deepEqual([view.canRetry, view.retryLabel, view.devices[1].state], [true, "이어하기 / 재시도", "ready"]);
    assert.deepEqual([view.side.kicker, view.side.reason], ["실패 아님 · JetlinkMode 0 대기", "JetlinkMode가 0이 아님"]);
    assert.doesNotMatch(JSON.stringify(view), /P단 대기|P단 정차 후 이어하기/);
  }
});

test("every scenario is complete in Korean, English and Chinese", () => {
  const raw = ["P단 아님", "standstill=false", "|vEgo|>=0.01", "주행 보조 활성", "JetlinkMode!=0", "carState 없음/무효",
    "carState 지연(>=500ms)", "selfdriveState 없음/무효", "selfdriveState 지연(>=500ms)", "park-lock", USB_WAIT,
    "젯슨 수신기 업데이트 필요", "운행 중 시작", "정차 조건 일시 해제"];
  const jobs = raw.flatMap(reason => ["parked", "offroad", "driving", "unknown"].flatMap(start_mode => [null, "usb_pending", "park_lost"].flatMap(notice => [
    { comma_update: staged, jetson_progress: { ...usbPending, start_mode, notice, reason } },
    deferred({ start_mode, notice, reason }), deferred({ percent: 1, start_mode, notice, reason }),
  ])));
  for (const job of jobs) {
    const views = languages.map(lang => pullView(job, lang));
    for (const [i, view] of views.entries()) {
      const text = [view.title, view.mode?.text, view.retryLabel, ...Object.values(view.side), view.devices[1].status].join("|");
      assert.doesNotMatch(text, /undefined|null/);
      if (i) assert.doesNotMatch(text, /[가-힣]/, text);
    }
    assert.equal(new Set(views.map(view => view.side.title)).size, 3);
    assert.equal(new Set(views.map(view => view.side.tone)).size, 1);
  }
});

test("the reason is assigned as text and repeated polls do not rewrite it", () => {
  const nodes = new Map(), writes = [];
  const node = name => {
    let text = "";
    return { dataset: {}, firstElementChild: { style: {} }, setAttribute() {}, removeAttribute() {},
      get textContent() { return text; }, set textContent(value) { text = value; writes.push(name); },
      set innerHTML(_) { assert.fail(`markup assigned to ${name}`); },
      querySelector(selector) {
        const key = name + " " + selector;
        if (!nodes.has(key)) nodes.set(key, node(key));
        return nodes.get(key);
      } };
  };
  const dialog = node("dialog");
  const evil = "<img src=x onerror=alert(1)>";
  for (const reason of [evil, "constructor", "__proto__"]) {
    const job = deferred({ start_mode: evil, notice: evil, reason });
    for (const lang of languages) paintPull(dialog, pullView(job, lang));
    assert.equal(nodes.get("dialog .pull-side-reason").textContent, reason);
  }
  assert.equal(nodes.get("dialog .pull-mode").hidden, true);
  assert.equal(pullView(deferred({ reason: { toString: () => evil } })).side.reason, "");
  assert.equal(pullView(deferred({ reason: "x".repeat(500) })).side.reason.length, 120);
  assert.doesNotMatch(pullMarkup(), /onerror/);

  const view = pullView({ comma_update: staged, jetson_progress: usbPending });
  paintPull(dialog, view);
  assert.equal(dialog.dataset.side, "true");
  assert.equal(nodes.get("dialog .pull-side").dataset.tone, "sky");
  writes.length = 0;
  paintPull(dialog, view);
  assert.deepEqual(writes.filter(name => /pull-side|pull-mode|h2/.test(name)), []);
  paintPull(dialog, pullView({ jetson_progress: { phase: "done" }, done: true, result: { ok: true } }));
  assert.equal(nodes.get("dialog .pull-side").hidden, true);
  assert.equal(dialog.dataset.side, "false");
});

test("the notice card sits beside the main card from 740px and below it on phones", async () => {
  const { readFileSync } = await import("node:fs");
  const css = readFileSync(new URL("../src/features/tools/styles/pull_progress.css", import.meta.url), "utf8");
  const wide = css.slice(css.indexOf("@media (min-width: 740px)"));
  assert.match(wide, /\[data-side="true"\] \.pull-layout \{ grid-template-columns:/);
  assert.doesNotMatch(css.slice(0, css.indexOf("@media (min-width: 740px)")), /grid-template-columns/);
  const markup = pullMarkup();
  assert.ok(markup.indexOf('class="pull-card"') < markup.indexOf('class="pull-side"'));
  assert.match(markup, /class="pull-side" aria-live="polite" hidden/);
});
