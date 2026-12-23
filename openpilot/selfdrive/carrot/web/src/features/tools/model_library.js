"use strict";
const EN = {
  grid8_failed: "Model switch failed. Stay in Park and retry after checking USB and CCNC.",
  grid8_reboot: "Legacy Jetson runtime detected. Stay parked and restart both devices to return to V8.",
  grid8_px: "Parallax V4.2.14 uses no navigation input. Set cruise mode separately. Modes 2 and 3 may add lane centering above 72 km/h during Parallax steering. Switch now?",
  r2_confirm: "Springbock NOO v8 r2 (PX V4.2.14) is experimental. Navigation can change steering. Confirm the external route and stay parked until the model and CCNC are ready. Switch to r2?",
  r2_missing: "r2 not installed or not verified on Jetson USB",
  r2_ready: "Installed · experimental",
  r2_pick: "Springbock NOO v8 r2 is installed. To use it, select it here while parked and confirm the change.",
  grid8_noo: "Experimental Springbock NOO v8 can steer differently with the navigation route. Check the external route. Parallax 4.2.0 can add lane centering above 72 km/h during assisted steering. Switch now?",
  grid8_missing: "Check the selected runtime and CCNC on Jetson USB. Updating comma alone does not install them.",
  grid8_old: "Previous model · restore the base server",
  park_switch: "In Park, stop and disengage. Keep both devices powered until the running model matches your choice and CCNC is ready.",
  park_via_base: "Switch to the base server, then verify the engine",
  park_cached: "Installed this boot · verify again on switch",
  park_checking: "Checking the selected engine on the base server. Stay parked.",
  park_wait: "Waiting for model switch",
  park_match: "Running model matches",
  park_retry: "Retry model switch",
  parallax_local_reboot: "Save in Park, then restart only the comma 4. Keep Jetson running. Do not drive until the model and CCNC are ready.",
  nx4_link_required: "Parallax unavailable. Check the NX4 CCNC USB connection and the installed Jetson engine. Official installation is disabled.",
  parallax_jetson_only: "Use the Jetson USB model picker.",
  parallax_reboot: "Restart the comma and Jetson together while parked. Stay parked until the signed runtime and model are ready.",
  parallax_host_required: "Connect a ready Jetson Orin USB host with signed boot updates and check its engine inventory.",
  parallax_restore: "Restore previous Jetson choice",
  title: "Driving model selection", guide: "When changes take effect", pick: "Change", jetson: "Jetson model", egpu: "eGPU model", internal: "Internal model",
  nav_sent: "Map sent · reply received",
  nav_cached: "Map cached on peer",
  nav_blank: "Blank map",
  nav_route_wait: "Waiting for matching route and map (external navigation)",
  nav_external_required: "External navigation route required",
  nav_external_instruction: "Waiting for navigation instructions",
  nav_external_source: "External route received",
  nav_stock_source: "Stock route selected",
  nav_unsupported: "No map input",
  nav_live: "Map ready",
  nav_pending: "Waiting for map",
  nav_idle: "No map request",
  nav_stock_wait_turn: "Waiting for turn",
  nav_stock_wait_selection: "Waiting for branch",
  nav_stock_recalculating: "Rerouting",
  nav_stock_selection_expired: "Selection expired",
  nav_stock_reacquiring: "Reacquiring route",
  nav_stock_distance_conflict: "Conflicting distances",
  nav_stock_outside_window: "Beyond 225 m",
  nav_stock_pedal: "Pedal input",
  nav_stock_opposite: "Opposite indicator",
  nav_stock_position: "Waiting for position",
  nav_stock_low_speed: "Low speed",
  nav_stock_heading: "Waiting for heading",
  nav_stock_exit_pending: "Exit pending",
  nav_stock_match_pending: "Matching junction",
  nav_stock_matched: "Junction matched",
  nav_stock_disabled: "vNAVI off",
  nav_stock_external: "External navigation takes priority",
  nav_stock_vehicle_wait: "Waiting for vehicle",
  nav_stock_tile_coverage: "No tile coverage",
  nav_stock_tile_error: "Tile error",
  nav_stock_tile_retry: "Retrying tiles",
  nav_stock_road_position: "Road position mismatch",
  nav_stock_road_continuation: "Road not connected",
  nav_stock_competing_junction: "Multiple junctions",
  nav_stock_branch_mismatch: "Branch mismatch",
  nav_stock_distance_mismatch: "Distance mismatch",
  nav_stock_timeout: "Match timed out",
  nav_stock_render_timeout: "Map rendering timed out",
  nav_stock_publish_error: "Map write failed",
  nav_stock_path_invalid: "Invalid path",
  nav_stock_path_lost: "Path lost",
  nav_approach_ready: "Approach ready",
  nav_approach_pending: "Waiting for approach",
  nav_approach_distance: "Approach distance",
  nav_route: "Waiting for route",
  temp_c: "Temp", gpu_percent: "GPU load", power_w: "Input power", fan_rpm: "Fan speed",
  internal_help: "The comma's own driving model, used when no eGPU or Jetlink host runs the model. Applies from the next ignition.",
  internal_saved: "Saved. The internal model changes at the next ignition.",
  internal_running: "Last drive ran", internal_pending: "applies at the next ignition",
  internal_failed: "could not be loaded; the drive ran on CD210", internal_failed_short: "failed",
  internal_unavailable: "not installed",
  scarab_qcom_unavailable: "Scarab QCOM package missing or invalid",
  help: "eGPU and the Jetlink app share the main choice. eGPU applies it after reboot. The app applies it on the next parked connection unless a newer choice was made in the app. Jetson Orin USB has a separate selector. T6w5 and Springbok require an engine prepared on the Jetson.",
  change: "Change model", close: "Close", pending_apply: "Apply after restart",
  current: "eGPU this boot", next: "Model", saved: "Saved. eGPU: reboot to apply. Jetlink host: switches while parked.",
  host_error: "Jetlink connection error", app_choice: "Jetlink app selection",
  host_running: "Jetlink host running", host_preparing: "Jetlink host preparing", app_pick: "Sent to Jetlink host",
  app_pick_failed: "download or preparation failed; choose it again to retry",
  noo: "NOO supported", no_noo: "NOO not supported", shared: "N16 supports navigation inputs. Flip Flop, Light speed and Light speed 2 do not.",
  orin_label: "Jetson Orin USB · reconnect after parking", orin_default: "Existing connection",
  orin_trial: "trial", orin_pending: "waiting for reconnect",
  orin_saved: "Saved. Jetson USB applies the model when preparation finishes while parked.",
  orin_contract_unverified: "Jetson model contract unverified",
  orin_engine_unavailable: "Prepared engine unavailable on Jetson USB",
  orin_engine_rejected: "Jetson engine failed verification",
  orin_warmup_failed: "Springbok initial inference failed. Switch back to the previous model and select Springbok again.",
  orin_engine_timeout: "Jetson engine preparation timed out",
  orin_engine_error: "Jetson reported an engine preparation error",
  orin_park_required: "Park, stop and disengage before selecting this model.",
  springbok_jetson_only: "Springbok 1.0 is available only through Jetson USB.",
  orin_springbok_noo: "NOO not supported. This model has no navigation map or command input.",
  orin_saved_choice: "Saved Jetson choice",
  ls2_jetson_only: "LS2 Nav v2 A0 requires Jetson Orin USB.",
  ls2_waiting: "Connect a compatible Orin over USB while parked to download and install automatically. Your selection stays unchanged.",
  ls2_downloading: "Downloading model",
  ls2_uploading: "Transferring model to Orin over USB",
  ls2_building: "Building or loading the engine on Orin",
  ls2_failed: "Preparation failed. Check the USB connection and Orin storage while parked.",
  orin_download_failed: "LS2 download or verification failed. Check the internet connection and free space on the comma. Automatic retry on the next parked boot.",
  orin_cache_full: "Automatic installation stopped because Orin already has 6 or more engines. Your selection stays unchanged.",
  ls2_cached: "Engine files found. Select LS2 while parked. Loading and initial inference still need verification before use.",
  ls2_verify: "Verify and use LS2 on the next parked connection",
  ls2_ready: "Ready. Select manually while parked to apply on the next USB connection.",
  ls2_retry: "Initial inference failed. Reconfirm LS2 while parked to retry on the next USB connection.",
  ls2_confirm: "Retry LS2 on next connection",
  t6w5_jetson_only: "N16 KR T6w5 is available only through Jetson USB.",
  orin_t6w5_noo: "In NOO mode 2, Jetlink sends zeroed navigation commands to T6w5. Its auxiliary outputs are excluded from driving control.",
};
function t(key) { return typeof getUIText === "function" ? getUIText(`model_library_${key}`, EN[key]) : EN[key]; }
function text(tag, value) { const e = document.createElement(tag); e.textContent = value; return e; }
const PX421 = "parallax421", NOO8 = "springbock_noo_v8", R2 = "springbock_noo_v8_r2";
const grid8 = id => id === PX421 || id === NOO8 || id === R2;
const PARALLAX = "parallax-personal-v3104";
const SPRINGBOK = "springbok-1-0";
const LS2 = "ls2-nav-v2-a0";
const jetsonOnly = id => grid8(id) || id === "parallax407" || id === "parallax420" || id === PARALLAX || id === SPRINGBOK || id === LS2 || id === "n16-kr-t6w5";
const selectable = model => (model.id !== R2 || model.installed === true) && model.blocked_reason !== "nx4_link_required" &&
  (grid8(model.id) || model.id === LS2 ? model.available === true : model.available !== false);
