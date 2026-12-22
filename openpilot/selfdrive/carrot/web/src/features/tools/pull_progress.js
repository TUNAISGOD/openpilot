// A manual Git Pull stages the comma package. Activation happens on reboot.
const labels = {
  running: ["업데이트 진행 중", "Updating devices", "正在更新设备"],
  finished: ["업데이트 결과", "Update results", "更新结果"],
  attention: ["확인이 필요합니다", "Check update status", "请检查更新状态"],
  comma: ["COMMA4", "COMMA4", "COMMA4"], jetson: ["JetSON", "JetSON", "JetSON"],
  checking: ["버전 확인 중", "Checking version", "正在检查版本"],
  waiting: ["대기 중", "Waiting", "等待中"],
  downloading: ["다운로드 중", "Downloading", "正在下载"],
  verifying: ["파일 검증 중", "Verifying files", "正在验证文件"],
  transferring: ["USB 전송 중", "Transferring via USB", "正在通过 USB 传输"],
  installing: ["설치 중", "Installing", "正在安装"],
  reconnecting: ["재연결 확인 중", "Checking connection", "正在确认重新连接"],
  staged: ["준비 완료 · 재부팅 후 적용", "Ready · reboot to apply", "准备就绪 · 重启后生效"],
  current: ["최신 버전", "Up to date", "已是最新版本"],
  done: ["설치 및 연결 완료", "Installed and connected", "安装并连接成功"],
  deferred: ["설치 보류", "Installation deferred", "安装已推迟"],
  failed: ["업데이트 실패", "Update failed", "更新失败"],
  unpaired: ["연동되지 않음", "Not paired", "未配对"],
  unknown: ["상태 확인 필요", "Status unavailable", "状态未知"],
  safety: ["P단과 전원을 유지해 주세요.", "Keep the vehicle in Park and power on.", "请保持 P 挡和供电。"],
  downloadingSafety: ["주행 중에는 다운로드와 파일 검증만 진행합니다. 설치하려면 P단에 정차하세요.", "Only files are downloaded and verified while driving. Park before installing.", "下载期间仅保存文件，安装需在 P 挡进行。"],
  retry: ["이어하기 / 재시도", "Resume / Retry", "继续 / 重试"],
  hide: ["최소화", "Minimize", "最小化"], close: ["닫기", "Close", "关闭"],
  resume: ["업데이트 현황 보기", "View update progress", "查看更新进度"],
  offline: ["연결이 끊겼습니다. 도구에서 업데이트 상태를 다시 확인하세요.", "Connection lost. Check the update in Tools.", "连接中断，请在工具中检查更新状态。"],
  details: ["도구의 상세 로그에서 원인을 확인하세요.", "See the Tools log for details.", "请查看工具日志。"],
  parked: ["주차 상태에서 재부팅하면 COMMA4에 적용됩니다.", "Reboot while parked to apply the COMMA4 update.", "停车后重启以应用更新。"],
};
const completed = new Set(["current", "staged", "done"]);
const issues = new Set(["deferred", "failed", "unknown"]);
const stages = new Set(["checking", "waiting", "downloading", "verifying", "transferring", "installing", "reconnecting", "unpaired", ...completed, ...issues]);

export function pullView(job, lang = "ko") {
  const index = lang === "ko" ? 0 : lang === "zh" ? 2 : 1;
  const t = key => labels[key][index];
  const finished = Boolean(job.done || job.disconnected);
  function device(key, data, fallback) {
    let phase = stages.has(data?.phase) ? data.phase : fallback;
    if (finished && !completed.has(phase) && phase !== "unpaired" && !issues.has(phase)) phase = "unknown";
    const state = completed.has(phase) ? "complete" : issues.has(phase) ? "error" :
      ["waiting", "unpaired"].includes(phase) ? "idle" : "active";
    const percent = phase === "unpaired" ? null : state === "complete" ? 100 :
      Number.isFinite(data?.percent) ? Math.min(99, Math.max(0, Math.floor(data.percent))) :
      issues.has(phase) ? null : 0;
    const { bytes, total } = data || {};
    const amount = ["transferring", "downloading"].includes(phase) && Number.isFinite(bytes) &&
      Number.isFinite(total) && total > 0 && bytes >= 0 && bytes <= total ?
      `${(bytes / 1e6).toFixed(1)} / ${(total / 1e6).toFixed(1)} MB` : "";
    return { key, name: t(key), phase, state, percent, amount, status: t(phase) };
  }
  const result = job.result || job;
  const comma = device("comma", job.comma_update, job.done && !result.ok ? "failed" : "checking");
  const jetson = device("jetson", job.jetson_progress, result.jetson_pending ? "deferred" : "waiting");
  const issue = [comma, jetson].some(d => d.state === "error") || result.jetson_pending || (job.done && !result.ok);
  const canRetry = Boolean(finished && issue && !job.disconnected &&
    [comma.phase, jetson.phase].some(p => p === "deferred" || p === "failed"));
  // Jetson verification also runs after USB transfer, when Park is mandatory.
  const onlyDownloading =
    (["downloading", "verifying"].includes(comma.phase) && ["waiting", "unpaired"].includes(jetson.phase)) ||
    (["staged", "current"].includes(comma.phase) &&
      (jetson.phase === "downloading" || (jetson.phase === "verifying" && jetson.percent < 55)));
  const note = job.disconnected ? t("offline") : !finished ? t(onlyDownloading ? "downloadingSafety" : "safety") : issue ?
    (result.jetson_pending && result.jetson_update || t("details")) : comma.phase === "staged" ? t("parked") : "";
  return { devices: [comma, jetson], title: t(!finished ? "running" : issue ? "attention" : "finished"),
    note, button: t(finished ? "close" : "hide"), retryLabel: t("retry"), canRetry, resume: t("resume"), finished };
}

