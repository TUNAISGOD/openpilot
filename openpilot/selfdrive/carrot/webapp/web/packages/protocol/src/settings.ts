import type { components, paths } from './schema.ts';
import { apiJson, HttpError } from './http.ts';

const path = '/api/v1/settings/value' satisfies keyof paths;
type Patch = components['schemas']['SettingPatch'];
type Receipt = components['schemas']['SavedSetting'];

async function writeSetting(patch: Patch): Promise<Receipt> {
  const options = { body: patch, timeoutMs: 15_000 };
  try {
    return await apiJson('patch', path, options);
  } catch (error) {
    // Some proxies reject PATCH. The same expected_version prevents a second
    // write if the first request reached the device but its reply was lost.
    if (error instanceof HttpError && (error.kind === 'network'
      || error.status === 405 || error.status === 501 || error.status === 502)) {
      return apiJson('post', path, options);
    }
    throw error;
  }
}

/** The caller must refresh the snapshot even when the response is lost. */
export async function updateSetting(patch: Patch): Promise<Receipt | 'conflict' | 'failed' | 'unknown'> {
  const change = { ...patch };
  try {
    const saved = await writeSetting(change);
    if (saved.name !== change.name || saved.value !== change.value || typeof saved.version !== 'string'
      || !saved.version || saved.version === change.expected_version || typeof saved.history_failed !== 'boolean') return 'unknown';
    return saved;
  } catch (error) {
    if (error instanceof HttpError) {
      if (error.status === 409) return 'conflict';
      if (error.status === 400 || error.status === 403) return 'failed';
    }
    return 'unknown';
  }
}
