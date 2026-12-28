import { createSignal } from 'solid-js';
import type { DashcamSegment } from '@carrot/protocol';
import { wholeRoute } from '../logs/snapshot';
import type { UploadSource } from '../logs/upload/session';
import { TunaError, tuna } from './client';

/** default: qcamera and rlog. pin: the originals, to one fixed receiver. all: every file of the folders. */
export type Scope = 'default' | 'pin' | 'all';
export type File = { name: string; size: number };
export type Plan = {
  segments: string[]; scope: Scope; files: number; bytes: number; receiver?: string; list: { segment: string; files: File[] }[];
};
export type UploadJob = {
  id?: string; status?: string; phase?: string; step_current?: number; step_total?: number; progress?: number | null;
  bytes_current?: number; bytes_total?: number; done?: boolean; error?: string;
  result?: { ok?: boolean; uploaded?: number; total?: number; shareText?: string; message?: string; canceled?: boolean } | null;
  /** This page lost contact. The device may still be sending. */
  lost?: boolean;
};

/** The old page also refuses any other receiver for the originals. */
const receiver = 'https://lunabox.myqnapcloud.com:18443';
const original = /^(?:[fe]camera\.hevc|qcamera\.(?:ts|mp4)|rlog(?:\.(?:zst|bz2))?)$/;
const remembered = 'cw-tuna-upload-v1';
const pollMs = 700;
const patience = 60_000;

export class UploadProblem extends Error {}

export function pick(route: string, segments: DashcamSegment[], all: boolean, ids: readonly string[]) {
  const chosen = new Set(ids);
  const suffix = (item: DashcamSegment) => item.segment.slice(route.length + 2);
  return segments.filter(item => chosen.has(suffix(item)) !== all).map(item => item.segment);
}

async function names(source: UploadSource, signal: AbortSignal) {
  if ('recent' in source) {
    const { segments } = await tuna<{ segments?: string[] }>('/api/dashcam/recent?limit=' + source.recent, { signal });
    return Array.isArray(segments) ? segments : [];
  }
  // A selection is stored as "all but these" or "only these", never as a time range.
  return source.all
    ? pick(source.route, await wholeRoute(source.route, signal), true, source.ids)
    : source.ids.map(id => source.route + '--' + id);
}

export function checkOriginals(list: Plan['list']) {
  return list.every(({ files }) => {
    const names = new Set(files.map(file => file.name));
    return names.has('fcamera.hevc') && (names.has('qcamera.ts') || names.has('qcamera.mp4'))
      && ['rlog.zst', 'rlog.bz2', 'rlog'].some(name => names.has(name))
      && files.every(file => original.test(file.name) && file.size > 0);
  });
}

export async function planUpload(source: UploadSource, scope: Scope, signal: AbortSignal): Promise<Plan> {
  const segments = [...new Set(await names(source, signal))];
  if (!segments.length) return { segments, scope, files: 0, bytes: 0, list: [] };
  let summary: { summaries?: { files?: File[] }[]; receiver?: string };
  try {
    summary = scope === 'pin'
      ? await tuna('/api/dashcam/upload/pin-summary', { body: { segments }, signal })
      : await tuna('/api/dashcam/upload/summary', { body: { segments, includeAllFiles: scope === 'all' }, signal });
  } catch (error) {
    if (scope === 'pin' && error instanceof TunaError && /missing or empty (fcamera|qcamera|rlog)/.test(error.message))
      throw new UploadProblem('upload_pin_missing');
    throw error;
  }
  if (!Array.isArray(summary.summaries) || summary.summaries.length !== segments.length
    || (scope === 'pin' && summary.receiver !== receiver)) throw new UploadProblem('upload_summary_unavailable');
  const list = summary.summaries.map((item, i) => ({ segment: segments[i]!, files: item.files ?? [] }));
  if (scope === 'pin' && !checkOriginals(list)) throw new UploadProblem('upload_pin_missing');
  const files = list.flatMap(item => item.files);
  return { segments, scope, list, files: files.length, bytes: files.reduce((sum, file) => sum + (file.size || 0), 0),
    receiver: scope === 'pin' ? receiver : undefined };
}

const [upload, setUpload] = createSignal<UploadJob>();
export { upload };
export const uploading = () => !!upload() && !upload()!.done && !upload()!.lost;
let followed: string | undefined;

function remember(id?: string) {
  try {
    if (id) localStorage.setItem(remembered, id);
    else localStorage.removeItem(remembered);
  } catch { /* Without storage only a reload forgets the transfer. */ }
}

async function follow(id: string) {
  if (followed === id) return;
  followed = id;
  remember(id);
  let heard = Date.now();
  while (followed === id) {
    try {
      const job = await tuna<UploadJob>('/api/dashcam/upload/job?id=' + encodeURIComponent(id), { timeoutMs: 8000 });
      heard = Date.now();
      setUpload({ ...job, id });
      if (job.done) break;
    } catch (error) {
      if (error instanceof TunaError && error.status === 404) {
        remember();
        setUpload(undefined);
        break;
      }
      // A slow phone link is no reason to forget a transfer that the device goes on with.
      if (Date.now() - heard > patience) {
        setUpload(last => ({ ...last, lost: true }));
        followed = undefined;
        return;
      }
    }
    await new Promise(resolve => setTimeout(resolve, pollMs));
  }
  if (followed === id) followed = undefined;
}

export async function startUpload(plan: Plan) {
  const body = plan.scope === 'pin' ? { segments: plan.segments }
    : { segments: plan.segments, includeAllFiles: plan.scope === 'all' };
  let id: string | undefined;
  try {
    id = (await tuna<{ job_id?: string }>(plan.scope === 'pin' ? '/api/dashcam/upload/pin-start' : '/api/dashcam/upload/start', { body })).job_id;
  } catch (error) {
    // Only one transfer runs at a time. Show that one instead.
    const payload = error instanceof TunaError ? error.payload : undefined;
    const job = payload?.job as { id?: string } | undefined;
    id = (payload?.job_id as string | undefined) ?? job?.id;
    if (!id) throw error;
    void follow(id);
    throw new UploadProblem('upload_already_running');
  }
  if (!id) throw new UploadProblem('upload_summary_unavailable');
  setUpload({ id, phase: 'queued', step_current: 0, step_total: plan.segments.length });
  void follow(id);
}

export function resumeUpload() {
  let id: string | null = null;
  try { id = localStorage.getItem(remembered); } catch { /* Nothing to resume. */ }
  const lost = upload()?.lost ? upload()?.id : undefined;
  if (lost ?? id) void follow((lost ?? id)!);
}

export async function cancelUpload() {
  const id = upload()?.id;
  if (id) setUpload({ ...await tuna<UploadJob>('/api/dashcam/upload/cancel', { body: { id } }), id });
}

export function dismissUpload() {
  if (uploading()) return;
  remember();
  setUpload(undefined);
}