const rebootMessage = profile => profile?.local === true ? "parallax_local_reboot" : "parallax_reboot";
const ORIN_CHOICES = [
  { id: "default" },
  { id: "n16", name: "N16 Nav", sha256: "01effc679eb46d6036ce0302673a87fe2dcfcc95a679daeeb929679e53c3647a", noo: true },
  { id: "n16-kr-v8", name: "N16 KR v8", sha256: "82c9330e32bee3909aff9bd34461c51c2b2b4f5434ec06721b2b3b6332a4392e", noo: true },
];
const CINQUE_V2 = "09d080f36965bb2a0790500452bd328aa03c484d0222aa79d1ad9f021a522aec";

function orinModels(library) {
  const models = library?.orin_models || ORIN_CHOICES;
  // Require a current comma library. It may still report the original NOO via a 4.2.0 Jetson.
  const current = models.some(model => model.id === PX421);
  const installed = models.some(model => model.id === R2 && model.installed === true);
  return models.filter(model => !["scarab", PARALLAX, "parallax407", "parallax420"].includes(model.id)
    && (current || ![NOO8, R2].includes(model.id)) && !(installed && model.id === NOO8));
}
function unavailableReason(model) {
  if (model.id === R2 && model.installed !== true) return t("r2_missing");
  if (grid8(model.id) && model.blocked_reason !== "orin_park_required") return t("grid8_missing");
  if (model.id === LS2) {
    if (model.stage === "cached" && model.can_verify === true) return t("ls2_cached");
    if (model.preparation_error === "orin_download_failed") return t("orin_download_failed");
    if (model.blocked_reason === "orin_cache_full" || model.preparation_error === "orin_cache_full") return t("orin_cache_full");
    if (["downloading", "uploading", "building", "failed"].includes(model.stage)) return t(`ls2_${model.stage}`);
    if (!model.blocked_reason || model.blocked_reason === "orin_engine_unavailable") return t("ls2_waiting");
  }
  return t(Object.hasOwn(EN, model.blocked_reason) ? model.blocked_reason : "internal_unavailable");
}

