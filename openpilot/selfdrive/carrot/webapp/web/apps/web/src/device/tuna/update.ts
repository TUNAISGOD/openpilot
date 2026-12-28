import type { GitResult } from '@carrot/protocol';
import type { Selection } from '../update/source';
import { outcome, runTool, startPull, waits, type Tool } from './jobs';

/** The same change as a job of the server on port 7000. It stages the files for the next boot. */
export function toolFor(selection: Selection): Tool {
  const { action, target } = selection;
  const name = selection.name ?? '';
  switch (action) {
    case 'install': return { action: 'git_pull', jetson_update: true };
    // The branch stays checked out, so the next Git Pull still knows where to go.
    case 'restore': return { action: 'git_reset', mode: 'hard', target };
    case 'resume': return { action: 'git_checkout', kind: 'local', name, branch: name };
    case 'switch': {
      const remote = name.split('/')[0]!;
      return { action: 'git_checkout', kind: 'remote', name, remote, branch: name.slice(remote.length + 1) };
    }
  }
}

export async function applyWithTuna(selection: Selection): Promise<Pick<GitResult, 'outcome'> & { staged: boolean }> {
  const job = selection.action === 'install' ? await startPull() : await runTool(toolFor(selection));
  return { outcome: outcome(job), staged: waits(job) };
}

/** Undefined if it was saved. */
export async function saveRemoteWithTuna(name: string, url: string) {
  const job = await runTool({ action: 'git_remote_add', name, url });
  return outcome(job) === 'applied' ? undefined : job?.result?.error ?? job?.error ?? 'unknown';
}
