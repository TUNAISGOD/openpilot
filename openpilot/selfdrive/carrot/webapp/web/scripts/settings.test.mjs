import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { registerHooks } from 'node:module';
import test from 'node:test';
import { setImmediate } from 'node:timers/promises';
import { transformWithOxc } from 'vite';

// Use the same client signals and extensionless TypeScript imports as the device app.
const settings = new URL('../apps/web/src/device/settings/', import.meta.url);
// Capture JSX props and click handlers without mounting a DOM or opening the input dialog.
const fields = new Map();
for (const url of [new URL('ValueField.tsx', settings), new URL('../packages/ui/src/NumberField.tsx', import.meta.url)]) {
  const { code } = await transformWithOxc(readFileSync(url, 'utf8'), url.pathname, {
    jsx: { runtime: 'classic', pragma: 'element', pragmaFrag: 'element' },
  });
  fields.set(url.href, 'const element = (type, props, ...children) => ({ type, props, children });\n' + code);
}
const hooks = registerHooks({
  resolve(specifier, context, next) {
    if (specifier === '@/shared/lib/setting-controls') return next(new URL('../../shared/lib/setting-controls/index.ts', settings).href);
    if (specifier === '@carrot/ui' || specifier === './Button' || specifier === './Dialog')
      return next('data:text/javascript,export const NumberField=1,SegmentedControl=2,SelectField=3,Switch=4,Button=5,Dialog=6');
    if (specifier === 'solid-js')
      return next(specifier, { ...context, parentURL: settings.href, conditions: [...context.conditions, 'browser'] });
    if (context.parentURL?.startsWith(settings.href) && /^\.\/\w+$/.test(specifier)) specifier += '.ts';
    return next(specifier, context);
  },
  load(url, context, next) {
    return fields.has(url) ? { shortCircuit: true, format: 'module', source: fields.get(url) } : next(url, context);
  },
});
const { createRoot, flush } = await import('solid-js');
const { createSettingsSource } = await import(new URL('source.ts', settings));
const { ValueField, validValue } = await import(new URL('ValueField.tsx', settings));
const { NumberField } = await import(new URL('../packages/ui/src/NumberField.tsx', import.meta.url));
hooks.deregister();

const name = 'brightness';
const text = { ko: '밝기', en: 'Brightness', zh: '亮度' };
const snapshot = (value = 30, version = 'before') => ({
  is_metric: true, categories: [],
  items: { [name]: { title: text, description: text, default: 30, unit_sentinels: [] } },
  values: { [name]: value }, versions: { [name]: version },
});
const receipt = { name, value: 70, version: 'after', history_failed: false };

const numeric = { min: 0, max: 300, default: 100, unit: 10, unit_sentinels: [] };
function field(item, change, index = 0, metric = true) {
  const data = { ...snapshot(100), is_metric: metric, items: { [name]: item },
    unit_cycle: [1, 2, 5, 10, 50, 100], unit_indices: { [name]: index } };
  return ValueField({ name, label: name, locale: 'en', snapshot: data, value: 100, change, onMultiplierChange() {} }).children[0];
}

test('LeadFollowRefine is a backed-up switch in the gap menu, on by default', () => {
  const key = 'LeadFollowRefine';
  const read = path => JSON.parse(readFileSync(new URL(path, import.meta.url), 'utf8'));
  const catalog = read('../apps/web/src/entities/settings-catalog/generated/settings-catalog.json');
  const backup = read('../apps/intro/src/features/intro/backup-keys.json');
  const sections = catalog.categories.flatMap(c => c.groups.flatMap(g => g.sections));
  const gap = sections.find(s => s.id === 'CRUISE_GAP');
  assert.equal(gap.items[gap.items.indexOf('StopGoStartStrength') + 1], key);
  assert.equal(backup.filter(k => k === key).length, 1);
  const item = catalog.items.find(i => i.name === key);
  assert.equal(item.default, 1);
  for (const lang of ['ko', 'en', 'zh']) assert.ok(item.labels[lang].title && item.labels[lang].descr);
  const changes = [];
  const data = { items: { [key]: { ...item, unit: item.step } } };
  const control = ValueField({ name: key, label: item.labels.ko.title, snapshot: data, locale: 'ko',
    value: item.default, change: value => changes.push(value) }).children[0];
  assert.equal(control.props.checked, true);
  control.props.onChange(false);
  control.props.onChange(true);
  assert.deepEqual(changes, [0, 1]);
});

test('numeric unit 10 uses the displayed multiplier once, including the half-span limit', () => {
  createRoot(dispose => {
    for (const [index, delta] of [1, 2, 5, 10, 50, 100].entries()) {
      const changes = [];
      const control = field({ ...numeric, max: 200 }, value => changes.push(value), index);
      const group = NumberField(control.props).children[0];
      const buttons = group.children[1].children;
      buttons.at(-1).props.onClick();
      buttons[0].props.onClick();
      assert.deepEqual(changes, [100 + delta, 100 - delta]);
      assert.ok(changes.every(value => validValue(numeric, name, value)));
    }
    dispose();
  });
});

