import test from 'node:test';
import { createGapMarker } from '../src/features/drive/contents/vision/follow_gap.js';
import assert from 'node:assert/strict';
import { createRoadOverlayAuxRenderer } from '../src/features/drive/contents/vision/road_overlay_aux_renderer.js';

const LONG_PATH = { x: [0, 100], y: [0, 0], z: [0, 0] };
// As sent by the server on the Tucson NX4.
const SETTINGS = {
  StopDistanceCarrot: '400', TFollowGap1: '65', TFollowGap2: '100', TFollowGap3: '160', TFollowGap4: '240',
};

function draw(hudState, { path = LONG_PATH, ShowPathEnd = 1, settings = SETTINGS } = {}) {
  const labels = [], positions = [];
  let time = 0;
  const renderer = createRoadOverlayAuxRenderer({
    nowMs: () => time,
    getParams: () => ({ ShowPathEnd, ...settings }),
    geometry: {
      buildVerticalRibbon() {}, drawPolygon() {}, samplePathY: () => 0, interpolate: () => 0,
      projectPoint: (_calib, distance, y) => ({ x: distance, y }),
      drawPolyline: (points) => positions.push(points[0].x),
    },
    ui: {
      getScale: () => 1, displayDistance: value => value * 3.28,
      clampTextAnchor: point => point, drawText: text => labels.push(text),
    },
  });
  for (const state of Array.isArray(hudState) ? hudState : [hudState]) {
    renderer.drawProjectedTfMarker(path, state, null, 1920, 1080);
    time += 50;
  }
  return [positions, labels];
}

test('TF marker uses a current lead and the planner gap in all cruise states', () => {
  for (const enabled of [false, true]) {
    for (const gearShifter of ['drive', 'neutral', 'reverse']) {
      // No lead, then a slower and a faster one.
      for (const desiredDistance of [0, 17.3, 52]) {
        const hudState = {
          carState: { vEgo: 20, gearShifter },
          controlsState: { enabled },
          selfdriveState: { personality: 2 },
          longitudinalPlan: { tFollow: 1.1, desiredDistance },
        };
        assert.deepEqual(draw(hudState), [[36], ['36 m']]);
        for (const lead of ['leadOne', 'leadTwo']) {
          const radarState = { [lead]: { status: true, dRel: 13 } };
          const gap = desiredDistance || 36;
          assert.deepEqual(draw({ ...hudState, radarState }), [[gap], [gap.toFixed(0) + ' m']]);
        }
      }
    }
  }
  assert.deepEqual(
    draw({ carState: { vEgo: 0 }, selfdriveState: { personality: 2 } }),
    [[4], ['4 m']],
  );
});

test('TF marker follows the driver settings and keeps the default of an unusable one', () => {
  const at = (personality, settings) => draw(
    { carState: { vEgo: 20 }, selfdriveState: { personality } }, { settings },
  )[0][0];
  for (const [personality, gap] of [[0, 17], [1, 24], [2, 36], [3, 52]]) {
    assert.equal(at(personality, SETTINGS), gap);
  }
  const near = (actual, expected) => assert.ok(Math.abs(actual - expected) < 1e-9, `${actual} ${expected}`);
  for (const [personality, gap] of [[0, 27.5], [1, 29.5], [2, 33.5], [3, 37.5]]) {
    near(at(personality, {}), gap);
    for (const bad of [null, '', '0', '-65', 'far', '1e9', NaN]) {
      const key = `TFollowGap${personality + 1}`;
      near(at(personality, { ...SETTINGS, [key]: bad }), gap - 1.5);
      near(at(personality, { StopDistanceCarrot: bad }), gap);
    }
  }
  assert.deepEqual(draw({ carState: { vEgo: 20 }, selfdriveState: { personality: null } }), [[], []]);
});

test('TF marker stays past the end of a short path, and hides in Park or when turned off', () => {
  const hudState = { carState: { vEgo: 20, gearShifter: 'drive' }, selfdriveState: { personality: 2 } };
  assert.deepEqual(draw(hudState, { path: { x: [0, 8], y: [0, 0], z: [0, 0] } }), [[36], ['36 m']]);
  assert.deepEqual(draw(hudState, { path: { x: [], y: [], z: [] } }), [[], []]);
  assert.deepEqual(draw(hudState, { ShowPathEnd: 0 }), [[], []]);
  assert.deepEqual(draw({ ...hudState, carState: { vEgo: 0, gearShifter: 'park' } }), [[], []]);
});

const tracked = {
  carState: { vEgo: 20, gearShifter: 'drive' },
  selfdriveState: { personality: 2 },
  longitudinalPlan: { desiredDistance: 50 },
  radarState: { leadOne: { status: true } },
};

test('the same filtered distance drives the line and label through cut-in, loss and Park', () => {
  const cut = { ...tracked, longitudinalPlan: { desiredDistance: 12 } };
  const lost = { ...cut, radarState: { leadOne: { status: false } } };
  const park = { ...cut, carState: { vEgo: 20, gearShifter: 'park' } };
  assert.deepEqual(draw([tracked, cut, lost, park, cut]), [[50, 49.2, 49.2, 12], ['50 m', '49 m', '49 m', '12 m']]);
});

test('invalid distances fall back, positive distances stay inside the display range', () => {
  for (const [desiredDistance, expected] of [[NaN, 36], [Infinity, 36], [-5, 36], [0, 36], [0.1, 4], [130, 130], [300, 204.5]]) {
    assert.deepEqual(draw({ ...tracked, longitudinalPlan: { desiredDistance } })[0], [expected]);
  }
});

test('hold expires, repeated timestamps stay still and seeks reset temporal state', () => {
  const marker = createGapMarker();
  const at = (time, value, speed = 20) => marker.update(
    { ...tracked, carState: { vEgo: speed }, longitudinalPlan: { desiredDistance: value } },
    SETTINGS, tracked.radarState, time,
  );
  assert.equal(at(0, 50), 50);
  assert.equal(at(0.15, 0), 50);
  assert.equal(at(0.25, 0), 48.4);
  assert.equal(at(0.25, 30), 48.4);
  assert.equal(at(1.25, 30), 30);
  assert.equal(at(1, 17), 17);
  assert.equal(at(1.1, 90, 10), 90);
  assert.equal(at(NaN, 47), 47);
  assert.equal(at(1.2, 28), 28);
  marker.reset();
  assert.equal(at(1.25, 70), 70);
  assert.equal(at(1.3, 40, NaN), 4);
  assert.equal(at(1.35, 20), 20);
});

test('the displayed gap settles on the reference without a lead at any frame rate', () => {
  for (const hz of [10, 20, 60]) {
    const marker = createGapMarker();
    marker.update(tracked, SETTINGS, tracked.radarState, 0);
    for (let k = 1; k < hz * 12; k++) marker.update(tracked, SETTINGS, {}, k / hz);
    assert.ok(Math.abs(marker.update(tracked, SETTINGS, {}, 12) - 36) < 1e-9);
  }
  assert.deepEqual(draw(tracked, { ShowPathEnd: 0 }), [[], []]);
});
