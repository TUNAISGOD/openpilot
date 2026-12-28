import { createSignal, Show } from 'solid-js';
import type { Capabilities } from '@carrot/protocol';
import type { Locale } from '@/shared/lib/shell-copy';
import { SystemActionRow } from '@/shared/ui/system-row';
import { ConfirmDialog } from '../confirm';
import { usesTuna } from './client';
import { webSwitchLabels } from './switch-labels';

const answers = () => fetch('/api/tools/jobs', { cache: 'no-store', signal: AbortSignal.timeout(5_000) })
  .then(response => response.ok, () => false);

/** The previous web, in this browser only. Its tools page has the way back. */
export function WebSwitch(props: { locale: Locale; features: Capabilities | undefined; failed: (message: string) => void }) {
  const [open, setOpen] = createSignal(false);
  const t = () => webSwitchLabels[props.locale];
  const change = async () => {
    setOpen(false);
    if (await answers()) location.assign('/?web=old');
    else props.failed(t().unavailable);
  };
  return (
    <Show when={usesTuna(props.features, 'tuna_switch')}>
      <SystemActionRow class="tuna-web-switch" title={t().title} detail={t().detail} onClick={() => setOpen(true)} />
      <Show when={open()}>
        <ConfirmDialog title={t().title} body={t().body} confirmLabel={t().confirm} cancelLabel={t().cancel}
          closeLabel={t().close} variant="primary" onConfirm={() => void change()} onClose={() => setOpen(false)} />
      </Show>
    </Show>
  );
}