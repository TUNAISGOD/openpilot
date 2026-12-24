import test from 'node:test';
import assert from 'node:assert/strict';
import { createRoadOverlayLeadRenderer } from '../src/features/drive/contents/vision/road_overlay_lead_renderer.js';

const RADAR = {
  leadOne: { status: true, radar: true, dRel: 25, vLeadK: 15 },
  leadTwo: { status: true, radar: true, dRel: 45, vLeadK: 15 },
  leadsLeft: [{ radar: true, dRel: 18, yRel: 3.5, vLeadK: 10 }],
};
const PATH = { x: [0, 100], y: [0, 0], z: [0, 0] };

function fixture() {
  const drawn = { boxes: 0, texts: [] };
  const clock = { now: 1000 };
  const box = (lead) => lead?.status
    ? { rect: { x: 0, y: 0, width: 10, height: 10 }, centerX: 5, centerY: 5, radarTrackId: 7, radarDetected: true }
    : null;
  const renderer = createRoadOverlayLeadRenderer({
    context: { save() {}, restore() {}, strokeText() {}, fillText: (text) => drawn.texts.push(text) },
    getParams: () => ({ ShowRadarInfo: 1 }),
    projection: {
      projectLeadBox: box,
      projectLeadTwoBox: box,
      projectPathEndAnchorBox: () => ({ centerX: 5, centerY: 5 }),
      samplePathZ: () => 0,
      projectPointPrecise: () => ({ x: 5, y: 5 }),
    },
    geometry: { drawPolyline() {}, drawPolygon() {}, circlePolygon: () => [] },
    ui: {
      getScale: () => 1,
      getBadgeOffsets: () => ({
        badgeHeight: 1, fontSize: 1, rectTopOffset: 0, dx: 1, radius: 1, strokeWidth: 1, textBaselineOffset: 0,
      }),
      getVisibleRect: () => ({ top: 0, bottom: 100 }),
      fillRoundedRect() {},
      strokeRoundedRect: () => { drawn.boxes += 1; },
      drawText: (text) => drawn.texts.push(text),
    },
    temporal: { now: () => clock.now, resetLeadSlot() {}, resetLeadTwo() {} },
  });
  return {
    clock,
    renderer,
    draw(carState, { enabled = false, radarState = RADAR } = {}) {
      drawn.boxes = 0;
      drawn.texts = [];
      renderer.draw(
        { position: PATH }, { radarState }, { carState, controlsState: { enabled } },
        null, 1920, 1080, 1920, 1080, null,
      );
      return { ...drawn };
    },
  };
}

test('leads and side cars are drawn in every gear but Park, engaged or not', () => {
  for (const enabled of [false, true]) {
    for (const gearShifter of ['drive', 'neutral', 'reverse', 'sport', 'unknown']) {
      const { boxes, texts } = fixture().draw({ gearShifter }, { enabled });
      assert.equal(boxes, 2, gearShifter);
      assert.ok(texts.includes('36'), 'side car speed');
    }
    assert.deepEqual(fixture().draw({ gearShifter: 'park' }, { enabled }), { boxes: 0, texts: [] });
  }
});

test('Park drops the held lead box at once but keeps the status text', () => {
  const view = fixture();
  view.draw({ gearShifter: 'drive' });
  view.clock.now += 100;
  assert.equal(view.draw({ gearShifter: 'drive' }, { radarState: {} }).boxes, 1, 'held after a dropout');
  assert.deepEqual(
    view.draw({ gearShifter: 'park', brakeHoldActive: true }),
    { boxes: 0, texts: ['AUTOHOLD'] },
  );
  assert.equal(view.renderer.getHeldBox(), null);
  assert.equal(view.draw({ gearShifter: 'drive' }, { radarState: {} }).boxes, 0, 'not restored');
});
