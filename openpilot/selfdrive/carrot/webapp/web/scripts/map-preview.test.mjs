import assert from 'node:assert/strict';
import test from 'node:test';
import { mapLabel } from '../apps/web/src/device/destination/labels.ts';
import { interpolate, transition } from '../apps/web/src/device/destination/follow.ts';

test('stock map notices use localized maneuvers, uncertainty and the original metre thresholds', () => {
  const turn = { status: 'ready', maneuver: 'turn', direction: 'left', distance_m: 162, confirmed: true, noo: true };
  const label = patch => mapLabel('ko', { ...turn, ...patch });
  assert.equal(label({}), '좌회전 170m');
  assert.equal(label({ direction: 'right' }), '우회전 170m');
  assert.equal(label({ maneuver: 'exit', distance_m: 300 }), '좌측 진출 300m');
  assert.equal(label({ maneuver: 'exit', direction: 'right', distance_m: 291 }), '우측 진출 300m');
  assert.equal(label({ maneuver: 'ramp' }), '램프 주행');
  assert.equal(label({ maneuver: 'merge', distance_m: 58 }), '합류 60m');
  assert.equal(label({ maneuver: 'ahead', distance_m: 1200 }), '직진 1.2km');
  assert.equal(label({ status: 'route_match' }), '경로 확인 중');
  assert.equal(label({ status: 'route_wait' }), '경로 대기 중');
  assert.equal(label({ status: 'last_fix' }), '마지막 위치');
  assert.equal(mapLabel('en', turn), 'Turn left 170m');
  assert.equal(mapLabel('zh-Hans', turn), '左转 170m');
});

test('follow crosses north on the short arc, rebases the camera and snaps on discontinuities', () => {
  const a = { id: '1', at: 1, position: [0, 0], view: 300, bearing: 359 };
  const b = { ...a, at: 1.25, position: [2, 4], bearing: 1, view: 400 };
  assert.deepEqual(interpolate(a, b, 0.5), { position: [1, 2], view: 350, bearing: 0 });
  const move = next => transition(a, a, { ...b, ...next });
  assert.equal(move({}).duration, 250);
  assert.equal(move({ at: 2 }).duration, 320);
  assert.deepEqual(move({ id: '2', previous: ['1', [1, -3], 1] }).from.position, [1, -3]);
  for (const jump of [{ at: 1 }, { at: 3 }, { position: [45, 0] }, { bearing: 179 }, { id: '2' }])
    assert.equal(move(jump), undefined);
});