const icons = {
  comma: '<rect x="2" y="5" width="20" height="14" rx="4"/><path d="M8 15l2-6m6 6-2-6M12 14v1"/>',
  jetson: '<rect x="5" y="5" width="14" height="14" rx="3"/><rect x="9" y="9" width="6" height="6" rx="1"/><path d="M9 2v3m6-3v3M9 19v3m6-3v3M2 9h3m-3 6h3m14-6h3m-3 6h3"/>',
  branch: '<circle cx="6" cy="5" r="2.5"/><circle cx="18" cy="6" r="2.5"/><circle cx="6" cy="19" r="2.5"/><path d="M6 8v8m0-1c0-5 12 1 12-6"/>',
  info: '<circle cx="12" cy="12" r="9"/><path d="M12 11v5m0-9v.4"/>',
  check: '<path d="m5 12 4 4 10-10"/>',
};
const icon = key => `<svg aria-hidden="true" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round">${icons[key]}</svg>`;

// Static markup only. All job strings are assigned with textContent.
export function pullMarkup() {
  return `<div class="pull-head"><div class="pull-kicker">${icon("branch")} Git Pull</div>
    <h2 id="pull-title" aria-live="polite"></h2></div>
    ${["comma","jetson"].map(key => `<section data-device="${key}">
      <div class="pull-line"><span class="pull-icon">${icon(key)}</span><strong></strong><b></b></div>
      <div class="pull-track" role="progressbar" aria-valuemin="0" aria-valuemax="100"><div></div></div>
      <div class="pull-detail">${icon("check")}<span></span><small></small></div>
    </section>`).join("")}
    <div class="pull-note">${icon("info")}<span></span></div>
    <div class="pull-actions">
      <button type="button" class="pull-retry" hidden></button>
      <button type="button" class="pull-close"></button>
    </div>`;
}

export function paintPull(dialog, view) {
  const title = dialog.querySelector("h2");
  if (title.textContent !== view.title) title.textContent = view.title;
  for (const d of view.devices) {
    const row = dialog.querySelector(`[data-device="${d.key}"]`);
    row.dataset.state = d.state;
    row.querySelector("strong").textContent = d.name;
    row.querySelector("b").textContent = d.percent == null ? "—" : d.percent + "%";
    row.querySelector(".pull-detail span").textContent = d.status;
    row.querySelector("small").textContent = d.amount;
    const track = row.querySelector(".pull-track");
    track.setAttribute("aria-label", d.name + " · " + d.status);
    if (d.percent == null) track.removeAttribute("aria-valuenow");
    else track.setAttribute("aria-valuenow", d.percent);
    track.firstElementChild.style.width = (d.percent || 0) + "%";
  }
  dialog.querySelector(".pull-note").hidden = !view.note;
  dialog.querySelector(".pull-note span").textContent = view.note;
  const retry = dialog.querySelector(".pull-retry");
  if (retry) {
    retry.hidden = !view.canRetry;
    retry.textContent = view.retryLabel;
  }
  dialog.querySelector(".pull-close").textContent = view.button;
}

let dialog, reopen, last, retryHandler;
export function setPullRetryHandler(handler) {
  retryHandler = typeof handler === "function" ? handler : null;
}
export function showPull(job, lang, open = false) {
  const view = pullView(job, lang);
  if (!dialog) {
    dialog = document.createElement("dialog");
    dialog.className = "pull-sheet";
    dialog.setAttribute("aria-labelledby", "pull-title");
    dialog.innerHTML = pullMarkup();
    document.body.append(dialog);
    reopen = document.createElement("button");
    reopen.type = "button";
    reopen.className = "pull-reopen";
    reopen.hidden = true;
    document.getElementById("toolsProgress").after(reopen);
    dialog.querySelector(".pull-close").onclick = () => dialog.close();
    dialog.querySelector(".pull-retry").onclick = () => {
      if (!dialog.open || !last.canRetry || !retryHandler) return;
      retryHandler();
      dialog.close();
    };
    dialog.onclose = () => { reopen.hidden = dialog.open || last.finished; };
    reopen.onclick = () => { reopen.hidden = true; dialog.showModal(); };
  }
  last = view;
  paintPull(dialog, view);
  reopen.textContent = view.resume + " · " + view.devices.filter(d => d.percent != null)
    .map(d => d.name + " " + d.percent + "%").join(" / ");
  if (open && !dialog.open) dialog.showModal();
  reopen.hidden = dialog.open || (view.finished && !view.canRetry);
}
export function reopenRunningPull() {
  if (!dialog || last.finished) return false;
  if (!dialog.open) reopen.click();
  return true;
}

export function waitForPullDismissal() {
  if (!dialog?.open) return Promise.resolve();
  return new Promise(resolve => dialog.addEventListener("close", resolve, { once: true }));
}
