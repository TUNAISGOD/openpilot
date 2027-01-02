import assert from 'node:assert/strict';
import test from 'node:test';
import { apiJson, guidePageBlob, navigationInput, navigationPreview, HttpError, updateSetting } from '@carrot/protocol';
import { apiBlob } from '../src/http.ts';
import { partial } from './consumer.ts';

const status = '/api/v1/system/update';
const patch = { name: 'brightness', value: 70, expected_version: 'before' };
const saved = { name: patch.name, value: patch.value, version: 'after', history_failed: false };

function intercept(t, respond) {
  const initial = globalThis.location;
  globalThis.location = new URL('http://localhost:7000/system/update');
  t.after(() => {
    if (initial) globalThis.location = initial;
    else delete globalThis.location;
  });
  return t.mock.method(globalThis, 'fetch', respond);
}

test('typed routes encode one segment and separate bodyless operations from JSON writes', async t => {
  const fetch = intercept(t, () => Response.json(saved));
  const profiles = '/api/v1/settings/profiles/{id}';
  await apiJson('get', profiles, { path: { id: 'a/b? #%' } });
  await assert.rejects(apiJson('get', profiles, { path: { id: '..' } }), { kind: 'invalid' });
  await apiJson('get', status, { query: { after_change: true } });
  await apiJson('post', status + '/check', {});
  assert.deepEqual(await updateSetting(patch), saved);
  const calls = fetch.mock.calls.map(c => c.arguments);
  assert.deepEqual(calls.map(([url, init]) => [init.method, url.pathname + url.search]), [
    ['GET', '/api/v1/settings/profiles/a%2Fb%3F%20%23%25'],
    ['GET', status + '?after_change=true'], ['POST', status + '/check'], ['PATCH', '/api/v1/settings/value'],
  ]);
  for (const [url, init] of calls) {
    assert.equal(url.origin, location.origin);
    assert.deepEqual([init.mode, init.credentials, init.cache, init.redirect, init.referrerPolicy],
      ['same-origin', 'omit', 'no-store', 'error', 'same-origin']);
    if (init.method !== 'PATCH') {
      assert.equal(init.headers, undefined);
      assert.equal(init.body, undefined);
    } else {
      assert.equal(new Headers(init.headers).get('content-type'), 'application/json');
      assert.deepEqual(JSON.parse(init.body), patch);
    }
  }
});

test('a setting write gets 15 seconds for the device to persist and verify it', async t => {
  intercept(t, () => Response.json(saved));
  const timer = t.mock.method(globalThis, 'setTimeout');
  assert.deepEqual(await updateSetting(patch), saved);
  assert.deepEqual(timer.mock.calls.map(call => call.arguments[1]), [15_000]);
});

const png = Uint8Array.of(137, 80, 78, 71, 13, 10, 26, 10, 1);
const imageHeaders = { 'Content-Type': 'image/png', 'Content-Length': String(png.length) };

test('model input has a separate, bounded lease and ignores a legacy ready bit', async t => {
  const replies = [
    { noo: true }, { noo_input: { state: 'stock', ttl_ms: 125 } },
    { noo_input: { state: 'model', ttl_ms: 100 } }, { noo_input: { state: 'released', ttl_ms: 20 } },
    { noo_input: { state: 'model', ttl_ms: 151 } }, { noo_input: { state: 'sent', ttl_ms: 120 } },
  ];
  intercept(t, url => {
    assert.equal(url.search, '?input=1');
    return new Response(null, { status: 204, headers: {
      'X-Nav-Map-Status': 'input', 'X-Nav-Map-Guidance': JSON.stringify(replies.shift()),
    } });
  });
  const read = () => navigationInput(new AbortController().signal);
  assert.equal(await read(), undefined);
  assert.deepEqual(await read(), { state: 'stock', ttl: 125 });
  assert.deepEqual(await read(), { state: 'model', ttl: 100 });
  assert.deepEqual(await read(), { state: 'released', ttl: 20 });
  assert.equal(await read(), undefined);
  assert.equal(await read(), undefined);
});

