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
  skipped: ["오프라인 · 업데이트 확인 안 함", "Offline · not checked for updates", "离线 · 未检查更新"],
  unknown: ["상태 확인 필요", "Status unavailable", "状态未知"],
  safety: ["P단과 전원을 유지해 주세요.", "Keep the vehicle in Park and power on.", "请保持 P 挡和供电。"],
  downloadingSafety: ["주행 중에는 다운로드와 파일 검증만 진행합니다. 설치하려면 P단에 정차하세요.", "Only files are downloaded and verified while driving. Park before installing.", "下载期间仅保存文件，安装需在 P 挡进行。"],
  retry: ["이어하기 / 재시도", "Resume / Retry", "继续 / 重试"],
  hide: ["최소화", "Minimize", "最小化"], close: ["닫기", "Close", "关闭"],
  resume: ["업데이트 현황 보기", "View update progress", "查看更新进度"],
  offline: ["연결이 끊겼습니다. 도구에서 업데이트 상태를 다시 확인하세요.", "Connection lost. Check the update in Tools.", "连接中断，请在工具中检查更新状态。"],
  details: ["도구의 상세 로그에서 원인을 확인하세요.", "See the Tools log for details.", "请查看工具日志。"],
  skippedNote: ["인터넷에 연결되지 않아 저장된 젯슨 파일만 확인했습니다. COMMA4 업데이트는 인터넷 연결 후 다시 확인하세요.", "No internet, so only the stored Jetson files were used. Check for COMMA4 updates again when online.", "因未连接互联网，仅使用了已保存的 Jetson 文件。联网后请重新检查 COMMA4 更新。"],
  parked: ["주차 상태에서 재부팅하면 COMMA4에 적용됩니다.", "Reboot while parked to apply the COMMA4 update.", "停车后重启以应用更新。"],

  modeParked: ["P단 정차 시작", "Started in Park", "P 挡停车时开始"],
  modeDriving: ["운행 중(D/N/R) 시작", "Started in D/N/R", "行驶中(D/N/R)开始"],
  modeOffroad: ["시동 꺼짐·차량 분리 시작", "Started with the car off", "熄火或未连接车辆时开始"],
  predownloading: ["선다운로드 중 (USB 대기)", "Downloading first (waiting for USB)", "预先下载中（等待 USB）"],
  preverifying: ["파일 검증 중 (USB 대기)", "Verifying files (waiting for USB)", "正在验证文件（等待 USB）"],
  downloaded: ["다운로드·검증 완료 (재다운로드 없음)", "Downloaded and verified (no re-download)", "下载并验证完成（无需重新下载）"],
  parkedDownloading: ["P단 정차 상태에서 시작했습니다. 다운로드 중에도 P단을 유지해 주세요.", "Started in Park. Stay in Park while files download.", "已在 P 挡停车时开始，下载期间请保持 P 挡。"],
  parkedInstalling: ["P단 정차 유지 중 · 전송과 설치가 끝날 때까지 P단과 전원을 유지해 주세요.", "In Park. Keep Park and power on until transfer and installation finish.", "P 挡停车中 · 传输和安装完成前请保持 P 挡和供电。"],
  offroadDownloading: ["시동이 꺼졌거나 차량과 분리된 상태에서 시작했습니다. 다운로드 중에도 전원을 유지해 주세요.", "Started with the car off or disconnected. Keep power on while files download.", "已在熄火或未连接车辆时开始，下载期间请保持供电。"],
  offroadInstalling: ["전송과 설치가 끝날 때까지 시동을 켜지 말고 콤마4와 젯슨의 전원을 유지해 주세요.", "Leave the car off and keep the comma 4 and Jetson powered until transfer and installation finish.", "传输和安装完成前请勿启动车辆，并保持 COMMA4 和 Jetson 供电。"],
  titlePark: ["다운로드 완료 · P단 대기", "Downloaded · waiting for Park", "下载完成 · 等待 P 挡"],
  titleUsb: ["다운로드 완료 · USB 대기", "Downloaded · waiting for USB", "下载完成 · 等待 USB"],
  titleReceiver: ["다운로드 완료 · 젯슨 수신기 업데이트 필요", "Downloaded · Jetson receiver update needed", "下载完成 · 需更新 Jetson 接收程序"],
  titleMode: ["다운로드 완료 · JetlinkMode 0 필요", "Downloaded · JetlinkMode must be 0", "下载完成 · 需将 JetlinkMode 设为 0"],
  noteMode: ["JetlinkMode가 0이 아니어서 55%에서 설치를 보류했습니다. P단 정차 상태에서 0으로 바꾼 뒤 이어하세요.", "JetlinkMode is not 0, so installation was held at 55%. While parked, set it to 0 and resume.", "JetlinkMode 不为 0，已在 55% 暂缓安装。请在 P 挡停车时将其设为 0 后继续。"],
  noteDriving: ["운행 중(D/N/R)에 시작해 안전을 위해 55%에서 설치를 보류했습니다.", "Started in D/N/R, so installation was held at 55% for safety.", "因在行驶中(D/N/R)开始，为安全起见在 55% 暂缓安装。"],
  noteParkLost: ["P단에서 시작했지만 도중에 정차 조건이 풀려 55%에서 설치를 보류했습니다.", "Started in Park, but the parked condition was lost, so installation was held at 55%.", "虽在 P 挡开始，但途中停车条件解除，已在 55% 暂缓安装。"],
  noteOffroadLost: ["시동 꺼짐·차량 분리 상태로 시작했지만 도중에 상태가 바뀌어 55%에서 설치를 보류했습니다.", "Started with the car off, but that changed, so installation was held at 55%.", "虽在熄火或未连接车辆时开始，但途中状态改变，已在 55% 暂缓安装。"],
  noteUsb: ["젯슨 USB 연결이 아직 준비되지 않아 55%에서 설치를 보류했습니다.", "The Jetson USB link is not ready yet, so installation was held at 55%.", "Jetson USB 连接尚未就绪，已在 55% 暂缓安装。"],
  noteReceiver: ["젯슨 수신기가 이전 버전이라 현재 모델로는 설치할 수 없습니다. 관리자가 수신기를 한 번 업데이트하거나, P단 정차 중 LS2 Nav v2 A0로 변경한 뒤 이어하세요.", "The Jetson receiver is an older version and cannot install with the current model. Have an administrator update the receiver once, or switch to LS2 Nav v2 A0 while parked, then resume.", "Jetson 接收程序版本较旧，无法在当前模型下安装。请由管理员更新一次接收程序，或在 P 挡停车时切换到 LS2 Nav v2 A0 后继续。"],
  retryPark: ["P단 정차 후 이어하기", "Resume in Park", "挂 P 挡停车后继续"],

  usbKicker: ["USB 준비 대기 · 선다운로드", "Waiting for USB · downloading first", "等待 USB 就绪 · 预先下载"],
  usbTitle: ["먼저 파일부터 받습니다", "Getting the files first", "先下载文件"],
  usbBody: ["젯슨 USB 연결이 아직 준비되지 않아 1%에서 멈추지 않고 다운로드·검증을 먼저 진행합니다.", "The Jetson USB link is not ready yet. Instead of stopping at 1%, files are downloaded and verified first.", "Jetson USB 连接尚未就绪，不会停在 1%，而是先下载并验证文件。"],
  usbHint: ["다운로드 완료 후 USB와 P단이 준비되어 있으면 바로 이어서 설치됩니다.", "If USB and Park are ready when the download ends, installation continues right away.", "下载完成时如 USB 和 P 挡均已就绪，将直接继续安装。"],
  usbOffroadHint: ["다운로드 완료 후 USB가 준비되어 있고 시동이 꺼져 있으면 바로 이어서 설치됩니다.", "If USB is ready and the car is still off when the download ends, installation continues right away.", "下载完成时如 USB 已就绪且车辆仍熄火，将直接继续安装。"],
  parkStartKicker: ["P단 정차 시작 확인됨", "Park confirmed at start", "已确认在 P 挡开始"],
  parkKicker: ["P단 유지 확인됨", "Park confirmed", "已确认保持 P 挡"],
  parkTitle: ["설치까지 자동 진행", "Continues through installation", "自动进行至安装完成"],
  parkBody: ["P단 정차 상태에서 시작해 다운로드 → 검증 → USB 전송 → 설치 → 재연결까지 한 번에 진행합니다.", "Started in Park: download, verification, USB transfer, installation and reconnection run in one go.", "在 P 挡停车时开始，将一次完成下载 → 验证 → USB 传输 → 安装 → 重新连接。"],
  parkHint: ["⚠️ 전송 중 기어 변경이나 전원 차단을 하지 마세요.", "⚠️ Do not shift gears or cut power during the transfer.", "⚠️ 传输期间请勿换挡或断电。"],
  offroadKicker: ["시동 꺼짐·차량 분리 확인됨", "Car off or disconnected", "已确认熄火或未连接车辆"],
  offroadBody: ["P단 신호가 없어도 설치할 수 있습니다. 다운로드 → 검증 → USB 전송 → 설치 → 재연결까지 한 번에 진행합니다.", "No Park signal is needed. Download, verification, USB transfer, installation and reconnection run in one go.", "无需 P 挡信号，将一次完成下载 → 验证 → USB 传输 → 安装 → 重新连接。"],
  offroadHint: ["⚠️ 전송 중 시동을 켜거나 전원을 차단하지 마세요.", "⚠️ Do not start the car or cut power during the transfer.", "⚠️ 传输期间请勿启动车辆或断电。"],
  driveKicker: ["다운로드만 진행", "Download only", "仅下载"],
  driveTitle: ["설치는 P단에서 따로 진행합니다", "Installation waits for Park", "安装需在 P 挡另行进行"],
  driveBody: ["지금은 파일 다운로드와 검증만 진행하고 USB 전송과 설치는 시작하지 않습니다.", "Files are only downloaded and verified now. USB transfer and installation do not start.", "目前仅下载并验证文件，不会开始 USB 传输和安装。"],
  lostBody: ["정차 조건이 풀려도 다운로드와 검증은 계속합니다. 끝날 때 P단이면 이어서 설치하고, 아니면 55%에서 보류합니다.", "Download and verification continue without Park. If the car is in Park when they end, installation continues; otherwise it is held at 55%.", "停车条件解除后仍继续下载和验证。完成时若在 P 挡则继续安装，否则在 55% 暂缓。"],
  readyKicker: ["실패 아님 · 수동 설치 대기", "Not a failure · waiting for you", "并非失败 · 等待手动安装"],
  readyUsbKicker: ["실패 아님 · USB 준비 대기", "Not a failure · waiting for USB", "并非失败 · 等待 USB 就绪"],
  readyModeKicker: ["실패 아님 · JetlinkMode 0 대기", "Not a failure · waiting for JetlinkMode 0", "并非失败 · 等待 JetlinkMode 设为 0"],
  modeTitle: ["JetlinkMode를 0으로 바꿔 주세요", "Set JetlinkMode to 0", "请将 JetlinkMode 设为 0"],
  modeBody: ["다운로드와 검증은 계속합니다. 끝날 때까지 0이 아니면 55%에서 설치를 보류합니다.", "Download and verification continue. If it is still not 0 when they end, installation is held at 55%.", "下载和验证将继续。完成时若仍不为 0，将在 55% 暂缓安装。"],
  readyTitle: ["파일 준비 완료", "Files ready", "文件已就绪"],
  sizeReady: ["준비 완료", "ready", "已就绪"],
  readyBody: ["파일 다운로드와 검증이 모두 끝났습니다. 다시 받지 않고 바로 USB 전송(55→100%)부터 이어갑니다.", "All files are downloaded and verified. Resuming goes straight to the USB transfer (55→100%) without downloading again.", "文件已全部下载并验证。继续时无需重新下载，直接从 USB 传输（55→100%）开始。"],
  heldTitle: ["설치 조건을 확인해 주세요", "Check the installation conditions", "请检查安装条件"],
  heldBody: ["아래 조건이 풀리면 이어하기 / 재시도를 누르세요.", "Resolve the condition below, then press Resume / Retry.", "解决以下条件后，请按继续 / 重试。"],
  status: ["현재 상태", "Current status", "当前状态"],
  heldFor: ["보류 사유", "Held because", "暂缓原因"],
  startedDriving: ["시작: 운행 중 D/N/R", "Started: driving, D/N/R", "开始时：行驶中 D/N/R"],
  startedParked: ["시작: P단 정차", "Started: in Park", "开始时：P 挡停车"],
  startedOffroad: ["시작: 시동 꺼짐·차량 분리", "Started: car off", "开始时：熄火或未连接车辆"],
};
// How the car stood at the start: badge, tone and the hint beside a held reason.
const starts = {
  parked: ["modeParked", "green", "startedParked"],
  offroad: ["modeOffroad", "green", "startedOffroad"],
  driving: ["modeDriving", "amber", "startedDriving"],
};
// Exact reasons from the comma. Anything else is shown as received.
const MODE_BLOCKED = "JetlinkMode!=0";
const RECEIVER_OLD = "젯슨 수신기 업데이트 필요";
const DRIVING_START = "운행 중 시작";
const UNKNOWN_START = "시작 상태 미확인"; // Display only. The comma never sends it.
const reasons = new Map([
  ["P단 아님", ["P단 아님", "Not in Park", "不在 P 挡"]],
  ["standstill=false", ["완전 정차 아님", "Not at a standstill", "未完全停稳"]],
  ["|vEgo|>=0.01", ["속도>0", "Speed above 0", "车速>0"]],
  ["주행 보조 활성", ["주행 보조 켜짐", "Driving assistance is on", "驾驶辅助已开启"]],
  [MODE_BLOCKED, ["JetlinkMode가 0이 아님", "JetlinkMode is not 0", "JetlinkMode 不为 0"]],
  ["carState 없음/무효", ["차량 상태 수신 안 됨 (carState)", "No vehicle state (carState)", "未收到车辆状态 (carState)"]],
  ["carState 지연(>=500ms)", ["차량 상태 수신 지연 (carState)", "Vehicle state delayed (carState)", "车辆状态延迟 (carState)"]],
  ["selfdriveState 없음/무효", ["주행 보조 상태 수신 안 됨 (selfdriveState)", "No assistance state (selfdriveState)", "未收到驾驶辅助状态 (selfdriveState)"]],
  ["selfdriveState 지연(>=500ms)", ["주행 보조 상태 수신 지연 (selfdriveState)", "Assistance state delayed (selfdriveState)", "驾驶辅助状态延迟 (selfdriveState)"]],
  ["park-lock", ["정차 상태 확인 불가", "Park status unavailable", "无法确认停车状态"]],
  ["젯슨 / CCNC USB 대기 중", ["젯슨 / CCNC USB 대기 중", "Waiting for Jetson / CCNC USB", "正在等待 Jetson / CCNC USB"]],
  [RECEIVER_OLD, ["젯슨 수신기 업데이트 필요", "Jetson receiver update required", "需要更新 Jetson 接收程序"]],
  [DRIVING_START, ["운행 중에 시작해 P단에서 재실행 필요", "Started while driving; resume in Park", "在行驶中开始，需在 P 挡重新执行"]],
  [UNKNOWN_START, ["시작할 때 정차 상태를 확인하지 못해 P단에서 재실행 필요", "Park could not be confirmed at start; resume in Park", "开始时无法确认停车状态，需在 P 挡重新执行"]],
  ["정차 조건 일시 해제", ["정차 조건 일시 해제", "Parked condition briefly lost", "停车条件短暂解除"]],
]);
const completed = new Set(["current", "staged", "done"]);
const issues = new Set(["deferred", "failed", "unknown"]);
// Not part of this Pull: no percentage, neither a success nor a failure.
const absent = new Set(["unpaired", "skipped"]);
const stages = new Set(["checking", "waiting", "downloading", "verifying", "transferring", "installing", "reconnecting", "unpaired", "skipped", ...completed, ...issues]);

