import { createEffect, createSignal } from 'solid-js';
import { apiJson, supportsFeature, type Capabilities, type ModelSnapshot, type paths } from '@carrot/protocol';

const path = '/api/v1/system/models' satisfies keyof paths;
const refreshMs = 30_000;
export type Accelerator = { kind: 'eGPU' | 'Jetson'; connected: boolean };

// The link has greeted the host in these states. `connecting` still looks for one.
const attached = ['loading', 'updating', 'ready'];
const lost = ['blocked', 'disconnected', 'retrying', 'stopped', 'waiting'];

/** A device remembered from an earlier drive is neither connected nor disconnected. */
export function acceleratorState(data: Pick<ModelSnapshot, 'gpu' | 'jetson_fresh' | 'jetlink'> | undefined): Accelerator | undefined {
  const gpu = data?.gpu;
  // jetson_fresh needs a file list that this branch's link does not ask for.
  const jetson = data?.jetlink?.host === 'jetson' ? data.jetlink : undefined;
  if (jetson?.state === 'ready' && jetson.active === true && gpu?.active !== true) return { kind: 'Jetson', connected: true };
  if (gpu?.connected === true || gpu?.active === true || gpu?.loading === true) return { kind: 'eGPU', connected: true };
  if (jetson && attached.includes(jetson.state)) return { kind: 'Jetson', connected: true };
  if (jetson && lost.includes(jetson.state)) return { kind: 'Jetson', connected: false };
  if (!data?.jetlink && data?.jetson_fresh === true) return { kind: 'Jetson', connected: true };
  if (gpu?.connected === false && gpu.seen === true) return { kind: 'eGPU', connected: false };
}

export function createAccelerator(features: () => Capabilities | undefined) {
  const [state, setState] = createSignal<Accelerator>();
  createEffect(() => supportsFeature(features(), 'get_models'), supported => {
    setState(undefined);
    if (!supported) return;
    let timer: number | undefined;
    let request: AbortController | undefined;
    const pause = () => {
      window.clearTimeout(timer);
      request?.abort();
    };
    async function refresh() {
      pause();
      if (document.hidden) return;
      const { signal } = request = new AbortController();
      let next: Accelerator | undefined;
      try {
        next = acceleratorState(await apiJson('get', path, { signal, timeoutMs: 6000 }));
      } catch { /* An unanswered check leaves the state unknown. */ }
      if (signal.aborted) return;
      setState(previous => previous?.kind === next?.kind && previous?.connected === next?.connected ? previous : next);
      timer = window.setTimeout(refresh, refreshMs);
    }
    void refresh();
    document.addEventListener('visibilitychange', refresh);
    window.addEventListener('online', refresh);
    return () => {
      pause();
      document.removeEventListener('visibilitychange', refresh);
      window.removeEventListener('online', refresh);
    };
  });
  return state;
}