test('map preview distinguishes advisory status from a complete PNG', async t => {
  const frame = (status, reason) => new Response(status === 200 ? png : null, {
    status, headers: { ...imageHeaders, 'X-Nav-Map-Status': reason },
  });
  const replies = [frame(204, 'position'), frame(200, 'ready'), frame(200, 'stale'), frame(204, 'ready')];
  intercept(t, () => replies.shift());
  const { signal } = new AbortController();
  assert.deepEqual(await navigationPreview(signal), { status: 'position' });
  const next = await navigationPreview(signal);
  assert.equal(next.status, 'ready');
  assert.deepEqual(await next.image.bytes(), png);
  while (replies.length) await assert.rejects(navigationPreview(signal), { kind: 'invalid' });
});

test('guide pages use the device transport and validate a split PNG prefix up to 4 MiB', async t => {
  const bytes = new Uint8Array(4 * 1024 * 1024);
  bytes.set(png);
  const fetch = intercept(t, () => new Response(new ReadableStream({
    start(stream) {
      stream.enqueue(bytes.subarray(0, 3));
      stream.enqueue(bytes.subarray(3));
      stream.close();
    },
  }), { headers: { ...imageHeaders, 'Content-Length': String(bytes.length) } }));
  const { signal } = new AbortController();
  for (const page of [0, 1.5, 256]) await assert.rejects(guidePageBlob(page, signal), { kind: 'invalid' });
  await assert.rejects(guidePageBlob(1, AbortSignal.abort()), { kind: 'cancelled' });
  const blob = await guidePageBlob(3, signal);
  assert.equal(blob.type, 'image/png');
  assert.equal(blob.size, bytes.length);
  assert.deepEqual(await blob.slice(0, png.length).bytes(), png);
  assert.equal(fetch.mock.callCount(), 1);
  const [url, init] = fetch.mock.calls[0].arguments;
  assert.equal(url.href, location.origin + '/api/v1/device/guide/3');
  assert.deepEqual([init.method, init.mode, init.redirect, init.credentials], ['GET', 'same-origin', 'error', 'omit']);
});

test('invalid guide responses stop reading immediately and truncated pages never resolve', async t => {
  const signal = new AbortController().signal;
  let cancelled = 0;
  const pending = (headers, chunk, status = 200) => new Response(new ReadableStream({
    start(stream) { if (chunk) stream.enqueue(chunk); },
    cancel() { cancelled++; },
  }), { headers, status });
  const replies = [
    pending(imageHeaders, undefined, 206),
    pending({ ...imageHeaders, 'Content-Type': 'text/html' }),
    pending({ 'Content-Type': 'image/png' }),
    ...['0', '8.5', '9e0', '4194305'].map(length => pending({ ...imageHeaders, 'Content-Length': length })),
    pending(imageHeaders, Uint8Array.of(0)),
    pending(imageHeaders, new Uint8Array([...png, 1])),
    new Response(png.slice(0, -1), { headers: imageHeaders }),
    new Response(null, { headers: imageHeaders }),
  ];
  const expectedCancellations = replies.length - 2;
  intercept(t, () => replies.shift());
  while (replies.length) await assert.rejects(guidePageBlob(1, signal), { kind: 'invalid' });
  assert.equal(cancelled, expectedCancellations);
});

test('guide errors preserve HTTP status and only matching request IDs', async t => {
  const ids = [partial.request_id, 'wrong'];
  intercept(t, () => Response.json(partial, {
    status: 500, headers: { 'Content-Type': 'application/problem+json', 'X-Request-ID': ids.shift() },
  }));
  for (const problem of [partial, undefined]) {
    await assert.rejects(guidePageBlob(1, new AbortController().signal), { kind: 'http', status: 500, problem });
  }
});

test('oversized problem bodies are cancelled without losing the HTTP status', async t => {
  let cancelled = false;
  intercept(t, () => new Response(new ReadableStream({
    start(stream) { stream.enqueue(new Uint8Array(1024 * 1024 + 1)); },
    cancel() { cancelled = true; },
  }), { status: 503, headers: { 'Content-Type': 'application/problem+json' } }));
  await assert.rejects(guidePageBlob(1, new AbortController().signal), { kind: 'http', status: 503, problem: undefined });
  assert.ok(cancelled);
});