async function action(kind, model, host = null) {
  try {
    const response = await postJson("/api/egpu/model/library", { action: kind, model });
    renderLibrary(response.library, true, host);
    const savedMessage = { internal: "internal_saved", orin: "orin_saved", verify_ls2: "orin_saved", select: "saved" };
    const profile = response.library.parallax;
    const restarting = profile && profile.current !== profile.requested;
    const notice = kind === "restore_orin" || kind === "orin" || kind === "orin_nx4_421" || kind === "orin_nx4_r2"
      ? (restarting && !(profile.local && profile.park_switch) ? rebootMessage(profile) : "orin_saved") : savedMessage[kind];
    if (typeof showAppToast === "function") showAppToast(t(notice));
    globalThis.CarrotEgpuModel?.refresh();
    return true;
  } catch (error) {
    const message = error?.message || String(error);
    const code = error?.payload?.error || message;
    if (typeof showAppToast === "function") showAppToast(Object.hasOwn(EN, code) ? t(code) : message, { tone: "error" });
    return false;
  }
}
// The two Grid8 profiles and legacy PX share weights. A hash cannot identify the policy.
function peerChoice(library, host) {
  const matches = orinModels(library).filter(m => m.sha256 && m.sha256 === host?.sha256?.toLowerCase());
  if (!matches.some(m => grid8(m.id))) return matches[0];
  if (!isJetson(host) || host.fresh !== true || host.state !== "ready" || host.severity === "error" || usbBlocked(host)) return;
  if (host.orin_nx4_mode === "parallax" && !host.grid8_profile) return { id: PARALLAX, name: "Parallax Personal 3.10.4", noo: false };
  return matches.find(m => grid8(m.id) && m.id === host.grid8_profile && m.id === host.orin_nx4_mode);
}
export function hostModelName(library, host) {
  const sha = String(host?.sha256 || "").toLowerCase();
  if (!/^[0-9a-f]{64}$/.test(sha)) return "";
  const peer = peerChoice(library, host);
  if (!peer && orinModels(library).some(m => grid8(m.id) && m.sha256 === sha)) return "";
  return peer?.name
    || library?.models?.find(model => model.jetson_sha256 === sha)?.name
    || (sha === CINQUE_V2 ? "Cinque v2" : sha.slice(0, 12));
}
function hostModel(library, host) {
  const name = hostModelName(library, host);
  if (!name) return "";
  const sha = host.sha256.toLowerCase();
  const known = library.models.find(model => model.jetson_sha256 === sha);
  const noo = peerChoice(library, host)?.noo
    ?? (known ? Boolean(known.noo) : undefined);
  return typeof noo === "boolean" ? `${name} · ${t(noo ? "noo" : "no_noo")}` : name;
}
function progressText(preparation) {
  if (!preparation?.stage) return "";
  const fraction = Number(preparation.fraction);
  return `${preparation.message || preparation.stage}${Number.isFinite(fraction) && fraction > 0 ? ` · ${(fraction * 100).toFixed(0)}%` : ""}`;
}
// The Jetlink host's running or preparing model, shown both in the summary
// and in the dialog: a phone or tablet switches while parked, so its state
// matters without opening the dialog.
function isJetson(host) {
  return host?.transport === "usb" && host.label === "jetSON";
}
function usbBlocked(host) {
  return String(host?.reason || "").includes("[adb-handoff:");
}
function hostLine(library, host) {
  const running = hostModel(library, host);
  if (!running || usbBlocked(host)) return "";
  const peerModel = peerChoice(library, host);
  const usbOnly = grid8(peerModel?.id) || peerModel?.id === SPRINGBOK || peerModel?.id === LS2 || peerModel?.id === PARALLAX;
  if (library.parallax?.park_switch && isJetson(host) && host.fresh === false) return "";
  // While waiting for a healthy HELLO there is no inference socket. Its
  // connection error must not hide the wait or turn it into a running model.
  const waiting = peerModel?.id === LS2 && host.state === "loading" && host.preparation?.stage === "waiting";
  if (waiting && library.orin_model !== LS2) return "";
  if (usbOnly && (!isJetson(host) || !host.state)) return "";
  if (!waiting && (host.severity === "error" || (host.state && !["ready", "loading"].includes(host.state)))) return "";
  const progress = usbOnly && host.state === "ready" ? "" : progressText(host.preparation);
  const preparing = progress || host.state === "loading";
  return `${t(preparing ? "host_preparing" : "host_running")}: ${running}${progress ? ` · ${progress}` : ""}`;
}
function internalModelName(internal, id) {
  return internal?.models?.find(m => m.id === id)?.name || id || "CD210";
}
// What drivingd loaded on the last start (`internal_model.last`), so a
// choice that failed to load is visible without reading logs.
function internalLastLine(internal) {
  const last = internal?.last;
  if (!last?.running) return "";
  const running = `${t("internal_running")}: ${internalModelName(internal, last.running)}`;
  if (last.error) {
    const model = internal.models.find(model => model.id === last.selected);
    const reason = model?.blocked_reason ? unavailableReason(model) : last.error;
    return `${running} · ${internalModelName(internal, last.selected)} ${t("internal_failed")} (${reason})`;
  }
  const selected = internal.models.find(model => model.id === internal.selected);
  if (selected?.blocked_reason) return `${running} · ${selected.name} (${unavailableReason(selected)})`;
  if (last.selected !== internal.selected) return `${running} · ${internalModelName(internal, internal.selected)} ${t("internal_pending")}`;
  return running;
}
function modelCard(kind, title, select, name) {
  const label = document.createElement("label");
  const card = text("section", "");
  card.className = "model-picker";
  card.dataset.kind = kind;
  const heading = text("span", title);
  heading.append(text("small", String(select.children.length)));
  const change = text("span", t("pick"));
  change.className = "model-picker__change";
  select.setAttribute("aria-label", title);
  label.append(select, heading, text("strong", name || "—"), change);
  card.append(label);
  return card;
}

