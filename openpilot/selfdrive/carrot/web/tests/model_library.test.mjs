import assert from 'node:assert/strict';
import test from 'node:test';
import { renderLibrary } from '../src/features/tools/model_library.js';
class Element {
  constructor(tag) { this.tag = tag; this.textContent = ''; this.children = []; this.dataset = {}; this.events = {}; }
  append(...children) { this.children.push(...children); }
  replaceChildren(...children) { this.children = children; }
  setAttribute() {}
  showModal() { this.open = true; }
  close() { this.open = false; }
  addEventListener(name, callback) { this.events[name] = callback; }
  querySelector(tag) { return this.children.find(e => e.tag === tag || '.' + e.className === tag) || this.children.map(e => e.querySelector?.(tag)).find(Boolean); }
}
function rows(editor) {
  return editor.children.flatMap(e => e.tag === 'section' || e.tag === 'details' ? e.children : [e]);
}
function cardSelect(editor, kind = 'internal') {
  return editor.children.find(e => e.dataset.kind === kind).querySelector('select');
}
function setupDocument() {
  const elements = new Map();
  for (const id of ['externalModelLibrary', 'modelLibraryDialog', 'modelLibraryEditor',
    'modelLibraryTitle', 'btnCloseModelLibrary', 'egpuModelCard', 'egpuModelState', 'egpuModelAmount']) {
    elements.set(id, new Element('div'));
  }
  elements.get('egpuModelCard').hidden = true;
  globalThis.document = { getElementById: id => elements.get(id), createElement: tag => new Element(tag) };
  return { root: elements.get('externalModelLibrary'), editor: elements.get('modelLibraryEditor'), elements };
}
const data = { effective: 'n16', selected: 'flip-flop', reboot_required: true, models: [
  { id: 'n16', name: 'N16 Nav', noo: true, hidden: false, protected: true, egpu_bytes: 100, jetson_bytes: null },
  { id: 'flip-flop', name: 'Flip Flop', noo: false, hidden: false, protected: true, egpu_bytes: 200, jetson_bytes: 300, jetson_sha256: 'f'.repeat(64) },
] };
test('model choice distinguishes current/pending/NOO and preserves in-flight choice across polls', t => {
  const old = globalThis.document;
  t.after(() => { globalThis.document = old; });
  const { root, editor, elements } = setupDocument();
  renderLibrary(data);
  const select = editor.querySelector('select');
  assert.equal(select.value, 'flip-flop');
  assert.deepEqual(select.children.map(x => x.value), ['n16', 'flip-flop']);
  assert.match(select.children[0].textContent, /NOO supported/);
  assert.match(select.children[1].textContent, /NOO not supported/);
  assert.match(root.querySelector('p').textContent, /eGPU this boot N16/);
  assert.equal(root.querySelector('strong').textContent, 'Flip Flop');
  assert.equal(root.querySelector('select'), undefined);
  assert.equal(root.querySelector('button').textContent, 'Change model');
  assert.equal(root.children.length, 2);
  root.querySelector('button').events.click();
  assert.equal(elements.get('modelLibraryDialog').open, true);
  elements.get('btnCloseModelLibrary').events.click();
  assert.equal(elements.get('modelLibraryDialog').open, false);
  assert.equal(root.children.some(x => x.className === 'model-library__row'), false);
  select.value = 'n16';
  select.disabled = true;
  renderLibrary({ ...data, jetson_inventory_fresh: true });
  assert.equal(editor.querySelector('select').value, 'n16');
  renderLibrary(data, true);
  assert.equal(editor.querySelector('select').value, 'flip-flop');
});

test('selection alone saves next boot and exposes no deletion action', async t => {
  const old = { document: globalThis.document, postJson: globalThis.postJson };
  t.after(() => Object.assign(globalThis, old));
  const { root, editor, elements } = setupDocument();
  const calls = [];
  globalThis.postJson = async (url, body) => { calls.push({url, body}); return {library: {...data, selected: body.model}}; };
  renderLibrary(data, true);
  const select = editor.querySelector('select');
  select.value = 'n16';
  await select.events.change();
  assert.deepEqual(calls, [{url: '/api/egpu/model/library', body: {action:'select',model:'n16'}}]);
  assert.equal(root.querySelector('button').textContent, 'Change model');
  assert.equal(editor.querySelector('select').value, 'n16');
});

test('failed selection restores the saved choice', async t => {
  const old = { document: globalThis.document, postJson: globalThis.postJson };
  t.after(() => Object.assign(globalThis, old));
  const { root, editor, elements } = setupDocument();
  globalThis.postJson = async () => { throw new Error('offline'); };
  renderLibrary(data, true);
  const select = editor.querySelector('select');
  select.value = 'n16';
  await select.events.change();
  assert.equal(editor.querySelector('select').value, 'flip-flop');
  assert.ok(!editor.querySelector('select').disabled);
});


test('status updates preserve the open dialog and focused selection across inventory polls', t => {
  const old = globalThis.document;
  t.after(() => { globalThis.document = old; });
  const { root, editor, elements } = setupDocument();
  const card = elements.get('egpuModelCard');
  card.hidden = false;
  card.dataset.state = 'downloading';
  elements.get('egpuModelState').textContent = 'Downloading';
  elements.get('egpuModelAmount').textContent = '25%';
  renderLibrary({ ...data, selected: 'n16', reboot_required: false });
  root.querySelector('button').events.click();
  const button = root.querySelector('button');
  const select = editor.querySelector('select');
  assert.equal(root.querySelector('p').textContent, 'Downloading · 25%');
  card.dataset.state = 'error';
  elements.get('egpuModelState').textContent = 'eGPU unavailable';
  elements.get('egpuModelAmount').textContent = '';
  renderLibrary({ ...data, selected: 'n16', reboot_required: false, jetson_inventory_fresh: true });
  assert.equal(editor.querySelector('select'), select);
  assert.equal(root.querySelector('button'), button);
  assert.equal(elements.get('modelLibraryDialog').open, true);
  assert.equal(root.dataset.state, 'error');
  assert.equal(root.querySelector('p').textContent, 'eGPU unavailable');
});

test('shows the model a Jetlink host runs or prepares and the pick sent to it', t => {
  const old = globalThis.document;
  t.after(() => { globalThis.document = old; });
  const { root, editor } = setupDocument();
  const host = { sha256: 'f'.repeat(64), preparation: null };
  renderLibrary({ ...data, app_pick: { model: 'n16' } }, true, host);
  const lines = rows(editor).map(x => x.textContent || '');
  assert.ok(lines.some(x => x === 'Jetlink host running: Flip Flop · NOO not supported'));
  assert.ok(lines.some(x => x === 'Sent to Jetlink host: N16 Nav'));
  renderLibrary(data, true, { ...host, preparation: { stage: 'upload', fraction: 0.5, message: 'Uploading' } });
  assert.ok(rows(editor).some(x => x.textContent === 'Jetlink host preparing: Flip Flop · NOO not supported · Uploading · 50%'));
  // A phone or tablet switches while parked: its state shows without opening the dialog.
  renderLibrary({ ...data, reboot_required: false }, true, host);
  assert.equal(root.querySelector('p').textContent, 'Internal model: CD210 · Jetlink host running: Flip Flop · NOO not supported');
});

