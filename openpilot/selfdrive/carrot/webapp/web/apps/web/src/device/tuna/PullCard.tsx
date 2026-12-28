import { createEffect, onSettled, Show } from 'solid-js';
import { Button } from '@carrot/ui';
import type { Locale } from '@/shared/lib/shell-copy';
import { paintPull, pullMarkup, pullView } from '@tuna/features/tools/pull_progress.js';
import { language } from './client';
import { pull, pulling, resumePull } from './jobs';
import '@tuna/features/tools/styles/pull_progress.css';
import './pull.css';

const copy = {
  ko: { title: '콤마4·젯슨 Git Pull', hint: '콤마4가 최신이어도 젯슨 업데이트를 확인합니다. 받은 파일은 재부팅 후 적용됩니다.', start: 'Git Pull' },
  en: { title: 'comma 4 and Jetson Git Pull', hint: 'Checks the Jetson even when the comma is up to date. Files take effect after a reboot.', start: 'Git Pull' },
  'zh-Hans': { title: 'comma 4 与 Jetson Git Pull', hint: '即使 comma 已是最新，也会检查 Jetson。下载的文件在重启后生效。', start: 'Git Pull' },
} satisfies Record<Locale, unknown>;

/** Both devices of one Git Pull, drawn by the module of the page on port 7000. */
export function PullCard(props: { locale: Locale; busy: boolean; start: () => void; finished: () => void }) {
  const t = () => copy[props.locale];
  let sheet: HTMLDivElement | undefined;
  onSettled(() => {
    let open = true;
    void resumePull().then(() => { if (open) props.finished(); }, () => undefined);
    return () => { open = false; };
  });
  createEffect(() => ({ job: pull(), language: language(props.locale) }), ({ job, language }) => {
    if (!sheet || !job) return;
    // Static markup. Every text of the job is written as text.
    if (!sheet.firstElementChild) sheet.innerHTML = pullMarkup();
    paintPull(sheet, pullView(job, language));
    sheet.querySelector<HTMLButtonElement>('.pull-retry')!.onclick = props.start;
  });
  return (
    <section class="system-list tuna-pull" data-tuna="pull" aria-label={t().title}>
      <div class="system-row maintenance-release__row">
        <div class="system-row__copy">
          <h2 class="cw-section-title">{t().title}</h2>
          <p class="cw-supporting-text">{t().hint}</p>
        </div>
        <div class="system-actions">
          <Button variant="primary" size="sm" class="tuna-pull__start" disabled={props.busy || pulling()}
            onClick={() => props.start()}>{t().start}</Button>
        </div>
      </div>
      <Show when={pull()}><div ref={sheet} class="pull-sheet" /></Show>
    </section>
  );
}