test('caller cancellation and deadlines both release a pending guide reader', async t => {
  let cancelled = 0;
  const started = Promise.withResolvers();
  intercept(t, () => new Response(new ReadableStream({
    pull() { started.resolve(); },
    cancel() { cancelled++; },
  }, { highWaterMark: 0 }), { headers: imageHeaders }));
  const controller = new AbortController();
  const reading = guidePageBlob(1, controller.signal);
  await started.promise;
  controller.abort();
  await assert.rejects(reading, { kind: 'cancelled' });
  const request = apiBlob('/api/v1/device/guide/{page}', { path: { page: 2 }, timeoutMs: 5 });
  await assert.rejects(request, { kind: 'timeout' });
  assert.equal(cancelled, 2);
});

test('HTTP status survives an absent or malformed error body without retrying rejected writes', async t => {
  const responses = [
    new Response(null, { status: 409 }),
    new Response('{', { status: 403, headers: { 'content-type': 'application/problem+json' } }),
    new Response(null, { status: 400 }), new Response('unavailable', { status: 503 }),
    new Response('{', { headers: { 'content-type': 'application/json' } }),
  ];
  const fetch = intercept(t, () => responses.shift());
  for (const expected of ['conflict', 'failed', 'failed', 'unknown', 'unknown'])
    assert.equal(await updateSetting(patch), expected);
  assert.deepEqual(fetch.mock.calls.map(c => c.arguments[1].method), Array(5).fill('PATCH'));
});

for (const status of ['network', 405, 501, 502]) {
  test(`PATCH ${status} retries the original version and value once via POST`, async t => {
    const fetch = intercept(t, (_url, init) => {
      if (init.method === 'POST') return Response.json(saved);
      if (status === 'network') throw new TypeError('disconnected');
      return new Response(null, { status });
    });
    const timer = t.mock.method(globalThis, 'setTimeout');
    const input = { ...patch };
    const pending = updateSetting(input);
    input.expected_version = 'different';
    input.value = 99;
    assert.deepEqual(await pending, saved);
    assert.deepEqual(timer.mock.calls.map(c => c.arguments[1]), [15_000, 15_000]);
    assert.deepEqual(fetch.mock.calls.map(({ arguments: [url, init] }) =>
      [url.pathname, init.method, init.body]), ['PATCH', 'POST'].map(method =>
      ['/api/v1/settings/value', method, JSON.stringify(patch)]));
  });
}

test('a POST conflict, rejection, invalid receipt or network failure ends the change', async t => {
  const responses = [
    new Response(null, { status: 409 }), new Response(null, { status: 400 }),
    new Response(null, { status: 403 }), Response.json({ ...saved, version: patch.expected_version }),
  ];
  const fetch = intercept(t, (_url, init) => {
    if (init.method === 'PATCH') return new Response(null, { status: 405 });
    if (!responses.length) throw new TypeError('disconnected');
    return responses.shift();
  });
  for (const expected of ['conflict', 'failed', 'failed', 'unknown', 'unknown'])
    assert.equal(await updateSetting(patch), expected);
  assert.deepEqual(fetch.mock.calls.map(c => c.arguments[1].method), Array(5).fill(['PATCH', 'POST']).flat());
});

test('a PATCH timeout never submits a second request', async t => {
  t.mock.timers.enable({ apis: ['setTimeout'] });
  const fetch = intercept(t, (_url, { signal }) => new Promise((_, reject) => {
    signal.addEventListener('abort', () => reject(signal.reason), { once: true });
  }));
  const pending = updateSetting(patch);
  t.mock.timers.tick(15_000);
  assert.equal(await pending, 'unknown');
  assert.equal(fetch.mock.callCount(), 1);
});

test('only a matching problem envelope exposes the partial result and request ID', async t => {
  const headers = { 'Content-Type': 'application/problem+json; charset=UTF-8' };
  const messages = [
    Response.json(partial, { status: 500, headers }),
    Response.json(partial, { status: 403, headers }),
    Response.json(partial, { status: 500 }),
    Response.json({ ...partial, request_id: '' }, { status: 500, headers }),
    Response.json(partial, { status: 500, headers: { ...headers, 'x-request-id': '24' } }),
  ];
  intercept(t, () => messages.shift());
  for (const [code, problem] of [[500, partial], [403], [500], [500], [500]]) {
    await assert.rejects(apiJson('post', '/api/v1/settings/profiles/apply', {
      body: { id: 'one', keys: ['Saved', 'Failed'], expected_revision: 'a' },
    }), { kind: 'http', status: code, problem });
  }
});