test('internal model choice lists CD210 and Cheddar and saves with the internal action', async t => {
  const old = { document: globalThis.document, postJson: globalThis.postJson };
  t.after(() => Object.assign(globalThis, old));
  const { root, editor } = setupDocument();
  const internal_model = { selected: 'cd210', models: [{ id: 'cd210', name: 'CD210' }, { id: 'cheddar', name: 'Cheddar' }] };
  const calls = [];
  globalThis.postJson = async (url, body) => {
    calls.push([url, body]);
    return { library: { ...data, internal_model: { ...internal_model, selected: body.model } } };
  };
  renderLibrary({ ...data, reboot_required: false, internal_model });
  const internal = cardSelect(editor);
  assert.deepEqual(internal.children.map(x => x.value), ['cd210', 'cheddar']);
  assert.equal(internal.value, 'cd210');
  assert.match(root.querySelector('p').textContent, /^Internal model: CD210/);
  internal.value = 'cheddar';
  await internal.events.change();
  assert.deepEqual(calls, [['/api/egpu/model/library', { action: 'internal', model: 'cheddar' }]]);
  assert.equal(cardSelect(editor).value, 'cheddar');
  assert.match(root.querySelector('p').textContent, /Internal model: Cheddar/);
  assert.equal(editor.dataset.busy, undefined);
});

test('internal model shows what the last drive ran, including a Cheddar load failure', t => {
  const old = globalThis.document;
  t.after(() => { globalThis.document = old; });
  const models = [{ id: 'cd210', name: 'CD210' }, { id: 'cheddar', name: 'Cheddar' }];
  const texts = editor => rows(editor).filter(e => e.tag === 'p').map(e => e.textContent);
  let { root, editor } = setupDocument();
  renderLibrary({ ...data, reboot_required: false, internal_model: { selected: 'cheddar', models,
    last: { selected: 'cheddar', running: 'cd210', error: 'model files: missing' } } });
  assert.match(root.querySelector('p').textContent, /^Internal model: CD210 · Cheddar failed/);
  assert.ok(texts(editor).includes('Last drive ran: CD210 · Cheddar could not be loaded; the drive ran on CD210 (model files: missing)'));
  ({ root, editor } = setupDocument());
  renderLibrary({ ...data, reboot_required: false, internal_model: { selected: 'cheddar', models,
    last: { selected: 'cheddar', running: 'cheddar', error: null } } });
  assert.match(root.querySelector('p').textContent, /^Internal model: Cheddar/);
  assert.ok(texts(editor).includes('Last drive ran: Cheddar'));
  ({ root, editor } = setupDocument());
  renderLibrary({ ...data, reboot_required: false, internal_model: { selected: 'cheddar', models,
    last: { selected: 'cd210', running: 'cd210', error: null } } });
  assert.ok(texts(editor).includes('Last drive ran: CD210 · Cheddar applies at the next ignition'));
});

test('internal model choices include POPv2 and an uninstalled model is not selectable', t => {
  const old = globalThis.document;
  t.after(() => { globalThis.document = old; });
  const { root, editor } = setupDocument();
  const models = [{ id: 'cd210', name: 'CD210', available: true }, { id: 'cheddar', name: 'Cheddar', available: false },
    { id: 'popv2', name: 'POPv2', available: true }];
  renderLibrary({ ...data, reboot_required: false, internal_model: { selected: 'popv2', models,
    last: { selected: 'popv2', running: 'cd210', error: 'model files: missing' } } });
  const select = cardSelect(editor);
  assert.deepEqual(select.children.map(x => x.value), ['cd210', 'cheddar', 'popv2']);
  assert.equal(select.children[1].disabled, true);
  assert.match(select.children[1].textContent, /not installed/);
  assert.match(root.querySelector('p').textContent, /^Internal model: CD210 · POPv2 failed/);
});

test('Scarab requires a QCOM package, saves only the internal pick and reports CD210 fallback', async t => {
  const old = { document: globalThis.document, postJson: globalThis.postJson };
  t.after(() => Object.assign(globalThis, old));
  const { root, editor } = setupDocument();
  const scarab = { id: 'scarab', name: 'Scarab 1.0', available: false, noo: false, blocked_reason: 'scarab_qcom_unavailable' };
  const internal = { selected: 'cd210', models: [{ id: 'cd210', name: 'CD210', available: true }, scarab],
    last: { selected: 'cd210', running: 'cd210' } };
  const library = { ...data, reboot_required: false, internal_model: internal, models: [...data.models, scarab],
    orin_model: 'springbok-1-0', orin_models: [{ id: 'springbok-1-0', name: 'Springbok 1.0', available: true }, scarab] };
  const calls = [];
  globalThis.postJson = async (url, body) => {
    calls.push(body);
    internal.selected = body.model;
    return { library };
  };
  const select = () => cardSelect(editor);
  const summary = () => root.querySelector('p').textContent;
  const lines = () => rows(editor).map(e => e.textContent).join(' ');
  renderLibrary(library);
  assert.equal(select().children[1].disabled, true);
  assert.match(select().children[1].textContent, /Scarab 1.0 · NOO not supported .*QCOM package missing or invalid/);
  select().value = 'scarab';
  await select().events.change();
  assert.equal(select().value, 'cd210');
  assert.deepEqual(calls, []);
  Object.assign(scarab, { available: true, blocked_reason: null });
  renderLibrary(library);
  select().value = 'scarab';
  await select().events.change();
  assert.deepEqual(calls, [{ action: 'internal', model: 'scarab' }]);
  assert.match(summary(), /CD210 · Scarab 1.0 applies at the next ignition/);
  const external = rows(editor).filter(e => e.tag === 'label').slice(0, 2).map(e => e.children[0]);
  assert.deepEqual(external.map(e => e.value), ['springbok-1-0', 'flip-flop']);
  assert.ok(external.every(e => !e.children.some(option => option.value === 'scarab')));
  internal.last = { selected: 'scarab', running: 'scarab' };
  renderLibrary(library);
  assert.match(lines(), /Last drive ran: Scarab 1.0/);
  internal.last = { selected: 'scarab', running: 'cd210', error: 'load failed' };
  renderLibrary(library);
  assert.match(summary(), /CD210 · Scarab 1.0 failed/);
  assert.match(lines(), /Last drive ran: CD210 · Scarab 1.0 could not be loaded/);
});

test('Orin trial selection and rollback use the dedicated host preference', async t => {
  const old = { document: globalThis.document, postJson: globalThis.postJson };
  t.after(() => Object.assign(globalThis, old));
  const { editor } = setupDocument();
  const calls = [];
  globalThis.postJson = async (_url, body) => {
    calls.push(body);
    return { library: { ...data, orin_model: body.model } };
  };
  const selector = () => cardSelect(editor, 'jetson');
  renderLibrary({ ...data, orin_model: 'default' });
  for (const id of ['n16-kr-v8', 'n16', 'default']) {
    const select = selector();
    select.value = id;
    await select.events.change();
    assert.equal(selector().value, id);
  }
  assert.deepEqual(calls, ['n16-kr-v8', 'n16', 'default'].map(model => ({ action: 'orin', model })));
});