// The companion card. Null when the main card already says everything.
function sideCard(t, { jetson, mode, unknownStart, blocked, notice, raw, reason, size, finished, held, disconnected }) {
  if (disconnected || jetson.phase === "unpaired") return null;
  const start = mode && raw !== DRIVING_START ? `(${t(starts[mode][2])})` : "";
  const card = (tone, kicker, title, body, label, hint = "") =>
    ({ tone, kicker: t(kicker), title: size && title === "readyTitle" ? `${size} ${t("sizeReady")}` : t(title),
      body: t(body), label: label && reason ? t(label) + ": " : "", reason: label ? reason : "", hint });
  if (held) return card(held === "usb" ? "sky" : "amber",
    { usb: "readyUsbKicker", mode: "readyModeKicker" }[held] || "readyKicker",
    "readyTitle", "readyBody", "heldFor", reason && start);
  if (jetson.phase === "deferred") return reason ? card("amber", "deferred", "heldTitle", "heldBody", "heldFor", start) : null;
  if (finished || jetson.state === "complete" || jetson.state === "error") return null;
  if (blocked) return ["downloading", "verifying"].includes(jetson.phase) ?
    card("amber", "driveKicker", "modeTitle", "modeBody", "status") : null;
  if (notice === "usb_pending") return card("sky", "usbKicker", "usbTitle", "usbBody", "status", t(mode === "offroad" ? "usbOffroadHint" : "usbHint"));
  if (notice === "park_lost") return card("amber", "driveKicker", "usbTitle", "lostBody", "status");
  if (mode === "driving" || unknownStart) return card("amber", "driveKicker", "driveTitle", "driveBody",
    jetson.phase === "waiting" ? "" : "status");
  if (mode === "parked") return card("green", jetson.phase === "waiting" ? "parkStartKicker" : "parkKicker",
    "parkTitle", "parkBody", "", t("parkHint"));
  if (mode === "offroad") return card("green", "offroadKicker", "parkTitle", "offroadBody", "", t("offroadHint"));
  return null;
}