test('an acceptance receipt cannot be used as an installation result or vice versa', async t => {
  const body = { key: '0123456789abcdef', action: 'install', branch: 'main', name: 'origin/main',
    head: '1'.repeat(40), target: '2'.repeat(40) };
  const job = { job_id: 'job-1', status: 'queued' };
  const replies = [202, 202, 200];
  intercept(t, () => Response.json(job, { status: replies.shift() }));
  const submit = () => apiJson('post', status + '/jobs', { body, expectedStatus: 202 });
  assert.deepEqual(await submit(), job);
  await assert.rejects(apiJson('post', status + '/apply', { body }), { kind: 'invalid', status: 202 });
  await assert.rejects(submit(), { kind: 'invalid', status: 200 });
});

test('job cancellation receives JSON and clearing finished jobs requires a 204', async t => {
  const path = { job_id: 'one/two' };
  const job = { ...path, status: 'cancel_requested' };
  const replies = [
    Response.json(job, { status: 202 }), new Response(null, { status: 204 }),
    Response.json({}), new Response(null, { status: 403 }),
  ];
  const fetch = intercept(t, () => replies.shift());
  assert.deepEqual(await apiJson('post', '/api/v1/jobs/{job_id}/cancel', { path, expectedStatus: 202 }), job);
  const clear = () => apiJson('delete', '/api/v1/jobs/finished', { expectedStatus: 204 });
  assert.equal(await clear(), undefined);
  await assert.rejects(clear(), { kind: 'invalid', status: 200 });
  await assert.rejects(clear(), { kind: 'http', status: 403 });
  assert.equal(fetch.mock.calls[0].arguments[0].pathname, '/api/v1/jobs/one%2Ftwo/cancel');
  assert.equal(fetch.mock.callCount(), 4);
  for (const { arguments: [url, init] } of fetch.mock.calls.slice(1)) {
    assert.equal(url.pathname, '/api/v1/jobs/finished');
    assert.equal(init.method, 'DELETE');
    assert.equal(init.body, undefined);
  }
});

test('malformed JSON and wrong media types are not network outages', async t => {
  const messages = [
    new Response('{}'), new Response('{', { headers: { 'content-type': 'application/json' } }),
    new Response(null, { status: 204 }),
  ];
  intercept(t, () => {
    if (!messages.length) throw new TypeError('disconnected');
    return messages.shift();
  });
  for (const kind of ['invalid', 'invalid', 'invalid', 'network'])
    await assert.rejects(apiJson('get', '/api/v1/capabilities', {}), e => e instanceof HttpError && e.kind === kind);
});

test('cancellation before dispatch and during body reads is distinct from a deadline', async t => {
  const fetch = intercept(t, (_, { signal }) => new Response(new ReadableStream({
    start(stream) {
      signal.addEventListener('abort', () => stream.error(new DOMException('aborted', 'AbortError')), { once: true });
    },
  }), { headers: { 'content-type': 'application/json' } }));
  await assert.rejects(apiJson('get', status, { signal: AbortSignal.abort() }), { kind: 'cancelled' });
  assert.equal(fetch.mock.callCount(), 0);
  const controller = new AbortController();
  const reading = apiJson('get', status, { signal: controller.signal });
  await Promise.resolve();
  controller.abort();
  await assert.rejects(reading, { kind: 'cancelled' });
  const visit = new AbortController();
  await assert.rejects(apiJson('get', status, { signal: visit.signal, timeoutMs: 5 }), { kind: 'timeout' });
  assert.equal(visit.signal.aborted, false);
  assert.equal(fetch.mock.callCount(), 2);
});

