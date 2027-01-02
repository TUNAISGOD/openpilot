import { createSignal, onSettled } from 'solid-js';
import { navigationInput, navigationPreview, type MapGuidance, type NooInput } from '@carrot/protocol';
import { createFollow } from './follow';

const reasons = ['waiting', 'offroad', 'route', 'position', 'instruction', 'tiles', 'slow', 'stale',
  // The stock navigation's own route on a TUNA device.
  'route_position', 'route_match', 'route_recheck', 'route_recalculating', 'unavailable'] as const;
export type PreviewReason = Exclude<typeof reasons[number], 'unavailable'> | 'mapUnavailable' | 'mapError';

// These say nothing about the frame already on screen. Keep it until it expires.
const passing: readonly PreviewReason[] = ['waiting', 'slow', 'mapError'];

/** Polls the device map while the owner is on screen and the page is visible. */
export function createPreview(intervalMs: number) {
  const [reason, setReason] = createSignal<PreviewReason>('waiting');
  const [url, setUrl] = createSignal<string>();
  const [moving, setMoving] = createSignal(false);
  const [guidance, setGuidance] = createSignal<MapGuidance>();
  const [input, setInput] = createSignal<NooInput>();
  let follow: ReturnType<typeof createFollow>;
  const attach = (canvas: HTMLCanvasElement) => { follow = createFollow(canvas); };
  const visible = () => moving() || !!url();
  let grace: number | undefined;
  let current: string | undefined;
  let latest: PreviewReason = 'stale';
  let expiry: number | undefined;

  function clear(status: PreviewReason) {
    clearTimeout(expiry);
    clearTimeout(grace);
    grace = undefined;
    follow?.clear();
    setMoving(false);
    setGuidance(undefined);
    if (current) URL.revokeObjectURL(current);
    current = undefined;
    setUrl(undefined);
    setReason(status);
  }

  function show(image: Blob | undefined, info: MapGuidance | undefined, ttl: number) {
    clearTimeout(expiry);
    clearTimeout(grace);
    grace = undefined;
    const previous = current;
    if (image) follow?.clear();
    current = image && URL.createObjectURL(image);
    setMoving(!image);
    setUrl(current);
    setGuidance(info);
    if (previous) URL.revokeObjectURL(previous);
    latest = 'stale';
    expiry = window.setTimeout(() => clear(latest), ttl);
  }

  function report(status: PreviewReason) {
    latest = status;
    if ((status === 'route_match' || (status === 'tiles' && moving())) && visible()) {
      // One matching cycle may straddle an atomic frame replacement. Keep
      // the surface mounted, drop stale guidance and never extend its lease.
      if (grace === undefined) {
        follow?.roadsOnly();
        setGuidance(undefined);
        setInput(undefined);
        grace = window.setTimeout(() => clear(latest), 900);
      }
      return;
    }
    if (!visible() || !passing.includes(status)) clear(status);
  }

  onSettled(() => {
    let session: AbortController | undefined;
    let timer: number | undefined;
    let staticRetry = false;
    let inputTimer: number | undefined;
    let inputExpiry: number | undefined;
    async function pollInput(signal: AbortSignal) {
      const started = performance.now();
      let delay = 1000;
      try {
        const next = await navigationInput(signal);
        if (signal.aborted) return;
        clearTimeout(inputExpiry);
        if (next === null) {
          setInput(undefined);
          return;
        }
        const remaining = (next?.ttl ?? 0) - (performance.now() - started);
        if (grace !== undefined) {
          setInput(undefined);
          delay = 60;
        } else if (next?.state === 'model' || next?.state === 'stock') {
          setInput(remaining > 0 ? next.state : 'waiting');
          if (remaining > 0) inputExpiry = window.setTimeout(() => setInput('waiting'), remaining);
          delay = 60;
        } else {
          setInput(next?.state);
          if (next) delay = 150;
        }
      } catch {
        if (signal.aborted) return;
        clearTimeout(inputExpiry);
        setInput(undefined);
      }
      inputTimer = window.setTimeout(() => void pollInput(signal), delay);
    }
    async function poll(signal: AbortSignal) {
      try {
        const started = performance.now();
        const { status, image, frame, guidance } = await navigationPreview(signal, staticRetry ? undefined : follow?.id());
        staticRetry = false;
        if (signal.aborted) return;
        if (status === 'ready' && frame && follow) {
          const ttl = await follow.show(frame, started, signal);
          if (signal.aborted) return;
          if (ttl === 'unchanged') setGuidance(guidance);
          else if (ttl !== undefined) show(undefined, guidance, ttl);
        } else if (status === 'ready' && image) show(image, guidance, 2000);
        else {
          const reason = reasons.find(reason => reason === status) ?? 'mapError';
          // The labels already use the plain word for the place search.
          report(reason === 'unavailable' ? 'mapUnavailable' : reason);
        }
      } catch {
        if (signal.aborted) return;
        staticRetry = !!follow;
        report('mapError');
      }
      timer = window.setTimeout(() => void poll(signal), moving() || grace !== undefined ? 160 : intervalMs);
    }

    function stop() {
      session?.abort();
      session = undefined;
      clearTimeout(timer);
      clearTimeout(inputTimer);
      clearTimeout(inputExpiry);
      setInput(undefined);
      clear('waiting');
    }

    function resume() {
      if (document.hidden) return stop();
      if (session) return;
      session = new AbortController();
      void poll(session.signal);
      void pollInput(session.signal);
    }

    document.addEventListener('visibilitychange', resume);
    window.addEventListener('pagehide', stop);
    window.addEventListener('pageshow', resume);
    resume();
    return () => {
      document.removeEventListener('visibilitychange', resume);
      window.removeEventListener('pagehide', stop);
      window.removeEventListener('pageshow', resume);
      stop();
    };
  });

  /** The browser could not decode the frame it was given. */
  const reject = (src: string) => { if (src === current) clear('mapError'); };
  return { url, reason, reject, attach, visible, moving, guidance, input };
}

export type Preview = ReturnType<typeof createPreview>;
