import { Show } from 'solid-js';
import type { Locale } from '@/shared/lib/shell-copy';
import { labels, mapLabel } from './labels';
import { createPreview, type Preview } from './preview';

/** The picker and the drive pane read the same accepted frame. */
export function MapNotice(props: { preview: Preview; locale: Locale }) {
  const label = () => mapLabel(props.locale, props.preview.guidance());
  const input = () => props.preview.visible() ? props.preview.input() : undefined;
  const badge = () => {
    const t = labels[props.locale];
    const state = input();
    return state && { model: t.noo, stock: t.stockMap, released: t.inputOff, waiting: t.nooWait, no_map: t.noMap }[state];
  };
  return (
    <Show when={label() || badge()}>
      <div class="device-map__notice">
        <Show when={badge()}><span class="device-map__noo" data-input={input()}>{badge()}</span></Show>
        <Show when={label()}><strong>{label()}</strong></Show>
      </div>
    </Show>
  );
}

/** One device frame with the credits its map sources require. */
export function MapFrame(props: { preview: Preview; src: string; locale: Locale }) {
  return (
    <>
      <img class="device-map__image" src={props.src} alt={labels[props.locale].preview}
        onError={event => props.preview.reject(event.currentTarget.src)} />
      <span class="device-map__credits">© Mapbox © OpenStreetMap · Protomaps</span>
    </>
  );
}

export function DestinationMap(props: { locale: Locale }) {
  const preview = createPreview(1000);
  return (
    <div class="destination-map device-map" data-status={preview.url() ? 'ready' : preview.reason()}>
      <Show when={preview.url()}>{src => <MapFrame preview={preview} src={src()} locale={props.locale} />}</Show>
      <MapNotice preview={preview} locale={props.locale} />
      <span role="status" class="cw-supporting-text">{preview.url() ? '' : labels[props.locale][preview.reason()]}</span>
    </div>
  );
}
