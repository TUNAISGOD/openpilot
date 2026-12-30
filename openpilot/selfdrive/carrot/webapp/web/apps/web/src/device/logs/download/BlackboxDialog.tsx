import { createSignal, onCleanup, onSettled, Show } from 'solid-js';
import { apiJson, downloadBlackbox, HttpError, type BlackboxDownload } from '@carrot/protocol';
import { Button, Dialog, SelectField, Spinner } from '@carrot/ui';
import type { Locale } from '@/shared/lib/shell-copy';
import { labels } from '../labels';
import { downloadLabels } from './labels';

type Camera = BlackboxDownload['camera'];
type Corner = BlackboxDownload['corner'];
const corners: Corner[] = ['bottom_right', 'top_right', 'top_left'];

export function BlackboxDialog(props: {
  locale: Locale; segment: string; back: () => void; close: () => void; saved: () => void;
}) {
  const t = () => downloadLabels[props.locale];
  const request = new AbortController();
  const { signal } = request;
  const [available, setAvailable] = createSignal<Camera[]>();
  const [camera, setCamera] = createSignal<Camera>('fcamera');
  const [corner, setCorner] = createSignal<Corner>('bottom_right');
  const [busy, setBusy] = createSignal(false);
  const [error, setError] = createSignal<'error' | 'parked' | 'busy' | 'clock' | 'failed' | 'noCamera'>();
  const [file, setFile] = createSignal<{ name: string; url: string }>();
  let url: string | undefined;
  let saving = false;
  onCleanup(() => {
    request.abort();
    // Let the browser take the download before the dialog relinquishes its object URL.
    if (url) {
      const objectUrl = url;
      if (saving) window.setTimeout(() => URL.revokeObjectURL(objectUrl), 30_000);
      else URL.revokeObjectURL(objectUrl);
    }
  });

  // A catalog kind can also be MP4 or TS. Only offer the original HEVC camera streams.
  onSettled(() => {
    void apiJson('get', '/api/v1/logs/segments/{segment}/sources', { path: { segment: props.segment }, signal })
      .then(data => {
        if (signal.aborted) return;
        const cameras: Camera[] = [];
        for (const name of ['fcamera', 'ecamera'] as const) {
          if (data.segment === props.segment && data.files.some(f => f.format === 'hevc' && f.name === name + '.hevc'))
            cameras.push(name);
        }
        if (cameras.length) setCamera(cameras[0]);
        else setError('noCamera');
        setAvailable(cameras);
      }).catch(() => { if (!signal.aborted) setError('error'); });
  });

  async function convert() {
    if (busy() || file() || !available()?.includes(camera())) return;
    setError(undefined);
    setBusy(true);
    try {
      const { blob, name } = await downloadBlackbox(props.segment, { camera: camera(), corner: corner() }, signal);
      if (signal.aborted) return;
      url = URL.createObjectURL(blob);
      setFile({ name, url });
    } catch (err) {
      const status = err instanceof HttpError ? err.status : undefined;
      if (!signal.aborted) setError(status === 409 ? 'parked' : status === 429 ? 'busy' : status === 422 ? 'clock' : 'failed');
    } finally {
      if (!signal.aborted) setBusy(false);
    }
  }

  const locked = () => busy() || !!file();
  return (
    <Dialog open class="log-download" title={t().blackbox} closeLabel={labels[props.locale].close} onClose={props.close}
      footer={<>
        <Button onClick={props.back}>{busy() ? t().cancel : t().back}</Button>
        <Show when={file()} fallback={
          <Button variant="primary" onClick={convert} disabled={busy() || !available()?.length}>{t().convert}</Button>
        }>{item =>
          <a class="cw-btn cw-btn--primary" href={item().url} download={item().name}
            onClick={() => { saving = true; props.saved(); }}>{t().ready}</a>
        }</Show>
      </>}>
      <p class="cw-supporting-text">{t().explain}</p>
      <Show when={available()?.length}>
        <fieldset class="log-download__scope">
          <legend>{t().camera}</legend>
          <SelectField label={t().camera} value={camera()} disabled={locked()}
            options={available()!.map(value => ({ value, label: t()[value] }))}
            onChange={v => { setCamera(v as Camera); setError(undefined); }} />
        </fieldset>
        <fieldset class="log-download__scope">
          <legend>{t().position}</legend>
          <SelectField label={t().position} value={corner()} disabled={locked()}
            options={corners.map(value => ({ value, label: t()[value] }))}
            onChange={v => setCorner(v as Corner)} />
        </fieldset>
      </Show>
      <Show when={busy() || (!available() && !error())}>
        <p role="status"><Spinner size="sm" /> {busy() ? t().working : labels[props.locale].loading}</p>
      </Show>
      <Show when={error()}>{key => <p role="alert">{t()[key()]}</p>}</Show>
      <Show when={file()}>{item => <p role="status" class="cw-supporting-text">{item().name}</p>}</Show>
    </Dialog>
  );
}
