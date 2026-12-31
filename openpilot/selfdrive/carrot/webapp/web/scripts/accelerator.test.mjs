import assert from 'node:assert/strict';
import test from 'node:test';
import { acceleratorState } from '../apps/web/src/device/system/accelerator.ts';

const gpu = values => ({ gpu: { seen: false, ...values }, jetson_fresh: false });

test('only a live reading calls an accelerator connected or disconnected', () => {
  assert.deepEqual(acceleratorState(gpu({ connected: true })), { kind: 'eGPU', connected: true });
  assert.deepEqual(acceleratorState(gpu({ active: true })), { kind: 'eGPU', connected: true });
  assert.deepEqual(acceleratorState(gpu({ connected: false, seen: true })), { kind: 'eGPU', connected: false });
  assert.deepEqual(acceleratorState({ ...gpu({ connected: false, seen: true }), jetson_fresh: true }), { kind: 'Jetson', connected: true });
  // Remembered hardware without a live reading, never attached hardware, no answer.
  for (const data of [gpu({ seen: true }), gpu({ connected: null, seen: true }), gpu({ connected: false }), undefined])
    assert.equal(acceleratorState(data), undefined);
});

test('the JetLink report names a Jetson without its file list', () => {
  const link = (values, gpuValues = {}) => ({ ...gpu(gpuValues), jetlink: { host: 'jetson', state: 'ready', active: false, ...values } });
  const connected = { kind: 'Jetson', connected: true };
  for (const state of ['ready', 'loading', 'updating']) assert.deepEqual(acceleratorState(link({ state })), connected);
  // An eGPU remembered from another day does not hide the Jetson.
  assert.deepEqual(acceleratorState(link({}, { connected: false, seen: true })), connected);
  for (const state of ['disconnected', 'retrying', 'stopped', 'blocked', 'waiting'])
    assert.deepEqual(acceleratorState(link({ state })), { kind: 'Jetson', connected: false });
  assert.equal(acceleratorState(link({ state: 'connecting' })), undefined);
  // With both attached, the one that drives is named.
  assert.deepEqual(acceleratorState(link({ active: true }, { connected: true })), connected);
  assert.deepEqual(acceleratorState(link({}, { connected: true, active: true })), { kind: 'eGPU', connected: true });
  // A phone or a Mac is not a Jetson.
  for (const host of ['ios', 'android', 'mac', 'other', undefined])
    assert.equal(acceleratorState({ ...link({ host }), jetson_fresh: true }), undefined);
  // A cached inventory or heartbeat cannot revive a dropped link.
  assert.deepEqual(acceleratorState({ ...link({ state: 'retrying', active: true }), jetson_fresh: true }), { kind: 'Jetson', connected: false });
  assert.equal(acceleratorState({ ...link({ state: 'connecting', active: true }), jetson_fresh: true }), undefined);
  assert.deepEqual(acceleratorState(link({ active: true }, { active: true })), { kind: 'eGPU', connected: true });
  assert.deepEqual(acceleratorState(link({ active: true }, { loading: true })), connected);
  assert.equal(acceleratorState(link({ state: undefined })), undefined);
  assert.equal(acceleratorState({ ...gpu({}), jetlink: null }), undefined);
});