test('USB selection updates immediately while the host still serves the old model', async t => {
  const old = { document: globalThis.document, postJson: globalThis.postJson };
  t.after(() => Object.assign(globalThis, old));
  const { editor } = setupDocument();
  const library = { ...data, orin_model: 'n16', app_pick: { model: 'n16' } };
  const host = { state: 'ready', transport: 'usb', label: 'jetSON', severity: 'ok', sha256: '01effc679eb46d6036ce0302673a87fe2dcfcc95a679daeeb929679e53c3647a' };
  globalThis.postJson = async (_url, body) => ({ library: { ...library, orin_model: body.model } });
  renderLibrary(library, true, host);
  const select = cardSelect(editor, 'jetson');
  select.value = 'n16-kr-v8';
  await select.events.change();
  const lines = () => rows(editor).map(e => e.textContent);
  assert.ok(lines().includes('Sent to Jetlink host: N16 KR v8 · waiting for reconnect'));
  assert.ok(lines().includes('Jetlink host running: N16 Nav · NOO supported'));
  assert.ok(!lines().includes('Sent to Jetlink host: N16 Nav'));
  renderLibrary({ ...library, orin_model: 'n16-kr-v8' }, false, {
    ...host, sha256: '82c9330e32bee3909aff9bd34461c51c2b2b4f5434ec06721b2b3b6332a4392e',
  });
  assert.ok(lines().includes('Sent to Jetlink host: N16 KR v8'));
});

test('T6w5 is selectable only via Orin USB after its engine is ready', async t => {
  const old = { document: globalThis.document, postJson: globalThis.postJson };
  t.after(() => Object.assign(globalThis, old));
  const { editor } = setupDocument();
  const id = 'n16-kr-t6w5';
  const name = 'N16 KR T6w5';
  const sha256 = '2cfe2d7873b56a2b7b53b594a9d14fe51afffccdedf6a63dc566c6a25c7f219a';
  const library = { ...data, orin_model: 'n16-kr-v8',
    orin_models: [
      { id: 'n16-kr-v8', name: 'N16 KR v8', available: true },
      { id, name, sha256, available: false, blocked_reason: 'orin_engine_unavailable' },
    ],
    internal_model: { selected: 'cd210', models: [
      { id: 'cd210', name: 'CD210', available: true },
      { id: 'dtr6', name: 'DTR6', available: true },
    ] },
  };
  const calls = [];
  globalThis.postJson = async (_url, body) => {
    calls.push(body);
    if (body.action === 'orin') library.orin_model = body.model;
    return { library };
  };
  const internal = () => cardSelect(editor);
  const orin = () => cardSelect(editor, 'jetson');
  renderLibrary(library);
  assert.deepEqual(internal().children.map(option => option.value), ['cd210', 'dtr6']);
  assert.equal(orin().children[1].disabled, true);
  assert.match(orin().children[1].textContent, /Prepared engine unavailable/);
  for (const select of [internal(), orin()]) {
    select.value = id;
    await select.events.change();
  }
  assert.deepEqual(calls, []);
  assert.equal(orin().value, 'n16-kr-v8');
  assert.equal(internal().value, 'cd210');

  library.orin_models[1] = { id, name, sha256, available: true };
  renderLibrary(library);
  assert.equal(orin().children[1].disabled, false);
  orin().value = id;
  await orin().events.change();
  assert.deepEqual(calls, [{ action: 'orin', model: id }]);
  assert.equal(orin().value, id);
  assert.equal(internal().value, 'cd210');
  assert.ok(rows(editor).some(e => e.textContent.includes(`${name} · waiting for reconnect`)));
  assert.ok(rows(editor).some(e => e.textContent.includes('only through Jetson USB')));
  assert.ok(rows(editor).some(e => e.textContent.includes('NOO mode 2')));

  orin().value = 'n16-kr-v8';
  await orin().events.change();
  assert.deepEqual(calls[1], { action: 'orin', model: 'n16-kr-v8' });
  assert.equal(internal().value, 'cd210');
  assert.equal(orin().value, 'n16-kr-v8');
});

test('Springbok is Orin-only and shows NOO and the reason selection is blocked', async t => {
  const old = { document: globalThis.document, postJson: globalThis.postJson, showAppToast: globalThis.showAppToast };
  t.after(() => Object.assign(globalThis, old));
  const { editor } = setupDocument();
  const id = 'springbok-1-0';
  const sha256 = '833d8f965c5db6dcfdf4ef6a5ac29e1470283b3e10bb6c0fd9094c3cca5b6432';
  const candidate = { id, name: 'Springbok 1.0', sha256, noo: false, available: true };
  const library = { ...data, orin_model: 'n16-kr-t6w5',
    models: [...data.models, candidate],
    orin_models: [{ id: 'n16-kr-t6w5', name: 'N16 KR T6w5', available: true }, candidate],
    internal_model: { selected: 'cd210', models: [{ id: 'cd210', name: 'CD210', available: true }, candidate] },
  };
  const calls = [];
  const toasts = [];
  let failure;
  globalThis.showAppToast = message => toasts.push(message);
  globalThis.postJson = async (url, body) => {
    calls.push([url, body]);
    if (failure) throw Object.assign(new Error('Conflict'), { payload: { error: failure } });
    library.orin_model = body.model;
    return { library };
  };
  const orin = () => cardSelect(editor, 'jetson');
  const lines = () => rows(editor).map(e => e.textContent).join(' ');
  renderLibrary(library);
  for (const select of [cardSelect(editor), cardSelect(editor, 'egpu')]) {
    assert.ok(!select.children.some(option => option.value === id));
    select.value = id;
    await select.events.change();
    assert.notEqual(select.value, id);
  }
  for (const [blocked_reason, reason] of [
    ['orin_park_required', /Park, stop and disengage/],
    ['orin_engine_unavailable', /Prepared engine unavailable/],
    ['orin_engine_rejected', /failed verification/],
    ['orin_warmup_failed', /Springbok initial inference failed/],
    ['orin_engine_timeout', /preparation timed out/],
    ['orin_engine_error', /preparation error/],
    ['orin_contract_unverified', /contract unverified/],
  ]) {
    library.orin_models[1] = { ...candidate, available: false, blocked_reason };
    renderLibrary(library);
    assert.equal(orin().children[1].disabled, true);
    assert.match(orin().children[1].textContent, /Springbok 1.0 · NOO not supported/);
    assert.match(orin().children[1].textContent, reason);
    orin().value = id;
    await orin().events.change();
    assert.equal(orin().value, 'n16-kr-t6w5');
  }
  assert.deepEqual(calls, []);
  library.orin_models[1] = candidate;
  renderLibrary(library);
  assert.equal(orin().children[1].disabled, false);
  assert.equal(orin().children[1].textContent, 'Springbok 1.0 · NOO not supported');
  failure = 'orin_park_required';
  orin().value = id;
  await orin().events.change();
  assert.match(toasts.at(-1), /Park, stop and disengage/);
  assert.equal(orin().value, 'n16-kr-t6w5');
  failure = null;
  orin().value = id;
  await orin().events.change();
  assert.deepEqual(calls.at(-1), ['/api/egpu/model/library', { action: 'orin', model: id }]);
  assert.match(lines(), /Saved Jetson choice: Springbok 1.0 · waiting for reconnect/);
  assert.match(lines(), /NOO not supported/);

  const host = { state: 'ready', transport: 'usb', label: 'jetSON', sha256 };
  for (const change of [{ transport: 'tcp' }, { sha256: 'f'.repeat(64) }, { severity: 'error' }, { state: 'loading' }]) {
    renderLibrary(library, false, { ...host, ...change });
    assert.match(lines(), /waiting for reconnect/);
    assert.doesNotMatch(lines(), /Jetlink host running: Springbok/);
  }
  assert.match(lines(), /Jetlink host preparing: Springbok/);
  library.orin_models[1] = { ...candidate, available: false, blocked_reason: 'orin_park_required' };
  renderLibrary(library, false, { ...host, sha256: sha256.toUpperCase() });
  assert.equal(orin().children[1].disabled, true);
  assert.doesNotMatch(lines(), /waiting for reconnect|Park, stop and disengage/);
  assert.match(lines(), /Jetlink host running: Springbok 1.0 · NOO not supported/);
  orin().value = 'n16-kr-t6w5';
  await orin().events.change();
  assert.equal(orin().value, 'n16-kr-t6w5');
  assert.deepEqual(calls.at(-1), ['/api/egpu/model/library', { action: 'orin', model: 'n16-kr-t6w5' }]);
});