const JETSON_METRICS = [
  ["temp_c", -20, 150, 1, "°C"],
  ["gpu_percent", 0, 100, 0, "%"],
  ["power_w", 0, 200, 1, "W"],
  ["fan_rpm", 0, 50000, 0, "rpm"],
];

function metricGrid() {
  const grid = text("dl", "");
  grid.className = "model-picker__metrics";
  for (const [key] of JETSON_METRICS) {
    const cell = text("div", "");
    cell.append(text("dt", t(key)), text("dd", "—"));
    grid.append(cell);
  }
  return grid;
}

// Allow for a slow response after the two-second polling delay. The Jetson
// metrics and the temperature in the connection details expire together.
export const SENSOR_EXPIRY_MS = 6000;
let metricsExpiry;
function nooLine(sample, host) {
  if (!sample || !["sent", "cached", "blank", "route_wait", "unsupported"].includes(sample.delivery)) return "";
  if (host.severity === "error" || sample.sha256 !== host.sha256
    || (sample.grid8_profile ?? null) !== (host.grid8_profile ?? null)) return "";
  const parts = ["NOO"];
  if (sample.delivery !== "unsupported") {
    if (typeof sample.demand !== "boolean" || typeof sample.live !== "boolean") return "";
    if (sample.source === "stock" || sample.source === "external") parts.push(t("nav_" + sample.source + "_source"));
    parts.push(t(sample.demand ? (sample.live ? "nav_live" : "nav_pending") : "nav_idle"));
    if (typeof sample.reason === "string" && /^(stock_|approach_|route$|external_instruction$)/.test(sample.reason)
      && !(sample.reason === "stock_external" && sample.source === "external") && Object.hasOwn(EN, "nav_" + sample.reason)) {
      parts.push(t("nav_" + sample.reason));
    }
  }
  const needsExternal = sample.delivery === "route_wait" && ["stock", "none"].includes(sample.source);
  parts.push(t(needsExternal ? "nav_external_required" : "nav_" + sample.delivery));
  return parts.join(" · ");
}

