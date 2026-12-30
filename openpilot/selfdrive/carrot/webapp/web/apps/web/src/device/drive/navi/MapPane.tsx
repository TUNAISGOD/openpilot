import { Show, createEffect, createSignal, onSettled } from 'solid-js';
import { apiJson, supportsFeature, type Capabilities } from '@carrot/protocol';
import { Button, IconButton, IconSearch } from '@carrot/ui';
import type { Locale } from '@/shared/lib/shell-copy';
import { MapFrame, MapNotice } from '../../destination/DestinationMap';
import { labels } from '../../destination/labels';
import { createPreview } from '../../destination/preview';
import { mapboxHref } from '../../menus';
import '../../destination/styles.css';
import './navi.css';

/** The device's own route map, for as long as this pane is on screen. */
export function MapPane(props: {
  name: string;
  locale: Locale;
  features: Capabilities;
  openDestination?: (billing?: boolean) => void;
}) {
  const t = () => labels[props.locale];
  // Follow frames use a quicker poll while the camera is active.
  const preview = createPreview(500);
  const [needsKey, setNeedsKey] = createSignal(false);
  onSettled(() => {
    if (!supportsFeature(props.features, 'read_destination')) return;
    const controller = new AbortController();
    void apiJson('get', '/api/v1/navigation/destination', { signal: controller.signal })
      .then(state => { if (!controller.signal.aborted) setNeedsKey(state?.key_configured === false); })
      .catch(() => { /* Unknown. The map status still explains itself. */ });
    return () => controller.abort();
  });
  // A frame proves the key works, for example after it was added in another tab.
  createEffect(preview.visible, visible => { if (visible) setNeedsKey(false); });
  const status = () => preview.visible() ? 'ready' : needsKey() ? 'key' : preview.reason();
  const message = () => needsKey() ? t().missing : t()[preview.reason()];
  const search = (billing?: boolean) => props.openDestination?.(billing);

  return (
    <section class="drive-pane drive-mapbox device-pane" aria-label={props.name} data-map-status={status()}>
      <canvas ref={preview.attach} class="device-map__image" hidden={!preview.moving()}
        role="img" aria-label={t().preview} />
      <Show when={preview.visible()} fallback={
        <div class="live-map-wait">
          <strong>{props.name}</strong>
          <p role="status">{message()}</p>
          <Show when={needsKey()}><a href={mapboxHref}>{t().setup}</a></Show>
          <Show when={props.openDestination}>
            <div class="drive-navi__actions">
              <Button size="sm" class="drive-navi__search" aria-haspopup="dialog" onClick={() => search()}>{t().search}</Button>
              <Button size="sm" variant="ghost" aria-haspopup="dialog" onClick={() => search(true)}>{t().fees}</Button>
            </div>
          </Show>
        </div>
      }>
        <Show when={preview.url()}>{src =>
          <MapFrame preview={preview} src={src()} locale={props.locale} />
        }</Show>
        <Show when={preview.moving()}>
          <span class="device-map__credits">© Mapbox © OpenStreetMap · Protomaps</span>
        </Show>
        <MapNotice preview={preview} locale={props.locale} />
        <Show when={props.openDestination}>
          <IconButton variant="floating" class="drive-mapbox__search" label={t().search} aria-haspopup="dialog" onClick={() => search()}>
            <IconSearch class="cw-icon" />
          </IconButton>
        </Show>
      </Show>
    </section>
  );
}