test('a cached LS2 can be selected directly while N16 is loading without claiming readiness', async t => {
  const old = { document: globalThis.document, postJson: globalThis.postJson };
  t.after(() => Object.assign(globalThis, old));
  const { editor } = setupDocument();
  const ls2 = { id: 'ls2-nav-v2-a0', name: 'LS2 Nav v2 A0', sha256: 'a'.repeat(64),
    stage: 'cached', available: true, can_verify: false };
  const library = { ...data, orin_model: 'n16', orin_models: [data.models[0], ls2] };
  const host = { state: 'loading', transport: 'usb' };
  const calls = [];
  globalThis.postJson = async (_url, body) => {
    calls.push(body);
    return { library: { ...library, orin_model: body.model } };
  };
  const lines = () => rows(editor).map(e => e.textContent).join(' ');
  renderLibrary(library, true, host);
  const select = cardSelect(editor, 'jetson');
  assert.equal(select.value, 'n16');
  assert.equal(select.children[1].disabled, false);
  assert.equal(editor.querySelector('button'), undefined);
  renderLibrary(library, false, { ...host, preparation: { stage: 'load', fraction: 0.75 } });
  assert.equal(cardSelect(editor, 'jetson'), select);
  assert.match(lines(), /Select LS2 while parked.*still need verification/);
  assert.doesNotMatch(lines(), /Ready\.|host running: LS2/);
  select.value = ls2.id;
  await select.events.change();
  assert.deepEqual(calls, [{ action: 'orin', model: ls2.id }]);
  assert.match(lines(), /Saved Jetson choice: LS2 Nav v2 A0 · waiting for reconnect/);
});

test('LS2 preparation preserves V8 until a parked manual selection and a ready USB session', async t => {
  const old = { document: globalThis.document, postJson: globalThis.postJson, showAppToast: globalThis.showAppToast };
  t.after(() => Object.assign(globalThis, old));
  const { editor } = setupDocument();
  const id = 'ls2-nav-v2-a0';
  const sha256 = '27760d1f4b506c4003d8e9a3b802b5c7eb755762c723b09056dbf0f9ad4cc9f7';
  const ls2 = { id, name: 'LS2 Nav v2 A0', sha256, noo: true, available: false };
  const library = { ...data, orin_model: 'n16-kr-v8', models: [...data.models, ls2],
    orin_models: [{ id: 'n16-kr-v8', name: 'N16 KR v8' }, ls2],
    internal_model: { selected: 'cd210', models: [{ id: 'cd210', name: 'CD210' }, ls2] },
  };
  const calls = [];
  let toast;
  let parked = false;
  globalThis.showAppToast = message => { toast = message; };
  globalThis.postJson = async (url, body) => {
    calls.push(body);
    if (!parked) throw Object.assign(new Error('Conflict'), { payload: { error: 'orin_park_required' } });
    library.orin_model = body.model;
    return { library };
  };
  const orin = () => cardSelect(editor, 'jetson');
  const lines = () => rows(editor).map(e => e.textContent).join(' ');
  for (const [stage, message] of [[null, /automatically/], ['downloading', /Downloading/],
    ['uploading', /Transferring/], ['building', /Building/], ['failed', /Preparation failed/]]) {
    ls2.stage = stage;
    renderLibrary(library);
    assert.match(lines(), message);
    assert.equal(orin().children[1].disabled, true);
    orin().value = id;
    await orin().events.change();
    assert.equal(orin().value, 'n16-kr-v8');
  }
  Object.assign(ls2, { stage: 'cached', can_verify: true });
  renderLibrary(library);
  assert.match(lines(), /still need verification/);
  assert.doesNotMatch(lines(), /Select manually/);
  assert.equal(orin().children[1].disabled, true);
  await editor.querySelector('button').events.click();
  assert.deepEqual(calls.pop(), { action: 'verify_ls2', model: id });
  assert.equal(orin().value, 'n16-kr-v8');
  Object.assign(ls2, { stage: 'failed', can_verify: false });
  ls2.preparation_error = 'orin_download_failed';
  renderLibrary(library);
  assert.match(lines(), /download or verification failed/);
  ls2.preparation_error = 'orin_cache_full';
  ls2.blocked_reason = 'orin_engine_unavailable';
  renderLibrary(library);
  assert.match(lines(), /Automatic installation stopped.*6 or more engines/);
  assert.equal(orin().children[1].disabled, true);
  assert.equal(orin().value, 'n16-kr-v8');
  Object.assign(ls2, { available: true, blocked_reason: null, preparation_error: 'orin_warmup_failed' });
  renderLibrary(library);
  assert.match(lines(), /Initial inference failed/);
  Object.assign(ls2, { stage: 'ready', preparation_error: null });
  renderLibrary(library);
  assert.match(lines(), /Select manually/);
  for (const select of [cardSelect(editor), cardSelect(editor, 'egpu')]) {
    assert.ok(!select.children.some(option => option.value === id));
    select.value = id;
    await select.events.change();
  }
  assert.deepEqual(calls, []);
  assert.equal(orin().children[1].disabled, false);
  orin().value = id;
  await orin().events.change();
  assert.match(toast, /Park, stop/);
  assert.equal(orin().value, 'n16-kr-v8');
  parked = true;
  orin().value = id;
  await orin().events.change();
  assert.deepEqual(calls.at(-1), { action: 'orin', model: id });
  assert.match(lines(), /Saved Jetson choice: LS2 Nav v2 A0 · waiting for reconnect/);
  const host = { state: 'ready', transport: 'usb', label: 'jetSON', sha256 };
  for (const change of [{ transport: 'tcp' }, { severity: 'error' }, { state: 'loading' }, { sha256: 'f'.repeat(64) }]) {
    renderLibrary(library, false, { ...host, ...change });
    assert.match(lines(), /waiting for reconnect/);
    assert.doesNotMatch(lines(), /Jetlink host running: LS2/);
  }
  renderLibrary(library, false, host);
  assert.doesNotMatch(lines(), /waiting for reconnect/);
  assert.match(lines(), /Jetlink host running: LS2 Nav v2 A0 · NOO supported/);
  Object.assign(ls2, { stage: 'failed', preparation_error: 'orin_warmup_failed' });
  renderLibrary(library);
  assert.match(lines(), /Initial inference failed/);
  assert.doesNotMatch(lines(), /waiting for reconnect/);
  const count = calls.length;
  await editor.querySelector('button').events.click();
  assert.equal(calls.length, count + 1);
  assert.deepEqual(calls.at(-1), { action: 'orin', model: id });
  ls2.available = false;
  renderLibrary(library);
  assert.equal(editor.querySelector('button'), undefined);
});

