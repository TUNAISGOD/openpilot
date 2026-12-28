import { createSignal } from 'solid-js';
import type { GitOutcome } from '@carrot/protocol';
import { TunaError, tuna } from './client';

const pollMs = 320;
/** The old page gives up after one lost answer. A phone hotspot loses more than that. */
const patience = 30_000;

export type ToolResult = {
  ok?: boolean; error?: string; error_code?: string; out?: string; reboot_required?: boolean; staged?: boolean;
  jetson_update?: string; jetson_pending?: boolean; comma_offline?: boolean;
};
export type ToolJob = {
  id: string; action: string; status: string; done: boolean; error?: string; message?: string; log?: string;
  created_at?: number; result?: ToolResult | null; comma_update?: unknown; jetson_progress?: unknown;
};
export type Tool = { action: 'git_pull' | 'git_checkout' | 'git_reset' | 'git_remote_add' } & Record<string, unknown>;
export type Pull = Partial<ToolJob> & { disconnected?: boolean };

const wait = (ms: number) => new Promise(resolve => setTimeout(resolve, ms));

/** Follows one job to its end. Undefined when the other server stopped answering. */
async function follow(id: string, seen?: (job: ToolJob) => void) {
  let heard = Date.now();
  while (true) {
    try {
      const job = await tuna<ToolJob>('/api/tools/job?id=' + encodeURIComponent(id), { timeoutMs: 8000 });
      heard = Date.now();
      seen?.(job);
      if (job.done) return job;
    } catch (error) {
      if (error instanceof TunaError && error.status === 404) return;
      if (Date.now() - heard > patience) return;
    }
    await wait(pollMs);
  }
}

export async function runTool(tool: Tool, seen?: (job: ToolJob) => void) {
  const { job_id } = await tuna<{ job_id: string }>('/api/tools/start', { body: tool });
  return follow(job_id, seen);
}

/** Verified and downloaded, but the running files only change at the next boot. */
export const waits = (job: ToolJob | undefined) => outcome(job) === 'applied' && !!(job?.result?.staged || job?.result?.reboot_required);

/** A lost job is not a failed one. */
export function outcome(job: ToolJob | undefined): GitOutcome {
  if (!job) return 'unknown';
  const result = job.result ?? {};
  if (result.ok && job.status !== 'failed') return result.comma_offline ? 'offline' : 'applied';
  const text = [result.error_code, result.error, job.error, result.out].join(' ').toLowerCase();
  if (/no space|disk full|enospc/.test(text)) return 'no_space';
  if (/resolve host|could not read from remote|network|unable to access|timed? ?out|offline/.test(text)) return 'offline';
  if (/diverg|non-fast-forward/.test(text)) return 'diverged';
  if (/local changes|would be overwritten|dirty/.test(text)) return 'dirty';
  if (/index\.lock|another git|busy/.test(text)) return 'busy';
  return 'failed';
}

// The pull goes on without this page, and any screen of it can show how far it is.
const [pull, setPull] = createSignal<Pull>();
export { pull };
let running: Promise<ToolJob | undefined> | undefined;

export const pulling = () => !!pull() && !pull()!.done && !pull()!.disconnected;

function track(job: Promise<ToolJob | undefined>) {
  running = job.then(done => {
    if (!done) setPull(last => ({ ...last, disconnected: true }));
    return done;
  }, error => {
    // The pull was refused or its answer was lost before there was a job.
    setPull(undefined);
    throw error;
  }).finally(() => { running = undefined; });
  return running;
}

/** Updates the comma and the Jetson. A second press joins the pull that is already running. */
export function startPull() {
  if (running) return running;
  setPull({});
  return track(runTool({ action: 'git_pull', jetson_update: true }, job => setPull(job)));
}

/** Finds a pull that was started by the old page, by the automatic update or before a reload. */
export async function resumePull() {
  if (running) return;
  const { jobs } = await tuna<{ jobs: ToolJob[] }>('/api/tools/jobs');
  const job = jobs.filter(item => item.action === 'git_pull' && !item.done)
    .sort((a, b) => (b.created_at ?? 0) - (a.created_at ?? 0))[0];
  if (!job || running) return;
  setPull(job);
  await track(follow(job.id, next => setPull(next)));
}
