import type { CameraPose, FollowFrame, MapPoint } from '@carrot/protocol';

const mix = (a: number, b: number, t: number) => a + (b - a) * t;
const normalize = (angle: number) => ((angle % 360) + 360) % 360;
const delta = (a: number, b: number) => normalize(b - a + 180) - 180;

export function interpolate(a: CameraPose, b: CameraPose, t: number): CameraPose {
  return {
    position: [mix(a.position[0], b.position[0], t), mix(a.position[1], b.position[1], t)],
    view: mix(a.view, b.view, t),
    bearing: normalize(a.bearing + delta(a.bearing, b.bearing) * t),
  };
}

export function transition(last: FollowFrame, camera: CameraPose, next: FollowFrame) {
  let from = camera;
  if (last.id !== next.id) {
    // The server gives the old origin in the new road layer's coordinates.
    if (next.previous?.[0] !== last.id) return;
    const [, offset, scale] = next.previous;
    const position = camera.position.map((p, i) => p * scale + offset[i]) as MapPoint;
    from = { ...camera, position };
  }
  const gap = (next.at - last.at) * 1000;
  const jump = Math.hypot(from.position[0] - next.position[0], from.position[1] - next.position[1]);
  if (gap <= 0 || gap > 1500 || jump >= 45 || Math.abs(delta(from.bearing, next.bearing)) >= 120) return;
  return { from, duration: Math.min(320, gap) };
}

async function background(png: string) {
  const bytes = Uint8Array.from(atob(png), c => c.charCodeAt(0));
  const url = URL.createObjectURL(new Blob([bytes], { type: 'image/png' }));
  try {
    const image = new Image();
    image.src = url;
    await image.decode();
    return image;
  } finally {
    URL.revokeObjectURL(url);
  }
}

/** Keep the road layer until a replacement is decoded. No extrapolation. */
export function createFollow(canvas: HTMLCanvasElement) {
  const context = canvas.getContext('2d', { alpha: false });
  if (!context || !globalThis.requestAnimationFrame) return;
  const ctx = context;
  const n = canvas.width = canvas.height = 512;
  let layer: HTMLImageElement | undefined;
  let last: FollowFrame | undefined;
  let camera: CameraPose | undefined;
  let raf = 0;
  let generation = 0;
  let buffered = false;

  function draw(frame: FollowFrame, pose: CameraPose, roadsOnly = false) {
    if (!layer) return;
    const [x, y] = pose.position;
    ctx.save();
    ctx.fillStyle = 'black';
    ctx.fillRect(0, 0, n, n);
    ctx.translate(n / 2, n * frame.ego);
    ctx.save();
    ctx.rotate(-pose.bearing * Math.PI / 180);
    ctx.scale(n / pose.view, n / pose.view);
    ctx.translate(-x, -y);
    const w = frame.width;
    ctx.drawImage(layer, -w / 2, -w / 2, w, w);
    if (!roadsOnly && frame.route.length > 1) {
      ctx.lineCap = ctx.lineJoin = 'round';
      ctx.lineWidth = 5 * pose.view / 256;
      ctx.strokeStyle = 'lightskyblue';
      ctx.beginPath();
      for (const [east, south] of frame.route) ctx.lineTo(east, south);
      ctx.stroke();
    }
    ctx.restore();
    if (!roadsOnly) {
      ctx.beginPath();
      ctx.moveTo(0, -16);
      ctx.lineTo(12, 12);
      ctx.lineTo(0, 7);
      ctx.lineTo(-12, 12);
      ctx.closePath();
      ctx.lineWidth = 3;
      ctx.strokeStyle = 'black';
      ctx.stroke();
      ctx.fillStyle = 'white';
      ctx.fill();
    }
    ctx.restore();
  }

  return {
    id: () => last?.id ?? '',
    clear() {
      generation++;
      cancelAnimationFrame(raf);
      layer = last = camera = undefined;
      buffered = false;
    },
    roadsOnly() {
      if (!last || !camera || buffered) return;
      cancelAnimationFrame(raf);
      draw(last, camera, true);
      buffered = true;
    },
    async show(frame: FollowFrame, started: number, signal: AbortSignal) {
      const ticket = generation;
      const next = last?.id === frame.id ? layer : frame.png && await background(frame.png);
      if (ticket !== generation || signal.aborted || document.hidden) return;
      if (!next) throw new Error('Missing map background');
      const now = performance.now();
      const remaining = started + frame.ttl - now;
      if (remaining <= 0 || (last && frame.at < last.at)) return;
      // A badge update may reuse the current raster. Keep its original
      // deadline and any interpolation already in progress.
      if (last && last.id === frame.id && last.at === frame.at && !buffered) return 'unchanged' as const;
      const move = last && camera && transition(last, camera, frame);
      cancelAnimationFrame(raf);
      layer = next;
      last = frame;
      buffered = false;
      function tick(time: number) {
        const t = move ? Math.min(1, Math.max(0, (time - now) / move.duration)) : 1;
        camera = move && t < 1 ? interpolate(move.from, frame, t) : frame;
        draw(frame, camera);
        if (t < 1) raf = requestAnimationFrame(tick);
      }
      tick(now);
      return remaining;
    },
  };
}