test('a parked LS2 health wait stays visible while the inference socket is unavailable', async t => {
  const old = { document: globalThis.document, postJson: globalThis.postJson };
  t.after(() => Object.assign(globalThis, old));
  const { root, editor } = setupDocument();
  const ls2 = { id: 'ls2-nav-v2-a0', name: 'LS2 Nav v2 A0', sha256: 'a'.repeat(64), noo: true,
    stage: 'waiting', available: false, blocked_reason: 'orin_pending' };
  const springbok = { id: 'springbok-1-0', name: 'Springbok 1.0', sha256: 'b'.repeat(64), available: true };
  const library = { ...data, reboot_required: false, orin_model: ls2.id, orin_models: [ls2, springbok] };
  const host = { state: 'loading', transport: 'usb', label: 'jetSON', sha256: ls2.sha256, severity: 'error',
    preparation: { stage: 'waiting', message: 'Jetson 상태 회복 대기 중' } };
  const lines = () => rows(editor).map(e => e.textContent).join(' ');
  for (const severity of ['unknown', 'error']) {
    renderLibrary(library, false, { ...host, severity });
    assert.match(lines(), /Jetlink host preparing: LS2.*Jetson 상태 회복 대기 중/);
    assert.match(root.querySelector('p').textContent, /Jetson 상태 회복 대기 중/);
    assert.doesNotMatch(lines(), /host running|automatically|Preparation failed/);
  }
  for (const change of [{ state: 'ready' }, { transport: 'tcp' }, { preparation: { stage: 'building' } }]) {
    renderLibrary(library, false, { ...host, ...change });
    assert.doesNotMatch(lines(), /Jetlink host (running|preparing)/);
  }
  renderLibrary(library, false, host);
  const select = cardSelect(editor, 'jetson');
  assert.equal(select.children[0].disabled, true);
  assert.equal(select.children[1].disabled, false);
  const calls = [];
  globalThis.postJson = async (_url, body) => {
    calls.push(body);
    return { library: { ...library, orin_model: body.model } };
  };
  select.value = springbok.id;
  await select.events.change();
  assert.deepEqual(calls, [{ action: 'orin', model: springbok.id }]);
  assert.doesNotMatch(lines(), /Jetson 상태 회복 대기 중|host running/);
});

test('picker keeps the USB host distinct from the saved model and preserves guide state', t => {
  const old = globalThis.document;
  t.after(() => { globalThis.document = old; });
  const { editor } = setupDocument();
  const library = { ...data, orin_model: 'n16', orin_models: [
    { id: 'n16', name: 'N16 Nav', sha256: 'a'.repeat(64) },
    { id: 'old', name: 'Previous', sha256: 'b'.repeat(64) },
  ], internal_model: { selected: 'cd210', models: [{ id: 'cd210', name: 'CD210' }] } };
  const host = { transport: 'usb', label: 'jetSON', state: 'ready', severity: 'ok', sha256: 'b'.repeat(64) };
  renderLibrary(library, true, host);
  assert.deepEqual(editor.children.slice(0, 3).map(c => c.dataset.kind), ['jetson', 'egpu', 'internal']);
  const jetson = editor.children[0];
  assert.equal(jetson.querySelector('strong').textContent, 'N16 Nav');
  assert.equal(jetson.querySelector('small').textContent, '2');
  assert.ok(jetson.children.some(e => e.textContent.includes('running: Previous')));
  const guide = editor.querySelector('details');
  guide.open = guide.isConnected = true;
  guide.events.toggle();
  renderLibrary(library, false, { ...host, severity: 'error' });
  assert.equal(editor.querySelector('details').open, true);
  assert.ok(!rows(editor).some(e => e.textContent.includes('running: Previous')));
});

test('only a matching USB Jetson clears reconnect; app errors and internal blocks stay visible', t => {
  const old = globalThis.document;
  t.after(() => { globalThis.document = old; });
  const { editor } = setupDocument();
  const sha256 = 'f'.repeat(64);
  const library = { ...data, orin_model: 'n16', orin_models: [{ id: 'n16', name: 'N16 Nav', sha256 }],
    app_pick: { model: 'flip-flop', failed: true },
    internal_model: { selected: 'scarab', last: null, models: [
      { id: 'scarab', name: 'Scarab', available: false, blocked_reason: 'scarab_qcom_unavailable' },
    ] } };
  const host = { label: 'jetSON', transport: 'usb', state: 'ready', severity: 'ok', sha256 };
  for (const change of [{ label: 'MAC' }, { label: 'Jetlink', transport: 'tcp' }, { transport: 'tcp' }]) {
    renderLibrary(library, false, { ...host, ...change });
    const [jetson, egpu, internal] = editor.children;
    assert.ok(jetson.children.some(e => e.textContent.includes('waiting for reconnect')));
    assert.ok(!jetson.querySelector('.model-picker__host'));
    assert.ok(egpu.children.some(e => e.textContent.includes('download or preparation failed')));
    assert.ok(internal.children.some(e => e.textContent.includes('QCOM package missing')));
  }
  renderLibrary(library, false, host);
  assert.ok(!editor.children[0].children.some(e => e.textContent.includes('waiting for reconnect')));
  renderLibrary(library, false, { ...host, reason: '[adb-handoff:busy]' });
  assert.equal(editor.children[0].querySelector('.model-picker__host').dataset.state, 'error');
  assert.ok(editor.children[0].children.some(e => e.textContent.includes('waiting for reconnect')));
});

test('progress updates in place while the Jetson picker is open', t => {
  const old = globalThis.document;
  t.after(() => { globalThis.document = old; });
  const { editor } = setupDocument();
  const library = { ...data, orin_model: 'default' };
  const update = fraction => renderLibrary(library, false, {
    label: 'jetSON', transport: 'usb', state: 'loading', sha256: 'f'.repeat(64),
    preparation: { stage: 'upload', fraction },
  });
  update(0.1);
  const select = cardSelect(editor, 'jetson');
  update(0.11);
  assert.equal(cardSelect(editor, 'jetson'), select);
  assert.match(editor.querySelector('.model-picker__host').textContent, /11%/);
});