function updateMetrics(grid, host, diagnostic) {
  if (!grid) return;
  clearTimeout(metricsExpiry);
  const valid = isJetson(host) && host.fresh === true && !usbBlocked(host)
    && ["ready", "loading"].includes(host.state);
  for (const [i, [key, min, max, digits, unit]] of JETSON_METRICS.entries()) {
    const value = valid ? host[key] : null;
    const display = Number.isFinite(value) && value >= min && value <= max
      ? `${value.toFixed(digits)} ${unit}` : "—";
    const output = grid.children[i].querySelector("dd");
    if (output.textContent !== display) output.textContent = display;
  }
  const line = grid.nooLine;
  if (line) {
    line.textContent = valid && host.state === "ready" ? nooLine(diagnostic, host) : "";
    line.hidden = !line.textContent;
  }
  if (valid) metricsExpiry = setTimeout(() => updateMetrics(grid, null), SENSOR_EXPIRY_MS);
}

export function renderLibrary(library, force = false, host = null, sampled = !force) {
  if (!library?.models) {
    updateMetrics(document.getElementById("modelLibraryEditor")?.querySelector?.(".model-picker__metrics"), null);
    return;
  }
  const root = document.getElementById("externalModelLibrary");
  if (!root) return;
  root.hidden = false;
  const dialog = document.getElementById("modelLibraryDialog");
  const editor = document.getElementById("modelLibraryEditor");
  // Only a status poll carries a current sample. A save can reuse an old host snapshot.
  // Keep the submitted choice stable until its response arrives.
  if (!force && (editor.dataset.busy || editor.querySelector("select")?.disabled)) {
    if (sampled) updateMetrics(editor.querySelector(".model-picker__metrics"), host, library.noo_diagnostic);
    return;
  }
  const effective = library.models.find(m => m.id === library.effective);
  const selected = library.models.find(m => m.id === library.selected);
  const effectiveName = effective?.name || library.effective_name || library.effective;
  const hostText = hostLine(library, host);
  if (!root.querySelector("button")) {
    const summary = text("div", "");
    summary.className = "model-library__summary";
    summary.append(text("strong", ""), text("p", ""));
    const button = text("button", "");
    button.id = "btnChangeModel";
    button.type = "button";
    button.className = "btn";
    button.setAttribute("aria-haspopup", "dialog");
    button.setAttribute("aria-controls", "modelLibraryDialog");
    button.addEventListener("click", () => dialog.showModal());
    root.append(summary, button);
    document.getElementById("btnCloseModelLibrary").addEventListener("click", () => dialog.close());
  }
  root.querySelector("strong").textContent = selected?.name || library.selected;
  const card = document.getElementById("egpuModelCard");
  const internal = library.internal_model;
  const internalName = internalModelName(internal, internal?.selected);
  const failed = internal?.last?.error && internal.last.selected === internal.selected;
  const choice = internal?.models?.find(model => model.id === internal.selected);
  let internalState = internalName;
  if (failed) internalState = `CD210 · ${internalName} ${t("internal_failed_short")}`;
  else if (choice?.blocked_reason) internalState += ` (${unavailableReason(choice)})`;
  else if (internal?.last?.running && internal.last.selected !== internal.selected) {
    internalState = `${internalModelName(internal, internal.last.running)} · ${internalName} ${t("internal_pending")}`;
  }
  const state = card && !card.hidden ? document.getElementById("egpuModelState").textContent
    : `${t("internal")}: ${internalState}`;
  const amount = card && !card.hidden ? document.getElementById("egpuModelAmount").textContent : "";
  root.querySelector("p").textContent = library.reboot_required
    ? `${t("pending_apply")} · ${t("current")} ${effectiveName} · ${state}`
    : [state, amount, hostText].filter(Boolean).join(" · ");
  root.dataset.state = card?.dataset.state || "";
  root.querySelector("button").textContent = t("change");
  document.getElementById("modelLibraryTitle").textContent = t("title");
  document.getElementById("btnCloseModelLibrary").textContent = t("close");
  const hostStatus = hostText || (host?.severity === "error" || usbBlocked(host) ? t("host_error") : "");
  const hostState = !hostText ? "error" : host.state === "ready" && !host.preparation?.stage ? "ready" : "pending";
  // The server exposes this wait only on a current USB link. Health can
  // arrive later, so allow a parked restore without claiming a running model.
  const legacyWait = isJetson(host) && host.state === "loading" && !usbBlocked(host)
    && host.orin_nx4_mode === "legacy_grid8" && host.preparation?.stage === "nx4-wait-base";
  const signature = JSON.stringify([library.models, library.selected, library.effective,
    library.effective_name, library.effective_noo, library.reboot_required, library.app_pick, library.orin_model,
    library.orin_models, library.parallax, internal,
    // Progress without a reported model has no visible host line. Replacing
    // the open selector on every such poll interrupts a parked pick.
    library.parallax?.park_switch && [host?.fresh, Boolean(host?.preparation?.stage), legacyWait],
    host?.transport, host?.label, host?.sha256, host?.grid8_profile, host?.orin_nx4_mode, host?.state, host?.severity, usbBlocked(host), Boolean(hostStatus), t("title")]);
  // Keep the native picker open while loading messages and progress change.
  function updateStatus(line) {
    line.textContent = hostStatus;
    line.dataset.state = hostState;
  }
  if (!force && editor.dataset.signature === signature) {
    const line = editor.querySelector(".model-picker__host");
    if (line) updateStatus(line);
    if (sampled) updateMetrics(editor.querySelector(".model-picker__metrics"), host, library.noo_diagnostic);
    return;
  }
  editor.dataset.signature = signature;
  editor.replaceChildren();
  const guide = text("details", "");
  guide.open = editor.dataset.guide === "open";
  guide.append(text("summary", t("guide")), text("p", t("help")), text("p", t("shared")));
  guide.addEventListener("toggle", () => {
    if (guide.isConnected) editor.dataset.guide = guide.open ? "open" : "closed";
  });
  let internalCard;
  const internalChoices = internal?.models?.filter(model => !jetsonOnly(model.id));
  if (internalChoices?.length) {
    const internalSelect = document.createElement("select");
    for (const model of internalChoices) {
      // A bundle that is not on the device cannot run; keep it visible but not selectable.
      const name = model.noo === false ? `${model.name} · ${t("no_noo")}` : model.name;
      const option = text("option", model.available === false ? `${name} (${unavailableReason(model)})` : name);
      if (model.available === false && (model.blocked_reason || model.id !== internal.selected)) option.disabled = true;
      option.value = model.id;
      internalSelect.append(option);
    }
    internalSelect.value = internal.selected;

    internalSelect.addEventListener("change", async () => {
      if (!internalChoices.some(model => model.id === internalSelect.value && model.available !== false)) {
        internalSelect.value = internal.selected;
        return;
      }
      internalSelect.disabled = true;
      editor.dataset.busy = "1";
      const saved = await action("internal", internalSelect.value);
      delete editor.dataset.busy;
      if (!saved) renderLibrary(library, true, host);
      internalSelect.disabled = false;
    });
    internalCard = modelCard("internal", t("internal"), internalSelect, internalName);
    const lastLine = internalLastLine(internal);
    if (lastLine) internalCard.append(text("p", lastLine));
    if (!lastLine && choice && (choice.blocked_reason || choice.available === false)) {
      internalCard.append(text("p", unavailableReason(choice)));
    }
    guide.append(text("p", t("internal_help")));
  } else {
    internalCard = text("p", `${t("internal")}: ${internalName}`);
  }
  const select = document.createElement("select");
  const appChoices = library.models.filter(model => !jetsonOnly(model.id) && model.id !== "scarab");
  for (const model of appChoices) {
    const option = text("option", `${model.name} · ${t(model.noo ? "noo" : "no_noo")}`);
    option.value = model.id;
    select.append(option);
  }
  select.value = library.selected;

  select.addEventListener("change", async () => {
    if (!appChoices.some(model => model.id === select.value)) {
      select.value = library.selected;
      return;
    }
    select.disabled = true;
    editor.dataset.busy = "1";
    const saved = await action("select", select.value);
    delete editor.dataset.busy;
    if (!saved) renderLibrary(library, true, host);
    select.disabled = false;
  });
  const egpu = modelCard("egpu", t("egpu"), select, selected?.name || library.selected);
  egpu.append(text("p", `${t("current")} ${effectiveName} · ${t((effective?.noo ?? library.effective_noo) ? "noo" : "no_noo")}`));
  let jetson;
  const choices = orinModels(library);
  const r2Installed = choices.some(model => model.id === R2 && model.installed === true);
  const choiceId = r2Installed && library.orin_model === NOO8 ? library.parallax?.base : library.orin_model;
  const orinChoice = choices.find(model => model.id === choiceId);
  if (library.orin_model || library.orin_models) {
    const orin = document.createElement("select");
    const profile = library.parallax;
    const local = profile?.local === true;
    const live = local && profile.park_switch === true;
    const reboot = !live && profile && profile.current !== profile.requested;
    const locked = (profile?.park_switch || profile?.current || profile?.requested) && !profile?.parked;
    for (const model of choices) {
      const { id, name } = model;
      const label = id === "default" ? t("orin_default") : id === SPRINGBOK || id === PX421 ? `${name} · ${t("no_noo")}` : name;
      const suffix = !selectable(model) ? unavailableReason(model) : model.via_base ? t(model.boot_cached ? "park_cached" : "park_via_base")
        : id === R2 ? t("r2_ready") : id === NOO8 || id === "n16-kr-v8" || id === LS2 ? t("orin_trial") : "";
      const option = text("option", suffix ? `${label} (${suffix})` : label);
      option.value = id;
      option.disabled = Boolean(locked) || !selectable(model) || (grid8(id) && !live);
      orin.append(option);
    }
    orin.value = orinChoice?.id || "";
    const saveOrin = async () => {
      if (editor.dataset.busy) return;
      if (locked || !choices.some(model => model.id === orin.value && selectable(model))) {
        orin.value = orinChoice?.id || "";
        return;
      }
      if (grid8(orin.value) && (!live || !globalThis.confirm(t(orin.value === R2 ? "r2_confirm" : orin.value === NOO8 ? "grid8_noo" : "grid8_px")))) {
        orin.value = orinChoice?.id || "";
        return;
      }
      orin.disabled = true;
      editor.dataset.busy = "1";
      const saved = await action(orin.value === R2 ? "orin_nx4_r2" : grid8(orin.value) ? "orin_nx4_421" : "orin", orin.value, host);
      delete editor.dataset.busy;
      if (!saved) renderLibrary(library, true, host);
      orin.disabled = false;
    };
    orin.addEventListener("change", saveOrin);

    jetson = modelCard("jetson", t("jetson"), orin,
      orinChoice?.id === "default" ? t("orin_default") : orinChoice?.name || (library.orin_model === PARALLAX ? t("grid8_old") : ""));
    jetson.append(text("p", t(reboot ? rebootMessage(profile) : live ? "park_switch" : "orin_label")));
    if (r2Installed && orinChoice?.id !== R2) jetson.append(text("p", t("r2_pick")));
    if (locked && profile?.park_switch) jetson.append(text("p", t("orin_park_required")));
    const failedRequest = grid8(orinChoice?.id) && profile?.failed === true && !profile.pending_base;
    if (profile?.legacy_official || failedRequest) {
      const notice = text("p", t(profile.legacy_official ? "grid8_reboot" : "grid8_failed"));
      notice.setAttribute("role", "alert");
      jetson.append(notice);
    }
    if (profile?.pending_base || profile?.switch_error) {
      const error = profile.switch_error;
      const notice = text("p", error ? t(Object.hasOwn(EN, error) ? error : "orin_engine_unavailable") : t("park_checking"));
      notice.setAttribute("role", error ? "alert" : "status");
      jetson.append(notice);
    }
    if (grid8(orinChoice?.id) && !selectable(orinChoice) && !locked) jetson.append(text("p", t("grid8_missing")));
    const retiring = legacyWait || [PARALLAX, "parallax407", "parallax420"].includes(profile?.current_id)
      || (["parallax", "parallax407", "parallax420", "legacy_grid8"].includes(host?.orin_nx4_mode) && host.fresh === true);
    if (retiring && !profile?.requested) jetson.append(text("p", t("grid8_old")));
    if (profile?.requested || (retiring && profile?.park_switch)) {
      const previous = choices.find(m => m.id === profile.base);
      const label = previous?.name || t("orin_default");
      const restore = text("button", `${t("parallax_restore")} · ${label}`);
      restore.type = "button";
      restore.className = "btn";
      restore.disabled = !profile.parked;
      restore.addEventListener("click", async () => {
        if (editor.dataset.busy || restore.disabled) return;
        editor.dataset.busy = "1";
        restore.disabled = true;
        const saved = await action("restore_orin", profile.requested_id || profile.current_id || (host?.orin_nx4_mode === "legacy_grid8" ? "parallax407" : PARALLAX), host);
        delete editor.dataset.busy;
        if (!saved) renderLibrary(library, true, host);
      });
      jetson.append(restore);
    }
    const ls2 = choices.find(model => model.id === LS2);
    const retry = ls2?.preparation_error === "orin_warmup_failed" && selectable(ls2);
    if (ls2 && !profile?.requested && !profile?.pending_base && !ls2.via_base && (orinChoice !== ls2 || retry)) {
      const ready = retry ? t("ls2_retry") : t(ls2.stage === "cached" ? "ls2_cached" : "ls2_ready");
      jetson.append(text("p", `${ls2.name} · ${selectable(ls2) ? ready : unavailableReason(ls2)}`));
    }
    // Older servers exposed verification as a separate action.
    if (ls2?.stage === "cached" && !selectable(ls2) && ls2.can_verify === true && orinChoice !== ls2) {
      const verify = text("button", t("ls2_verify"));
      verify.type = "button";
      verify.className = "btn";
      verify.addEventListener("click", async () => {
        if (editor.dataset.busy) return;
        editor.dataset.busy = "1";
        verify.disabled = true;
        await action("verify_ls2", LS2, host);
        delete editor.dataset.busy;
        verify.disabled = false;
      });
      jetson.append(verify);
    }
    if (retry && orinChoice === ls2) {
      const confirm = text("button", t("ls2_confirm"));
      confirm.type = "button";
      confirm.className = "btn";
      confirm.addEventListener("click", saveOrin);
      jetson.append(confirm);
    }
    if (orinChoice?.sha256) {
      const usbOnly = grid8(orinChoice.id) || orinChoice.id === SPRINGBOK || orinChoice.id === LS2;
      const connected = isJetson(host) && !usbBlocked(host) && host.state === "ready" && host.severity !== "error" && host.sha256?.toLowerCase() === orinChoice.sha256;
      const switching = profile?.park_switch && !reboot && (live || !(profile.current || profile.requested));
      const matched = !failedRequest && connected && host.fresh !== false && !host.preparation?.stage && !profile?.pending_base
        && (grid8(orinChoice.id)
          ? profile.current_id === orinChoice.id && peerChoice(library, host)?.id === orinChoice.id
          : profile?.current === false);
      const pending = failedRequest || profile?.legacy_official ? "" : reboot ? t("pending_apply") : switching ? t(matched ? "park_match" : "park_wait")
        : connected || (retry && orinChoice === ls2) ? "" : !selectable(orinChoice) ? unavailableReason(orinChoice) : t("orin_pending");
      jetson.append(text("p", [`${t(usbOnly || switching ? "orin_saved_choice" : "app_pick")}: ${orinChoice.name}`, pending].filter(Boolean).join(" · ")));
      if (switching && !profile.legacy_official && !matched && !locked && !profile.pending_base && selectable(orinChoice) && !(retry && orinChoice === ls2)
          && isJetson(host) && host.state === "ready" && host.severity !== "error" && host.fresh !== false && !usbBlocked(host) && !host.preparation?.stage) {
        const resend = text("button", t("park_retry"));
        resend.type = "button";
        resend.className = "btn";
        resend.addEventListener("click", saveOrin);
        jetson.append(resend);
      }
    }
  }
  if (jetson && orinChoice?.id === SPRINGBOK) {
    jetson.append(text("p", [t("springbok_jetson_only"), t("orin_springbok_noo")].join(" ")));
  }
  if (jetson && orinChoice?.id === "n16-kr-t6w5") {
    jetson.append(text("p", `${t("t6w5_jetson_only")} ${t("orin_t6w5_noo")}`));
  }
  if (hostStatus) {
    const status = text("p", "");
    status.className = "model-picker__host";
    updateStatus(status);
    (jetson && isJetson(host) ? jetson : egpu).append(status);
  }
  const picked = library.models.find(m => m.id === library.app_pick?.model);
  if (picked) egpu.append(text("p", `${t(orinChoice?.sha256 ? "app_choice" : "app_pick")}: ${picked.name}${library.app_pick.failed ? ` · ${t("app_pick_failed")}` : ""}`));
  if (library.reboot_required) egpu.append(text("p", t("pending_apply")));
  if (jetson) {
    const grid = metricGrid();
    grid.nooLine = text("p", "");
    grid.nooLine.className = "model-picker__noo";
    grid.nooLine.hidden = true;
    jetson.append(grid.nooLine, grid);
    if (sampled) updateMetrics(grid, host, library.noo_diagnostic);
    editor.append(jetson);
  }
  editor.append(egpu, internalCard, guide);
}