test('blackbox requires a separate POST and accepts only a bounded camera-specific MP4', async t => {
  const { downloadBlackbox, dashcamDownloadUrl } = await import('@carrot/protocol');
  const { signal } = new AbortController();
  const video = Uint8Array.of(0, 0, 0, 32, 102, 116, 121, 112);
  const name = '2026-12-30_081523_fcamera_blackbox.mp4';
  const headers = { 'Content-Type': 'video/mp4', 'Content-Length': String(video.length),
    'Content-Disposition': 'attachment; filename="' + name + '"' };
  const replies = [
    new Response(video, { headers }),
    new Response(video, { headers: { ...headers, 'Content-Length': String(96 * 1024 ** 2 + 1) } }),
    new Response(new Uint8Array(8), { headers }),
    new Response(video, { headers }),
  ];
  const fetch = intercept(t, () => replies.shift());
  const save = (camera = 'fcamera') => downloadBlackbox('route--7', { camera, corner: 'top_right' }, signal);
  assert.doesNotMatch(dashcamDownloadUrl('route', { revision: 'r', stamp: 's', all: true, kinds: 'front' }), /blackbox/);
  assert.equal(fetch.mock.calls.length, 0);
  const file = await save();
  assert.equal(file.name, name);
  assert.deepEqual(new Uint8Array(await file.blob.arrayBuffer()), video);
  const [url, init] = fetch.mock.calls[0].arguments;
  assert.equal(url.pathname, '/api/v1/logs/segments/route--7/blackbox');
  assert.equal(init.method, 'POST');
  assert.deepEqual(JSON.parse(init.body), { camera: 'fcamera', corner: 'top_right' });
  await assert.rejects(save(), { kind: 'invalid' });
  await assert.rejects(save(), { kind: 'invalid' });
  await assert.rejects(save('ecamera'), { kind: 'invalid' });
});

test('blackbox exposes parked, busy and invalid clock errors without retrying', async t => {
  const { downloadBlackbox } = await import('@carrot/protocol');
  const statuses = [409, 429, 422];
  const fetch = intercept(t, () => new Response(null, { status: statuses.shift() }));
  for (const status of [409, 429, 422]) {
    await assert.rejects(downloadBlackbox('route--0', { camera: 'ecamera', corner: 'bottom_right' },
      new AbortController().signal), { kind: 'http', status });
  }
  assert.equal(fetch.mock.calls.length, 3);
});

test('a malformed guidance header leaves a ready PNG intact', async t => {
  intercept(t, () => new Response(png, { headers: {
    ...imageHeaders, 'X-Nav-Map-Status': 'ready', 'X-Nav-Map-Guidance': '{"status":"ready",',
  } }));
  const { signal } = new AbortController();
  for (const background of [undefined, '1-234']) {
    const still = await navigationPreview(signal, background);
    assert.equal(still.status, 'ready');
    assert.equal(still.guidance, undefined);
    assert.deepEqual(await still.image.bytes(), png);
  }
});

test('follow requests carry one cache id and accept either a bounded camera snapshot or a static PNG', async t => {
  const guidance = { status: 'ready', noo: true, maneuver: 'turn', direction: 'right', distance_m: 162, confirmed: true };
  const camera = { id: '1-234', position: [0, 1], bearing: 359, width: 660, view: 300, ego: 0.72,
    route: [[0, 0], [1, -20]], at: 10, ttl: 1600, guidance };
  const json = data => {
    const text = JSON.stringify(data);
    return new Response(text, { headers: {
      'Content-Type': 'application/json', 'Content-Length': String(text.length), 'X-Nav-Map-Status': 'ready',
    } });
  };
  const replies = [
    json({ ...camera, png: 'iVBORw0KGgoAAA' }), json(camera),
    new Response(png, { headers: { ...imageHeaders, 'X-Nav-Map-Status': 'ready', 'X-Nav-Map-Guidance': JSON.stringify(guidance) } }),
    json(camera), json({ ...camera, ttl: 2001 }), json({ ...camera, route: [[1]] }),
    json({ ...camera, previous: ['a', [1, null], 1] }), json({ ...camera, png: 'bad' }), json(camera),
  ];
  const fetch = intercept(t, () => replies.shift());
  const { signal } = new AbortController();
  assert.equal((await navigationPreview(signal, '')).frame.id, camera.id);
  assert.deepEqual((await navigationPreview(signal, camera.id)).frame, camera);
  const calls = fetch.mock.calls;
  assert.equal(calls[0].arguments[0].search, '?follow=1&bg=');
  assert.equal(calls[1].arguments[0].search, '?follow=1&bg=1-234');
  const still = await navigationPreview(signal, camera.id);
  assert.deepEqual(still.guidance, guidance);
  assert.deepEqual(await still.image.bytes(), png);
  await assert.rejects(navigationPreview(signal, 'another'), { kind: 'invalid' });
  for (let i = 0; i < 4; i++) await assert.rejects(navigationPreview(signal, camera.id), { kind: 'invalid' });
  await assert.rejects(navigationPreview(signal), { kind: 'invalid' });
});