test('Jetson telemetry updates in place, preserves zero and clears missing or stale samples', t => {
  const old = globalThis.document;
  t.after(() => { globalThis.document = old; });
  t.mock.timers.enable({ apis: ['setTimeout'] });
  const { editor } = setupDocument();
  const library = { ...data, orin_model: 'default' };
  const host = { label: 'jetSON', state: 'ready', transport: 'usb', fresh: true,
    temp_c: 51.22, gpu_percent: 95.7, power_w: 13.84, fan_rpm: 0 };
  const values = () => editor.querySelector('dl').children.map(cell => cell.querySelector('dd').textContent);
  const empty = ['—', '—', '—', '—'];
  renderLibrary(library, false, host);
  const picker = cardSelect(editor, 'jetson');
  assert.deepEqual(values(), ['51.2 °C', '96 %', '13.8 W', '0 rpm']);
  renderLibrary(library, false, { ...host, gpu_percent: 0, power_w: null, fan_rpm: 2450 });
  assert.equal(cardSelect(editor, 'jetson'), picker);
  assert.deepEqual(values(), ['51.2 °C', '0 %', '—', '2450 rpm']);
  t.mock.timers.tick(2000);
  renderLibrary(library, false, host, false);
  t.mock.timers.tick(2500);
  assert.equal(values()[3], '2450 rpm');
  t.mock.timers.tick(1501);
  assert.deepEqual(values(), empty);
  for (const change of [{ label: 'MAC' }, { transport: 'tcp' }, { fresh: false }, { state: 'disconnected' },
    { reason: '[adb-handoff:busy]' }, { temp_c: null, gpu_percent: 101, power_w: -1, fan_rpm: '0' }]) {
    renderLibrary(library, false, { ...host, ...change });
    assert.deepEqual(values(), empty);
  }
  renderLibrary(library, false, { ...host, state: 'loading' });
  assert.equal(values()[3], '0 rpm');
  renderLibrary(null);
  assert.deepEqual(values(), empty);
  renderLibrary(library, true, host);
  assert.deepEqual(values(), empty);
});

test('retired profile cannot be selected from older servers and can restore LS2 offline', async t => {
  const old = { document: globalThis.document, postJson: globalThis.postJson };
  t.after(() => Object.assign(globalThis, old));
  const { editor } = setupDocument();
  const id = 'parallax-personal-v3104', ls2 = 'ls2-nav-v2-a0';
  const candidate = { id, name: 'Parallax Personal 3.10.4', noo: false, sha256: '7'.repeat(64) };
  const library = (requested, parked, current = false) => ({
    ...data, models: [...data.models, candidate],
    internal_model: { selected: 'cd210', models: [candidate, { id: 'cd210', name: 'CD210' }] },
    orin_model: requested ? id : ls2,
    orin_models: [{ id: ls2, name: 'LS2 Nav', available: false }, {
      ...candidate, available: parked, blocked_reason: parked ? null : 'orin_park_required',
    }],
    parallax: { current, requested, parked, base: ls2 },
  });
  const calls = [];
  globalThis.postJson = async (_url, body) => {
    calls.push(body);
    return { library: library(body.action === 'orin', true) };
  };
  const orin = () => cardSelect(editor, 'jetson');
  for (const parked of [true, false]) {
    renderLibrary(library(false, parked), true);
    for (const kind of ['internal', 'egpu', 'jetson']) {
      assert.ok(!cardSelect(editor, kind).children.some(option => option.value === id));
    }
    orin().value = id;
    await orin().events.change();
    assert.equal(orin().value, ls2);
    assert.deepEqual(calls, []);
  }
  const restore = () => rows(editor).find(e => e.tag === 'button' && e.textContent.includes('LS2 Nav'));
  renderLibrary(library(true, false, true));
  assert.ok(restore().disabled);
  await restore().events.click();
  assert.equal(calls.length, 0);
  renderLibrary(library(true, true, true));
  await restore().events.click();
  assert.equal(orin().value, ls2);
  assert.deepEqual(calls, [{ action: 'restore_orin', model: id }]);
});

test('NX4 keeps CCNC, blocks missing links and restores V8 after a local Parallax selection', async t => {
  const old = { document: globalThis.document, postJson: globalThis.postJson, confirm: globalThis.confirm, showAppToast: globalThis.showAppToast };
  t.after(() => Object.assign(globalThis, old));
  const { editor } = setupDocument();
  const id = 'parallax421', base = 'n16-kr-v8';
  const library = (requested, current) => ({
    ...data, orin_model: requested ? id : base,
    orin_models: [{ id: base, name: 'N16 KR V8', available: true },
      { id, name: 'Parallax V4.2.14', available: true }, data.models[0]],
    parallax: { local: true, park_switch: true, parked: true, base, requested, current, requested_id: requested ? id : null },
  });
  const calls = [], prompts = [], notices = [];
  let accept = false;
  globalThis.confirm = message => { prompts.push(message); return accept; };
  globalThis.showAppToast = message => notices.push(message);
  globalThis.postJson = async (_url, body) => {
    calls.push(body);
    return { library: library(body.action === 'orin_nx4_421', body.action === 'restore_orin') };
  };
  const orin = () => cardSelect(editor, 'jetson');
  const choose = async model => {
    orin().value = model;
    await orin().events.change();
  };
  const content = () => rows(editor).map(e => e.textContent).join(' ');
  const blocked = library(false, false);
  blocked.parallax.local = false;
  Object.assign(blocked.orin_models[1], { available: false, blocked_reason: 'nx4_link_required' });
  renderLibrary(blocked, true);
  assert.ok(orin().children[1].disabled);
  assert.match(orin().children[1].textContent, /selected runtime and CCNC/);
  assert.doesNotMatch(content(), /replaces the active host/);
  await choose(id);
  assert.deepEqual(prompts, []);
  renderLibrary(library(false, false));

  await choose(id);
  assert.match(prompts[0], /no navigation input/);
  assert.doesNotMatch(prompts[0], /restart/);
  assert.doesNotMatch(prompts[0], /replaces the active host/);
  assert.equal(orin().value, base);
  assert.deepEqual(calls, []);
  accept = true;
  await choose(id);
  assert.equal(orin().value, id);
  assert.doesNotMatch(content(), /restart only the comma 4/);
  assert.doesNotMatch(content(), /Restart the comma and Jetson/);
  renderLibrary(library(true, true));
  await rows(editor).find(e => e.tag === 'button' && e.textContent.includes('N16 KR V8')).events.click();
  assert.equal(orin().value, base);
  assert.equal(notices.length, 2);
  for (const notice of notices) assert.doesNotMatch(notice, /restart/);
  renderLibrary(library(false, false));
  await choose('n16');
  assert.deepEqual(calls, [{ action: 'orin_nx4_421', model: id }, { action: 'restore_orin', model: id }, { action: 'orin', model: 'n16' }]);
});

