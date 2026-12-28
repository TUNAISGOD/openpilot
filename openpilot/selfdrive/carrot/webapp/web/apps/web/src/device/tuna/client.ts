import { exchange, HttpError, supportsFeature, type Capabilities } from '@carrot/protocol';
import type { Locale } from '@/shared/lib/shell-copy';
import { texts } from 'virtual:tuna-strings';

/** What the previous web keeps doing for this page. */
export type TunaFeature = 'tuna_models' | 'tuna_update' | 'tuna_upload' | 'tuna_switch';

export const usesTuna = (features: Capabilities | undefined, name: TunaFeature) =>
  supportsFeature(features, name as Parameters<typeof supportsFeature>[1]);

/** Its answer, in its own words. */
export class TunaError extends Error {
  readonly status: number;
  readonly payload: Record<string, unknown> | undefined;
  constructor(status: number, payload?: Record<string, unknown>) {
    super(typeof payload?.error === 'string' && payload.error ? payload.error : 'HTTP ' + status);
    this.status = status;
    this.payload = payload;
  }
}

export function tuna<T>(path: string, options: { body?: object; signal?: AbortSignal; timeoutMs?: number } = {}): Promise<T> {
  return exchange(options.body ? 'post' : 'get', new URL(path, location.origin),
    { timeoutMs: 25_000, ...options }, async response => {
      const payload = await response.json().catch(() => undefined) as Record<string, unknown> | undefined;
      if (!response.ok || payload?.ok === false) {
        // The bridge had no answer to pass on.
        if (response.status === 502 || response.status === 504) throw new HttpError('network');
        // The error has to leave this decoder as it is.
        return new TunaError(response.status, payload) as unknown as T;
      }
      if (!payload) throw new HttpError('invalid');
      return payload as T;
    }).then(value => {
    if (value instanceof TunaError) throw value;
    return value;
  });
}

export const language = (locale: Locale) => locale === 'zh-Hans' ? 'zh' : locale;

export function tunaText(locale: Locale, key: string, fallback: string, values: Record<string, unknown> = {}) {
  const text = texts[language(locale)][key] ?? texts.en[key] ?? fallback;
  return text.replace(/\{(\w+)\}/g, (all, name: string) => name in values ? String(values[name]) : all);
}
