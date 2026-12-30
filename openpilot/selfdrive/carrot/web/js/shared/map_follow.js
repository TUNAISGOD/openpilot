// Shared by Carrot Vision and the navigation page. Animate only between
// measured poses. Route selection and validity stay with mapsd.
(() => {
  "use strict";
  const MAX_INTERPOLATION_GAP_MS = 1500;
  const MAX_INTERPOLATED_TURN_DEGREES = 120;
  const point = (p) => Array.isArray(p) && p.length === 2 && p.every(Number.isFinite);
  const mix = (a,b,t) => a+(b-a)*t;
  const normalizeBearing = (bearing) => ((bearing % 360) + 360) % 360;
  const bearingDelta = (from, to) => normalizeBearing(to - from + 180) - 180;
  const pose = (a,b,t) => ({
    position: a.position.map((v,i) => mix(v,b.position[i],t)),
    bearing: normalizeBearing(a.bearing + bearingDelta(a.bearing, b.bearing) * t),
    view: mix(a.view,b.view,t),
  });

  function guidanceText(info) {
    if (!info) return "";
    const lang = globalThis.localStorage?.getItem("language") || document.documentElement?.lang || globalThis.navigator?.language || "ko";
    const text = (ko, en, zh) => lang.startsWith("zh") ? zh : lang.startsWith("ko") ? ko : en;
    if (info.status === "route_wait") return text("경로 대기 중", "Waiting for route", "正在等待路线");
    if (info.status === "route_match") return text("경로 확인 중", "Checking route", "正在确认路线");
    if (info.status === "last_fix") return text("마지막 위치", "Last position", "最后位置");
    const badge = info.noo ? "NOO" : "";
    const left = info.direction === "left";
    const meters = info.distance_m;
    const action = {
      turn: left ? text("좌회전", "Turn left", "左转") : text("우회전", "Turn right", "右转"),
      exit: left ? text("좌측 진출", "Exit left", "左侧驶出") : text("우측 진출", "Exit right", "右侧驶出"),
      ramp: text("램프 주행", "On ramp", "匝道行驶"),
      merge: text("합류", "Merge", "汇入"),
      ahead: text("직진", "Ahead", "直行"),
    }[info.maneuver];
    if (!action || (!info.confirmed && info.maneuver !== "ahead")) return badge;
    const distance = info.maneuver === "ramp" || !Number.isFinite(meters) ? "" :
      meters >= 1000 ? (meters / 1000).toFixed(1) + "km" : Math.ceil(meters / 10) * 10 + "m";
    return [badge, action, distance].filter(Boolean).join(" ");
  }

  function create(img, expired) {
    if (!globalThis.requestAnimationFrame || !globalThis.Image || !img?.parentElement) return null;
    const canvas = document.createElement("canvas");
    const ctx = canvas.getContext?.("2d", {alpha:false});
    if (!ctx) return null;
    const n = canvas.width = canvas.height = 512;
    canvas.hidden = true;
    canvas.style.cssText = "position:absolute;inset:0;width:100%;height:100%;object-fit:contain;background:black;pointer-events:none";
    img.parentElement.style.position = "relative";
    img.parentElement.append(canvas);
    let layer, last, camera, expiry, raf, grace, version = 0;

    let still;
    function showStill(header) {
      let label;
      try { label = guidanceText(JSON.parse(header)); } catch { return; }
      if (!label) return;
      if (!still) {
        still = document.createElement("span");
        still.style.cssText = "position:absolute;left:50%;bottom:6%;transform:translateX(-50%);padding:6px 12px;border-radius:12px;color:white;background:#111e;white-space:nowrap;pointer-events:none";
        img.parentElement.append(still);
      }
      still.textContent = label;
      still.hidden = false;
    }

    function clear() {
      if (still) still.hidden = true;
      version++;
      cancelAnimationFrame(raf);
      clearTimeout(expiry);
      clearTimeout(grace);
      grace = undefined;
      canvas.hidden = true;
      camera = last = layer = null;
    }

    function draw(frame, p, roadsOnly = false) {
      const [x,y] = p.position, w = frame.width;
      ctx.save();
      ctx.fillStyle = "#000";
      ctx.fillRect(0,0,n,n);
      ctx.translate(n/2,n*frame.ego);
      ctx.save();
      // Backdrops have east at canvas +x and north at -y.
      ctx.rotate(-p.bearing*Math.PI/180);
      ctx.scale(n/p.view,n/p.view);
      ctx.translate(-x,-y);
      ctx.drawImage(layer,-w/2,-w/2,w,w);
      if (!roadsOnly && frame.route.length > 1) {
        ctx.lineCap = ctx.lineJoin = "round";
        ctx.lineWidth = 5*p.view/256;
        ctx.strokeStyle = "#808080";
        ctx.beginPath();
        for (const pt of frame.route) ctx.lineTo(pt[0],pt[1]);
        ctx.stroke();
      }
      ctx.restore();
      if (roadsOnly) {
        ctx.restore();
        return;
      }
      ctx.beginPath();
      ctx.moveTo(0,-14); ctx.lineTo(11,11); ctx.lineTo(0,6); ctx.lineTo(-11,11); ctx.closePath();
      ctx.lineWidth = 3; ctx.strokeStyle = "#111"; ctx.stroke();
      ctx.fillStyle = "#fff"; ctx.fill();
      ctx.restore();
      if (frame.label) {
        ctx.font = "bold 24px sans-serif";
        ctx.textAlign = "center";
        ctx.textBaseline = "middle";
        const w = ctx.measureText(frame.label).width + 26;
        ctx.fillStyle = "rgba(0,0,0,.88)";
        ctx.fillRect((n-w)/2,n-62,w,42);
        ctx.fillStyle = "#fff";
        ctx.fillText(frame.label,n/2,n-40);
      }
    }

    async function show(frame, started, current) {
      const ticket = ++version;
      if (typeof frame.id !== "string" || !point(frame.position) || !Array.isArray(frame.route)
          || !frame.route.every(point) || ![frame.bearing,frame.width,frame.view,frame.ego,frame.at,frame.ttl].every(Number.isFinite)
          || frame.view <= 0 || frame.width <= 0 || frame.ttl > 2000 || frame.ego < 0 || frame.ego > 1) {
        throw new Error("Invalid map frame");
      }
      frame = {...frame, bearing: normalizeBearing(frame.bearing),
        label: frame.guidance ? guidanceText(frame.guidance) : frame.label};
      const changed = !layer || last?.id !== frame.id;
      let next = layer;
      if (changed) {
        if (!frame.png) throw new Error("Missing road layer");
        next = new Image();
        next.src = "data:image/png;base64," + frame.png;
        await next.decode();
      }
      if (version !== ticket || !current() || document.hidden) return false;
      const now = performance.now();
      const remaining = started + frame.ttl - now;
      if (remaining <= 0) throw new Error("Map frame expired");
      if (!changed && frame.at < last.at) return false;
      if (!changed && frame.at === last.at && grace === undefined) {
        // A model switch can change the badge without a new camera pose.
        // Keep the original expiry and let any ongoing animation use it too.
        if (last.label !== frame.label) {
          last.label = frame.label;
          canvas.setAttribute("aria-label", last.label || img.alt || "Map");
          draw(last, camera);
        }
        return true;
      }
      cancelAnimationFrame(raf);
      clearTimeout(expiry);
      clearTimeout(grace);
      grace = undefined;
      let from = changed ? null : camera;
      const [previousId,offset,scale] = frame.previous || [];
      if (changed && last && camera && previousId === last.id && point(offset) && Number.isFinite(scale)) {
        from = {...camera,position:camera.position.map((p,i)=>p*scale+offset[i])};
      }
      const delay = from ? (frame.at-last.at)*1000 : 0;
      const jump = from && Math.hypot(from.position[0]-frame.position[0],from.position[1]-frame.position[1]);
      // Car GPS can update once a second. A discontinuity has no measured
      // intermediate headings, so show the new pose directly.
      const duration = from && delay > 0 && delay <= MAX_INTERPOLATION_GAP_MS && jump < 45
        && Math.abs(bearingDelta(from.bearing, frame.bearing)) < MAX_INTERPOLATED_TURN_DEGREES
        ? Math.min(320, delay) : 0;
      layer = next;
      last = frame;
      if (still) still.hidden = true;
      canvas.hidden = false;
      canvas.setAttribute("aria-label", frame.label || img.alt || "Map");
      canvas.dataset.matchReason = frame.reason || "";
      const tick = (time) => {
        const t = duration ? Math.min(1,Math.max(0,(time-now)/duration)) : 1;
        camera = t === 1 ? frame : pose(from,frame,t);
        draw(frame,camera);
        if (t < 1) raf = requestAnimationFrame(tick);
      };
      tick(now);
      expiry = setTimeout(() => { clear(); expired(); }, remaining);
      return true;
    }
    return {
      // Keep only roads for one matching cycle. Never extend the frame TTL.
      roadsOnly() {
        if (!layer || !camera || !last) return false;
        if (grace === undefined) {
          cancelAnimationFrame(raf);
          draw(last,camera,true);
          canvas.setAttribute("aria-label",img.alt || "Map");
          canvas.dataset.matchReason = "route_match";
          grace = setTimeout(() => { clear(); expired(); },400);
        }
        return true;
      },
      url: () => "/api/navigation/map.png?follow=1&bg=" + encodeURIComponent(last?.id || ""),
      active: () => !canvas.hidden, clear, show, showStill,
    };
  }

  globalThis.CarrotMapFollow = Object.freeze({create,pose,guidanceText});
})();