test('park switch waits for the actual Jetson model, retries a mismatch and respects park and freshness', async t => {
  const old = { document: globalThis.document, postJson: globalThis.postJson, confirm: globalThis.confirm, showAppToast: globalThis.showAppToast };
  t.after(() => Object.assign(globalThis, old));
  const { editor } = setupDocument();
  const px = { id: 'parallax421', name: 'Parallax V4.2.14', sha256: '7'.repeat(64), available: true };
  const base = { id: 'ls2-nav-v2-a0', name: 'LS2 Nav', sha256: '2'.repeat(64), available: true };
  const host = { label: 'jetSON', transport: 'usb', state: 'ready', fresh: true, sha256: base.sha256 };
  const library = (requested, current, parked = true) => ({
    ...data, orin_model: requested ? px.id : base.id, orin_models: [base, px],
    parallax: { park_switch: true, local: true, base: base.id, parked, requested, current, current_id: current ? px.id : null, requested_id: requested ? px.id : null },
  });
  const pick = () => cardSelect(editor, 'jetson');
  const retry = () => rows(editor).find(e => e.textContent === 'Retry model switch');
  const content = () => editor.children[0].children.map(e => e.textContent).join(' ');
  const calls = [];
  globalThis.postJson = async (_url, body) => {
    calls.push(body);
    return { library: library(body.action === 'orin_nx4_421', false) };
  };
  globalThis.confirm = prompt => {
    assert.match(prompt, /Parallax V4\.2\.14.*72 km\/h/);
    assert.doesNotMatch(prompt, /restart|next boot/i);
    return true;
  };
  globalThis.showAppToast = message => assert.doesNotMatch(message, /restart|next boot/i);
  renderLibrary(library(false, false, false), true, host);
  assert.ok(pick().children.every(option => option.disabled));
  pick().value = px.id;
  await pick().events.change();
  assert.equal(calls.length, 0);
  renderLibrary(library(false, false), false, host);
  pick().value = px.id;
  await pick().events.change();
  assert.match(content(), /Waiting for model switch/);
  assert.match(content(), /running: LS2 Nav/);
  assert.doesNotMatch(content(), /restart|next boot|· Running model matches/i);
  await retry().events.click();
  assert.deepEqual(calls, Array(2).fill({ action: 'orin_nx4_421', model: px.id }));
  renderLibrary(library(true, true), false, host);
  assert.match(content(), /Waiting for model switch/);
  const ready = { ...host, sha256: px.sha256, grid8_profile: px.id, orin_nx4_mode: px.id };
  renderLibrary(library(true, true), false, ready);
  assert.match(content(), /Running model matches/);
  assert.equal(retry(), undefined);
  renderLibrary(library(true, true), false, { ...ready, fresh: false });
  assert.doesNotMatch(content(), /Running model matches|running: Parallax/);
  assert.equal(retry(), undefined);
  base.via_base = true;
  renderLibrary(library(true, true), false, ready);
  assert.match(pick().children[0].textContent, /base server, then verify/);
  base.boot_cached = true;
  renderLibrary(library(true, true), false, ready);
  assert.match(pick().children[0].textContent, /verify again on switch/);
  pick().value = base.id;
  await pick().events.change();
  assert.deepEqual(calls.at(-1), { action: 'orin', model: base.id });
  const pending = library(false, false);
  pending.parallax.pending_base = base.id;
  renderLibrary(pending, false, host);
  assert.match(content(), /Checking the selected engine/);
  assert.doesNotMatch(content(), /· Running model matches/);
  assert.equal(retry(), undefined);
  pending.parallax.pending_base = null;
  pending.parallax.switch_error = 'orin_engine_unavailable';
  renderLibrary(pending, false, ready);
  assert.match(content(), /Prepared engine unavailable/);
});

test('verified r2 retires split NOO, requires separate consent and preserves LS2 rollback', async t => {
  const old = { document: globalThis.document, postJson: globalThis.postJson, confirm: globalThis.confirm, showAppToast: globalThis.showAppToast };
  t.after(() => Object.assign(globalThis, old));
  const { editor } = setupDocument();
  const noo = { id: 'springbock_noo_v8', name: 'Springbock NOO v8', sha256: 'a'.repeat(64), available: true, noo: true };
  const r2 = { id: 'springbock_noo_v8_r2', name: 'Springbock NOO v8 r2 (PX V4.2.14)', sha256: 'b'.repeat(64), available: true, noo: true };
  const ls2 = { id: 'ls2-nav-v2-a0', name: 'LS2 Nav v2 A0', available: true, noo: true };
  const lib = { ...data, orin_model: noo.id, orin_models: [{ id: 'parallax421' }, noo, r2, ls2],
    parallax: { park_switch: true, local: true, parked: true, current: true, current_id: noo.id, base: ls2.id } };
  const host = { label: 'jetSON', transport: 'usb', state: 'ready', fresh: true, sha256: noo.sha256, orin_nx4_mode: noo.id, grid8_profile: noo.id };
  const pick = () => cardSelect(editor, 'jetson');
  const option = () => pick().children.find(o => o.value === r2.id);
  const change = async id => { pick().value = id; await pick().events.change(); };
  const calls = [];
  globalThis.postJson = async (_, body) => { calls.push(body); return { library: lib }; };
  globalThis.showAppToast = () => {};
  renderLibrary(lib, true, host);
  assert.equal(option().disabled, true);
  assert.match(option().textContent, /not installed/);
  assert.equal(pick().value, noo.id);
  assert.ok(pick().children.some(o => o.value === noo.id));
  r2.installed = true;
  renderLibrary(lib, true, host);
  assert.ok(!pick().children.some(o => o.value === noo.id));
  assert.equal(pick().value, ls2.id);
  assert.ok(editor.children[0].children.some(e => /select it here while parked/.test(e.textContent)));
  await change(noo.id);
  assert.deepEqual(calls, []);
  assert.equal(option().disabled, false);
  assert.match(option().textContent, /Installed/);
  globalThis.confirm = message => { assert.match(message, /NOO v8 r2.*steering/); return false; };
  await change(r2.id);
  assert.deepEqual(calls, []);
  assert.equal(pick().value, ls2.id);
  globalThis.confirm = () => true;
  await change(r2.id);
  assert.deepEqual(calls, [{ action: 'orin_nx4_r2', model: r2.id }]);
  lib.orin_model = lib.parallax.current_id = r2.id;
  renderLibrary(lib, true, { ...host, grid8_profile: r2.id, orin_nx4_mode: r2.id, sha256: r2.sha256 });
  await change(ls2.id);
  assert.deepEqual(calls.at(-1), { action: 'orin', model: ls2.id });
  lib.parallax.parked = false;
  r2.available = false;
  renderLibrary(lib, true, host);
  assert.ok(!pick().children.some(o => o.value === noo.id));
  assert.equal(option().disabled, true);
  assert.ok(pick().children.some(o => o.value === ls2.id && o.disabled));
});

test('Grid8 shared SHA needs a fresh verified policy, park and explicit consent', async t => {
  const old = { document: globalThis.document, postJson: globalThis.postJson, confirm: globalThis.confirm, showAppToast: globalThis.showAppToast };
  t.after(() => Object.assign(globalThis, old));
  const { editor } = setupDocument();
  const sha256 = 'a'.repeat(64);
  const px = { id: 'parallax421', name: 'Parallax V4.2.14', sha256, available: true, noo: false };
  const noo = { id: 'springbock_noo_v8', name: 'Springbock NOO v8', sha256, available: true, noo: true };
  const lib = { ...data, orin_model: noo.id, orin_models: [px, noo],
    parallax: { park_switch: true, local: true, parked: true, requested: true, current: true, requested_id: noo.id, current_id: noo.id } };
  const host = { label: 'jetSON', transport: 'usb', state: 'ready', fresh: true, sha256, orin_nx4_mode: noo.id };
  const content = () => editor.children[0].children.map(e => e.textContent).join(' ');
  const pick = () => cardSelect(editor, 'jetson');
  const change = async id => { pick().value = id; await pick().events.change(); };
  const calls = [];
  globalThis.postJson = async (_, body) => { calls.push(body); return { library: lib }; };
  globalThis.showAppToast = () => {};
  renderLibrary(lib, true, host);
  assert.doesNotMatch(content(), /Running model matches|running: Springbock/);
  renderLibrary(lib, false, { ...host, grid8_profile: px.id });
  assert.doesNotMatch(content(), /Running model matches|running: Parallax/);
  host.grid8_profile = noo.id;
  renderLibrary(lib, false, host);
  assert.match(content(), /Running model matches/);
  assert.match(content(), /running: Springbock NOO v8/);
  assert.doesNotMatch(content(), /3\.10\.4/);
  renderLibrary(lib, false, { ...host, fresh: false });
  assert.doesNotMatch(content(), /Running model matches|running: Springbock/);
  renderLibrary(lib, true, host);
  globalThis.confirm = message => { assert.match(message, /V4\.2\.14/); return false; };
  await change(px.id);
  assert.equal(pick().value, noo.id);
  assert.deepEqual(calls, []);
  globalThis.confirm = () => true;
  await change(px.id);
  assert.deepEqual(calls, [{ action: 'orin_nx4_421', model: px.id }]);
  globalThis.confirm = message => {
    assert.match(message, /navigation route.*Parallax 4\.2\.0/);
    assert.doesNotMatch(message, /4\.2\.14/);
    return true;
  };
  await change(noo.id);
  assert.deepEqual(calls.at(-1), { action: 'orin_nx4_421', model: noo.id });
  lib.parallax.failed = true;
  renderLibrary(lib, false, host);
  assert.match(content(), /Model switch failed/);
  assert.doesNotMatch(content(), /Running model matches|Waiting for model switch/);
  const again = () => rows(editor).find(e => e.textContent === 'Retry model switch');
  assert.ok(again());
  lib.parallax.legacy_official = true;
  renderLibrary(lib, false, host);
  assert.match(content(), /restart both devices/);
  assert.equal(again(), undefined);
  lib.parallax.failed = lib.parallax.legacy_official = false;
  noo.available = false;
  renderLibrary(lib, true, host);
  await change(noo.id);
  lib.parallax.parked = false;
  renderLibrary(lib, true, host);
  await change(px.id);
  assert.equal(calls.length, 2);
});