test('imperial increments round to raw integers and fractional steps survive', () => {
  createRoot(dispose => {
    for (const [display_unit, max, unit, step, expected] of [
      ['speedKph', 300, 'mph', 1, 102], ['distanceCm', 300, 'ft', 1, 130],
      ['distanceM', 300, 'ft', 3.281, 101], ['distanceM', 3000, 'mi', 0.01, 116],
    ]) {
      const changes = [];
      const { props } = field({ ...numeric, display_unit, max }, v => changes.push(v), 0, false);
      assert.equal(props.unit, unit);
      assert.equal(props.step, step);
      props.onChange(props.value + props.step);
      assert.deepEqual(changes, [expected]);
    }
    assert.equal(field({ ...numeric, unit: 0.25 }).props.step, 0.25);
    dispose();
  });
});

test('select options retain catalog spacing and reject intermediate values', () => {
  const item = { ...numeric, min: 90, max: 120, options: { en: ['A', 'B', 'C', 'D'] } };
  const { options } = field(item).props.fallback.props;
  assert.deepEqual(options.map(o => [o.value, o.label]), [['90', 'A'], ['100', 'B'], ['110', 'C'], ['120', 'D']]);
  assert.ok(validValue(item, name, 100));
  assert.equal(validValue(item, name, 101), false);
});

async function visit(t, ...replies) {
  globalThis.location = new URL('http://localhost:7000/settings');
  t.after(() => { delete globalThis.location; });
  const responses = [Response.json(snapshot()), ...replies];
  const fetch = t.mock.method(globalThis, 'fetch', async () => responses.shift());
  const source = createRoot(dispose => {
    t.after(dispose);
    return createSettingsSource(() => true);
  });
  source.setCapabilities({
    protocol_version: 1, server_build_id: 'test', supported_features: ['settings_snapshot', 'update_setting'],
  });
  flush();
  await setImmediate();
  assert.deepEqual(source.snapshot(), snapshot());
  return { source, fetch };
}

test('settings snapshots default to 15 seconds and honor a caller deadline', async t => {
  const { source } = await visit(t, Response.json(snapshot()), Response.json(snapshot()));
  const timer = t.mock.method(globalThis, 'setTimeout');
  await source.catalog();
  await source.catalog(undefined, { timeoutMs: 8000 });
  assert.deepEqual(timer.mock.calls.map(call => call.arguments[1]), [15_000, 8000]);
});

for (const history_failed of [false, true]) {
  test(`a verified write survives a failed refresh (history_failed=${history_failed})`, async t => {
    const refresh = Promise.withResolvers();
    const { source, fetch } = await visit(t, Response.json({ ...receipt, history_failed }), refresh.promise,
      Response.json({ ...receipt, value: 75, version: 'next' }), Response.json(snapshot(75, 'next')));
    const pending = source.save(name, 70, 'before');
    await setImmediate();
    assert.equal(fetch.mock.calls[2].arguments[0].pathname, '/api/v1/settings/snapshot');
    assert.deepEqual(source.snapshot(), snapshot(70, 'after'));
    refresh.reject(new Error('offline'));
    assert.equal(await pending, history_failed ? 'historyFailed' : 'saved');
    assert.deepEqual(source.snapshot(), snapshot(70, 'after'));
    assert.equal(await source.save(name, 75, 'after'), 'saved');
    assert.equal(JSON.parse(fetch.mock.calls[3].arguments[1].body).expected_version, 'after');
  });
}

test('a receipt advances the version without replacing a newer queued tap', async t => {
  const first = Promise.withResolvers();
  const second = Promise.withResolvers();
  const { source, fetch } = await visit(t, first.promise, second.promise, Response.error());
  const earlier = source.save(name, 70, 'before');
  await setImmediate();
  const latest = source.save(name, 75, 'before');
  first.resolve(Response.json(receipt));
  await setImmediate();
  assert.deepEqual(source.snapshot(), snapshot(75, 'after'));
  assert.equal(JSON.parse(fetch.mock.calls[2].arguments[1].body).expected_version, 'after');
  second.resolve(Response.json({ ...receipt, value: 75, version: 'next' }));
  assert.equal(await earlier, 'replaced');
  assert.equal(await latest, 'saved');
  assert.deepEqual(source.snapshot(), snapshot(75, 'next'));
});

for (const [status, expected] of [[403, 'failed'], [409, 'conflict'], [500, 'unknown']]) {
  test(`a failed refresh preserves PATCH ${status} as ${expected}`, async t => {
    const { source, fetch } = await visit(t, new Response(null, { status }), Response.error());
    assert.equal(await source.save(name, 70, 'before'), expected);
    assert.equal(fetch.mock.callCount(), 3);
    assert.equal(source.snapshot().versions[name], 'before');
  });
}

test('a refreshed snapshot can still reveal another writer or a missing version', async t => {
  const { source } = await visit(t, Response.json(receipt), Response.json(snapshot(65, 'other')),
    Response.json(receipt), Response.json({ ...snapshot(70), versions: {} }));
  assert.equal(await source.save(name, 70, 'before'), 'conflict');
  assert.deepEqual(source.snapshot(), snapshot(65, 'other'));
  assert.equal(await source.save(name, 70, 'other'), 'unknown');
});