export function pullView(job, lang = "ko") {
  const index = lang === "ko" ? 0 : lang === "zh" ? 2 : 1;
  const t = key => labels[key][index];
  const finished = Boolean(job.done || job.disconnected);
  function device(key, data, fallback) {
    let phase = stages.has(data?.phase) ? data.phase : fallback;
    if (finished && !completed.has(phase) && !absent.has(phase) && !issues.has(phase)) phase = "unknown";
    const state = completed.has(phase) ? "complete" : issues.has(phase) ? "error" :
      phase === "waiting" || absent.has(phase) ? "idle" : "active";
    const percent = absent.has(phase) ? null : state === "complete" ? 100 :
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
  const { start_mode, notice, reason: sent, total } = job.jetson_progress || {};
  const unknownStart = start_mode === "unknown";
  const raw = unknownStart && sent === DRIVING_START ? UNKNOWN_START : sent;
  const blocked = raw === MODE_BLOCKED;
  const mode = !blocked && Object.hasOwn(starts, String(start_mode)) ? String(start_mode) : null;
  const reason = typeof raw === "string" ? (reasons.get(raw)?.[index] ?? raw.slice(0, 120)) : "";
  // The comma reports exactly 55% when every file is verified and no install began.
  const held = jetson.phase !== "deferred" || jetson.percent !== 55 ? null :
    blocked ? "mode" : notice === "usb_pending" ? "usb" : raw === RECEIVER_OLD ? "receiver" : "park";
  if (held) Object.assign(jetson, { state: "ready", status: t("downloaded") });
  else if (notice === "usb_pending" && !finished && ["downloading", "verifying"].includes(jetson.phase)) {
    jetson.status = t(jetson.phase === "downloading" ? "predownloading" : "preverifying");
  }
  const issue = [comma, jetson].some(d => d.state === "error") || held || result.jetson_pending || (job.done && !result.ok);
  const canRetry = Boolean(finished && issue && !job.disconnected &&
    [comma.phase, jetson.phase].some(p => p === "deferred" || p === "failed"));
  // Jetson verification also runs after USB transfer, when Park is mandatory.
  const onlyDownloading =
    (["downloading", "verifying"].includes(comma.phase) && ["waiting", "unpaired"].includes(jetson.phase)) ||
    (["staged", "current", "skipped"].includes(comma.phase) &&
      (jetson.phase === "downloading" || (jetson.phase === "verifying" && jetson.percent < 55)));
  const kept = notice !== "park_lost" && jetson.phase !== "unpaired";
  const inPark = mode === "parked" && kept;
  const running = mode === "offroad" && kept ? (onlyDownloading ? "offroadDownloading" : "offroadInstalling") :
    onlyDownloading ? (inPark ? "parkedDownloading" : "downloadingSafety") :
    mode === "driving" || (unknownStart && !blocked) ? "downloadingSafety" :
    inPark && jetson.state === "active" && jetson.percent >= 55 ? "parkedInstalling" : "safety";
  const heldNote = held === "mode" ? "noteMode" : held === "usb" ? "noteUsb" : held === "receiver" ? "noteReceiver" :
    notice === "park_lost" ? (mode === "offroad" ? "noteOffroadLost" : "noteParkLost") : mode === "driving" ? "noteDriving" : null;
  const note = job.disconnected ? t("offline") : !finished ? t(running) : held && heldNote ? t(heldNote) : issue ?
    (result.jetson_pending && result.jetson_update || t("details")) : comma.phase === "staged" ? t("parked") : comma.phase === "skipped" ? t("skippedNote") : "";
  const heldTitle = { mode: "titleMode", usb: "titleUsb", receiver: "titleReceiver", park: "titlePark" }[held];
  const size = Number.isFinite(total) && total > 0 ? `${(total / 1e6).toFixed(1)} MB` : "";
  return { devices: [comma, jetson],
    title: t(!finished ? "running" : job.disconnected ? "attention" : heldTitle || (issue ? "attention" : "finished")),
    mode: !mode || jetson.phase === "unpaired" ? null : { tone: starts[mode][1], text: t(starts[mode][0]) },
    side: sideCard(t, { jetson, mode, unknownStart, blocked, notice, raw, reason, size, finished, held, disconnected: job.disconnected }),
    note, button: t(finished ? "close" : "hide"), retryLabel: t(held === "park" ? "retryPark" : "retry"),
    canRetry, resume: t("resume"), finished };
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
  return `<div class="pull-layout"><div class="pull-card">
    <div class="pull-head"><div class="pull-top"><div class="pull-kicker">${icon("branch")} Git Pull</div>
    <span class="pull-mode" hidden></span></div>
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
    </div></div>
    <aside class="pull-side" aria-live="polite" hidden>
      <div><div class="pull-side-kicker"></div><p class="pull-side-title"></p><p class="pull-side-body"></p></div>
      <p class="pull-side-foot"><span class="pull-side-label"></span><span class="pull-side-reason"></span> <span class="pull-side-hint"></span></p>
    </aside></div>`;
}

// Polling repaints three times a second. Unchanged text is not announced again.
function write(node, text) {
  if (node.textContent !== text) node.textContent = text;
}

export function paintPull(dialog, view) {
  write(dialog.querySelector("h2"), view.title);
  const mode = dialog.querySelector(".pull-mode");
  mode.hidden = !view.mode;
  mode.dataset.tone = view.mode?.tone || "";
  write(mode, view.mode?.text || "");
  const side = dialog.querySelector(".pull-side");
  side.hidden = !view.side;
  side.dataset.tone = view.side?.tone || "";
  dialog.dataset.side = view.side ? "true" : "false";
  for (const key of ["kicker", "title", "body", "label", "reason", "hint"]) {
    write(dialog.querySelector(".pull-side-" + key), view.side?.[key] || "");
  }
  dialog.querySelector(".pull-side-foot").hidden = !(view.side?.reason || view.side?.hint);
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
