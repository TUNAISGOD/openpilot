import { createSignal, onSettled, Show } from 'solid-js';
import { Toast } from '@carrot/ui';
import type { Locale } from '@/shared/lib/shell-copy';
import { createToast } from '@/shared/lib/toast';
import { ConfirmDialog } from '../confirm';
import { labels } from '../models/labels';
import { CarrotEgpuModel } from '@tuna/features/tools/egpu_model.js';
import { tuna, tunaText } from './client';
import '@tuna/features/tools/styles/egpu_model.css';
import './models.css';

type Question = { title: string; text: string; answer: (yes: boolean) => void };

/**
 * The model screen of the page on port 7000, drawn by its own module. It decides from the
 * parked state, the Jetson engine and the last request which model can be chosen, and a
 * second copy of those rules would sooner or later disagree with the server.
 */
export function ModelPanel(props: { locale: Locale }) {
  const toast = createToast();
  const [question, setQuestion] = createSignal<Question>();
  const t = () => labels[props.locale];

  onSettled(() => {
    let open = true;
    const shared = globalThis as Record<string, unknown>;
    const names = ['getUIText', 'showAppToast', 'appConfirm', 'getJson', 'postJson'];
    const before = names.map(name => shared[name]);
    // A request of a closed panel never answers, which also ends its polling.
    const live = <T,>(request: Promise<T>) => new Promise<T>((resolve, reject) => {
      request.then(value => { if (open) resolve(value); }, error => { if (open) reject(error); });
    });
    shared.getUIText = (key: string, fallback: string, values?: Record<string, unknown>) =>
      tunaText(props.locale, key, fallback, values);
    shared.showAppToast = (text: string) => { if (open) toast.show(text); };
    shared.appConfirm = (text: string, options: { title?: string } = {}) => new Promise<boolean>(answer => {
      setQuestion({ title: options.title ?? '', text, answer });
    });
    shared.getJson = (path: string) => live(tuna(path));
    shared.postJson = (path: string, body: object) => live(tuna(path, { body }));
    CarrotEgpuModel.init();
    void CarrotEgpuModel.refresh();
    return () => {
      open = false;
      question()?.answer(false);
      names.forEach((name, i) => { shared[name] = before[i]; });
    };
  });

  function answer(yes: boolean) {
    question()?.answer(yes);
    setQuestion(undefined);
  }

  return (
    <div class="tuna-models" data-tuna="models">
      <div hidden>
        <section id="externalModelLibrary" />
        <dialog id="modelLibraryDialog"><h2 id="modelLibraryTitle" /><button id="btnCloseModelLibrary" type="button" /></dialog>
      </div>
      <div id="modelLibraryEditor" />
      <section id="egpuModelCard" class="egpu-model-card" hidden aria-live="polite">
        <div class="egpu-model-card__body">
          <div class="egpu-model-card__heading">
            <strong id="egpuModelTitle" />
            <span id="egpuModelState" class="egpu-model-card__state" />
          </div>
          <p id="egpuModelDetail" class="egpu-model-card__detail" />
          <p id="egpuModelRecovery" class="egpu-model-card__detail" hidden />
          <div id="egpuModelProgress" class="egpu-model-card__progress" hidden>
            <div class="egpu-model-card__track"><span id="egpuModelProgressBar" /></div>
          </div>
          <div class="egpu-model-card__footer">
            <span id="egpuModelAmount" class="egpu-model-card__amount" />
            <button id="btnEgpuCompileRestart" class="btn" type="button" hidden />
          </div>
        </div>
      </section>
      <Show when={question()}>{item =>
        <ConfirmDialog variant="primary" title={item().title} body={item().text} confirmLabel={t().confirm}
          cancelLabel={t().cancel} closeLabel={t().close} onConfirm={() => answer(true)} onClose={() => answer(false)} />
      }</Show>
      <Show when={toast.message()}><Toast message={toast.message()} /></Show>
    </div>
  );
}
