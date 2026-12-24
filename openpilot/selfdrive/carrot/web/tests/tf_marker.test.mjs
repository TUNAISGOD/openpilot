import test from 'node:test';
import assert from 'node:assert/strict';
import { createRoadOverlayAuxRenderer } from '../src/features/drive/contents/vision/road_overlay_aux_renderer.js';

const LONG_PATH = { x: [0, 100], y: [0, 0], z: [0, 0] };
// As sent by the server on the Tucson NX4.
const SETTINGS = {
  StopDistanceCarrot: '400', TFollowGap1: '65', TFollowGap2: '100', TFollowGap3: '160', TFollowGap4: '240',
};

function draw(hudState, { path = LONG_PATH, ShowPathEnd = 1, settings = SETTINGS } = {}) {
  const labels = [], positions = [];
  const renderer = createRoadOverlayAuxRenderer({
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
  renderer.drawProjectedTfMarker(path, hudState, null, 1920, 1080);
  return [positions, labels];
}

test('TF marker shows the gap for the current speed whatever the planner reports for a lead', () => {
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
