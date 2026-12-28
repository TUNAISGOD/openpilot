import { createSignal, onSettled, Show } from 'solid-js';
import { Button, ProgressBar } from '@carrot/ui';
import type { Locale } from '@/shared/lib/shell-copy';
import { fileSize } from '../logs/file-size';
import { labels } from '../logs/labels';
import { uploadLabels } from '../logs/upload/labels';
import { tunaText } from './client';
import { cancelUpload, dismissUpload, resumeUpload, upload, uploading } from './uploads';
import './uploads.css';

/** The transfer of the server on port 7000, above the list until it is dismissed. */
export function UploadStatus(props: { locale: Locale }) {
  const t = () => uploadLabels[props.locale];
  const text = (key: string, fallback: string, values?: Record<string, unknown>) => tunaText(props.locale, key, fallback, values);
  const [failed, setFailed] = createSignal(false);
  const [copied, setCopied] = createSignal(false);
  onSettled(() => { resumeUpload(); });

  const title = () => {
    const job = upload();
    if (!job) return '';
    if (job.lost) return text('upload_unconfirmed', '');
    if (!job.done) return text('upload_phase_' + (job.phase || 'queued'), t().phase.uploading);
    if (job.result?.canceled || job.status === 'canceled') return text('upload_canceled', '');
    const { uploaded = 0, total = job.step_total ?? 0 } = job.result ?? {};
    return job.result?.ok ? text('upload_complete_count', '', { uploaded, total })
      : text('upload_failed_count', '', { uploaded, total });
  };
  const percent = () => {
    const { bytes_current: sent, bytes_total: total, progress } = upload() ?? {};
    return total ? Math.min(100, 100 * (sent ?? 0) / total) : typeof progress === 'number' ? progress : undefined;
  };
  const detail = () => {
    const job = upload();
    if (!job || job.done) return job?.result?.ok ? '' : job?.error ?? job?.result?.message ?? '';
    const parts = [];
    if (job.step_total) parts.push(text('upload_segment_progress', '', { current: Math.min((job.step_current ?? 0) + 1, job.step_total), total: job.step_total }));
    if (job.bytes_total) parts.push(fileSize(job.bytes_current ?? 0, props.locale) + ' / ' + fileSize(job.bytes_total, props.locale));
    return parts.join(' · ');
  };
  async function copy() {
    try {
      await navigator.clipboard.writeText(upload()?.result?.shareText ?? '');
      setCopied(true);
    } catch {
      // A phone over plain HTTP has no clipboard. The text below stays selectable.
      setCopied(false);
    }
  }
  return (
    <Show when={upload()}>
      <section class="tuna-upload" data-tuna="upload" aria-label={t().details}>
        <strong role="status">{title()}</strong>
        <Show when={uploading()}><ProgressBar ariaLabel={t().progress} value={percent()} /></Show>
        <Show when={detail()}>{line => <span class="cw-supporting-text">{line()}</span>}</Show>
        <Show when={upload()?.result?.shareText}>{share => <>
          <pre tabindex="0">{share()}</pre>
          <Button size="sm" onClick={() => void copy()}>{copied() ? t().copied : t().copy}</Button>
        </>}</Show>
        <Show when={failed()}><span role="alert">{t().readError}</span></Show>
        <div class="tuna-upload__actions">
          <Show when={uploading()} fallback={
            <Button size="sm" onClick={() => { if (upload()?.lost) resumeUpload(); else dismissUpload(); }}>
              {upload()?.lost ? labels[props.locale].retry : labels[props.locale].close}</Button>
          }>
            <Button size="sm" disabled={upload()?.phase === 'canceling'}
              onClick={() => { setFailed(false); cancelUpload().catch(() => setFailed(true)); }}>{t().cancel}</Button>
          </Show>
        </div>
      </section>
    </Show>
  );
}