for (const retired of ['parallax-personal-v3104', 'parallax407', 'parallax420']) test(`retired ${retired} can only restore the base server`, async t => {
  const old = { document: globalThis.document, postJson: globalThis.postJson, showAppToast: globalThis.showAppToast };
  t.after(() => Object.assign(globalThis, old));
  const { editor } = setupDocument();
  const sha256 = 'b'.repeat(64);
  const lib = { ...data, orin_model: 'n16', orin_models: [{ id: 'n16', name: 'N16 Nav', available: true },
    { id: 'parallax421', name: 'Parallax V4.2.14', available: false, sha256 }],
    parallax: { local: true, park_switch: true, parked: true, base: 'n16', requested: false, current: true, current_id: retired === 'parallax407' ? null : retired } };
  const calls = [];
  globalThis.postJson = async (_, body) => { calls.push(body); return { library: lib }; };
  globalThis.showAppToast = () => {};
  const host = retired === 'parallax407'
    ? { label: 'jetSON', transport: 'usb', state: 'loading', fresh: true, preparation: { stage: 'nx4-wait-base' }, orin_nx4_mode: 'legacy_grid8' }
    : { label: 'jetSON', transport: 'usb', state: 'ready', fresh: true, sha256, orin_nx4_mode: 'parallax' };
  const oldLibrary = { ...lib, orin_models: [lib.orin_models[0], { id: 'parallax407', available: true }, { id: 'parallax420', available: true }, { id: 'springbock_noo_v8', available: true }] };
  renderLibrary(oldLibrary, true, host);
  assert.deepEqual(cardSelect(editor, 'jetson').children.map(o => o.value), ['n16']);
  renderLibrary(lib, true, host);
  assert.ok(cardSelect(editor, 'jetson').children.every(o => o.value !== retired));
  await rows(editor).find(e => e.textContent.startsWith('Restore previous Jetson choice')).events.click();
  assert.deepEqual(calls, [{ action: 'restore_orin', model: retired }]);
});

test('a current legacy USB wait can restore the base before health arrives, only in Park', async t => {
  const old = { document: globalThis.document, postJson: globalThis.postJson };
  t.after(() => Object.assign(globalThis, old));
  const { editor } = setupDocument();
  const lib = { ...data, orin_model: 'n16', orin_models: [{ id: 'n16', name: 'N16 Nav' }],
    parallax: { local: true, park_switch: true, parked: true, base: 'n16', requested: false, current: false, current_id: null } };
  const host = { label: 'jetSON', transport: 'usb', state: 'loading', fresh: false,
    preparation: { stage: 'nx4-wait-base' }, orin_nx4_mode: 'legacy_grid8' };
  const restore = () => rows(editor).find(e => e.textContent.startsWith('Restore previous Jetson choice'));
  const calls = [];
  globalThis.postJson = async (_, body) => { calls.push(body); return { library: lib }; };
  for (const change of [{ orin_nx4_mode: undefined }, { transport: 'tcp' }, { preparation: { stage: 'hello' } }]) {
    renderLibrary(lib, false, { ...host, ...change });
    assert.equal(restore(), undefined);
  }
  renderLibrary(lib, false, host);
  assert.equal(restore()?.disabled, false);
  renderLibrary(lib, false, { ...host, orin_nx4_mode: undefined });
  assert.equal(restore(), undefined);
  lib.parallax.parked = false;
  renderLibrary(lib, false, host);
  assert.equal(restore()?.disabled, true);
  await restore().events.click();
  assert.deepEqual(calls, []);
  lib.parallax.parked = true;
  renderLibrary(lib, false, host);
  await restore().events.click();
  assert.deepEqual(calls, [{ action: 'restore_orin', model: 'parallax407' }]);
});

test('NOO diagnostics track the running peer, expire and never replace the picker', t => {
  const old = globalThis.document;
  t.after(() => { globalThis.document = old; });
  t.mock.timers.enable({ apis: ['setTimeout'] });
  const { editor } = setupDocument();
  const host = { label: 'jetSON', state: 'ready', transport: 'usb', fresh: true,
    sha256: 'a'.repeat(64), grid8_profile: 'springbock_noo_v8' };
  const show = (delivery, reason, extra) => renderLibrary({ ...data, orin_model: 'default',
    noo_diagnostic: { delivery, reason, demand: true, live: false, sha256: host.sha256,
      grid8_profile: host.grid8_profile, ...extra } }, false, host);
  show('blank', 'stock_distance_conflict');
  const line = editor.querySelector('.model-picker__noo');
  const picker = cardSelect(editor, 'jetson');
  assert.match(line.textContent, /Waiting for map.*Conflicting distances.*Blank map/);
  show('route_wait', 'bogus');
  assert.match(line.textContent, /Waiting for matching route/);
  show('route_wait', 'stock_matched', { source: 'stock', live: true });
  assert.match(line.textContent, /Stock route selected.*Map ready.*External navigation route required/);
  show('route_wait', 'stock_render_timeout', { source: 'external' });
  assert.match(line.textContent, /External route received.*Map rendering timed out.*Waiting for matching route/);
  show('sent', 'stock_matched', { grid8_profile: 'parallax421' });
  assert.equal(line.hidden, true);
  show('sent', 'stock_matched', { sha256: 'b'.repeat(64) });
  assert.equal(line.hidden, true);
  assert.equal(cardSelect(editor, 'jetson'), picker);
  show('unsupported', 'stock_matched');
  assert.equal(line.textContent, 'NOO · No map input');
  show('sent');
  assert.match(line.textContent, /reply received/);
  t.mock.timers.tick(6100);
  assert.equal(line.textContent, '');
  assert.equal(line.hidden, true);
});
