import assert from 'node:assert/strict';
import { registerHooks } from 'node:module';
import test from 'node:test';
import { setImmediate } from 'node:timers/promises';

// Use the same client signals and extensionless TypeScript imports as the device app.
const settings = new URL('../apps/web/src/device/settings/', import.meta.url);
const hooks = registerHooks({
  resolve(specifier, context, next) {
    if (specifier === 'solid-js')
      return next(specifier, { ...context, parentURL: settings.href, conditions: [...context.conditions, 'browser'] });
    if (context.parentURL?.startsWith(settings.href) && /^\.\/\w+$/.test(specifier)) specifier += '.ts';
    return next(specifier, context);
  },
});
const { createRoot, flush } = await import('solid-js');
const { createSettingsSource } = await import(new URL('source.ts', settings));
hooks.deregister();

const name = 'brightness';
const text = { ko: '밝기', en: 'Brightness', zh: '亮度' };
const snapshot = (value = 30, version = 'before') => ({
  is_metric: true, categories: [],
  items: { [name]: { title: text, description: text, default: 30, unit_sentinels: [] } },
  values: { [name]: value }, versions: { [name]: version },
});
const receipt = { name, value: 70, version: 'after', history_failed: false };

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
