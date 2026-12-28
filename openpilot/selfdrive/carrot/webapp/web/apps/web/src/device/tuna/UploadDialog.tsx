import { createEffect, createSignal, createUniqueId, For, Show } from 'solid-js';
import { Button, Dialog, Radio, Spinner } from '@carrot/ui';
import type { Locale } from '@/shared/lib/shell-copy';
import { LoadingDelay } from '@/shared/ui/loading';
import { downloadLabels } from '../logs/download/labels';
import { fileSize } from '../logs/file-size';
import { labels } from '../logs/labels';
import { uploadLabels } from '../logs/upload/labels';
import type { UploadSource } from '../logs/upload/session';
import '../logs/upload/upload.css';
import { tunaText } from './client';
import { planUpload, startUpload, UploadProblem, type Plan, type Scope } from './uploads';

const scopes: Scope[] = ['default', 'pin', 'all'];

/** What to send, with the three scopes of the page on port 7000. Nothing leaves before Send. */
export function UploadDialog(props: {
  locale: Locale; selection: UploadSource; label?: string; close: () => void; accepted: () => void;
}) {
  const t = () => uploadLabels[props.locale];
  const logs = () => labels[props.locale];
  const files = () => downloadLabels[props.locale];
  const text = (key: string, fallback: string) => tunaText(props.locale, key, fallback);
  const group = createUniqueId();
  const [scope, setScope] = createSignal<Scope>('default');
  const [plan, setPlan] = createSignal<Plan>();
  const [reading, setReading] = createSignal(true);
  const [sending, setSending] = createSignal(false);
  const [problem, setProblem] = createSignal<string>();
  const explain = (reason: unknown) => reason instanceof UploadProblem ? text(reason.message, t().error)
    : reason instanceof Error && reason.message ? t().error + ' (' + reason.message + ')' : t().error;
  const ready = () => !!plan()?.files && !reading() && !sending() && !problem();

  createEffect(() => ({ source: props.selection, scope: scope() }), ({ source, scope }) => {
    const request = new AbortController();
    setReading(true);
    setProblem(undefined);
    setPlan(undefined);
    planUpload(source, scope, request.signal).then(data => {
      if (request.signal.aborted) return;
      setPlan(data);
      setReading(false);
      if (!data.files) setProblem(t().empty);
    }, reason => {
      if (request.signal.aborted) return;
      setReading(false);
      setProblem(explain(reason));
    });
    return () => request.abort();
  });

  async function send() {
    const current = plan();
    if (!current || !ready()) return;
    setSending(true);
    try {
      await startUpload(current);
      props.accepted();
    } catch (reason) {
      setProblem(explain(reason));
      setSending(false);
    }
  }
  const wide = () => plan()?.list.filter(item => item.files.some(file => file.name === 'ecamera.hevc')).length ?? 0;
  const hint = { default: () => t().standardHint, pin: () => 'fcamera + ecamera + qcamera + rlog', all: () => t().allHint };

  return (
    <Dialog open class="log-send" title={t().heading} closeLabel={logs().close} onClose={props.close}
      footer={<>
        <Button onClick={props.close}>{files().cancel}</Button>
        <Button variant="primary" disabled={!ready()} onClick={() => void send()}>
          {scope() === 'pin' ? text('upload_pin_send', 'Send originals') : t().send}
        </Button>
      </>}>
      <Show when={props.label}><strong>{props.label}</strong></Show>
      <p class="cw-supporting-text">{text('upload_scope_help', '')}</p>
      <fieldset class="log-send__scope">
        <legend class="log-send__legend">{t().scope}</legend>
        <For each={scopes}>{value =>
          <Radio name={group} value={value} label={text('upload_scope_' + value, value)} description={hint[value]()}
            checked={scope() === value} disabled={sending()} onChange={() => setScope(value)} />
        }</For>
      </fieldset>
      <Show when={problem()}>{message => <p role="alert">{message()}</p>}</Show>
      <div class="log-send__brief" aria-busy={reading() ? 'true' : undefined}>
        <Show when={!reading()} fallback={
          <LoadingDelay><span role="status"><Spinner size="sm" /> {logs().loading}</span></LoadingDelay>
        }>
          <Show when={plan()?.files ? plan() : undefined}>{data => <>
            <strong class="log-send__summary" role="status">
              {[logs().segments(data().segments.length), files().files(data().files), fileSize(data().bytes, props.locale)].join(' · ')}
            </strong>
            <Show when={data().receiver}>{target =>
              <div data-notice="originals">
                <div class="log-send__server"><span class="log-send__legend">{t().server}</span><bdi dir="ltr">{target()}</bdi></div>
                <p>fcamera × {data().segments.length} · ecamera × {wide()} · qcamera × {data().segments.length} · rlog × {data().segments.length}</p>
                <p>{text('upload_pin_notice', '')}</p>
              </div>
            }</Show>
          </>}</Show>
        </Show>
      </div>
    </Dialog>
  );
}
