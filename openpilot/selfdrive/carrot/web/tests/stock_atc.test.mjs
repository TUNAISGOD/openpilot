import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { test } from "node:test";
import { runInNewContext } from "node:vm";
import { stockAtcLabel } from "../src/features/drive/contents/drive_insights/stock_atc.js";

const read = (path) => readFileSync(new URL(path, import.meta.url), "utf8");
const tr = (_key, fallback) => fallback;

test("stock ATC controls are opt-in and in the vNAVI category", () => {
  const raw = read("../../../carrot_settings.json");
  const catalog = JSON.parse(raw);
  for (const [key, min, max, initial] of [
    ["TunaStockAtcMode", 0, 3, 0],
    ["VehicleNaviAtcTurnSpeed", 10, 60, 20],
    ["VehicleNaviAtcTurnEnd", 0, 10, 6],
  ]) {
    const p = catalog.params.filter((item) => item.name === key);
    assert.equal(p.length, 1);
    assert.deepEqual([p[0].min, p[0].max, p[0].default], [min, max, initial]);
    assert.equal(p[0].group, catalog.params.find((item) => item.name === "VehicleNaviRouteDrive").group);
    assert.equal(raw.split('"' + key + '"').length, 3);
  }
});

test("stock ATC status expires even when other services keep refreshing", () => {
  const cm = { stockAtcStatus: "turn_speed", xTurnInfo: 1 };
  const snapshot = { connectionState: "connected", receivedAtMonotonic: { carrotMan: 100, liveRuntime: 901 },
    hudState: { carrotMan: cm } };
  assert.equal(stockAtcLabel(snapshot, 900, tr), "vNAVI ATC · Left · Turn and speed requested");
  for (const now of [901, NaN, 99]) assert.equal(stockAtcLabel(snapshot, now, tr), "");
  assert.equal(stockAtcLabel({ ...snapshot, connectionState: "disconnected" }, 200, tr), "");
  cm.xTurnInfo = 2;
  cm.stockAtcStatus = "turn";
  assert.match(stockAtcLabel(snapshot, 200, tr), /Right/);
  cm.stockAtcStatus = "no_match";
  assert.equal(stockAtcLabel(snapshot, 200, tr), "vNAVI ATC · Junction unconfirmed");
  for (const status of ["off", "unknown", undefined]) {
    cm.stockAtcStatus = status;
    assert.equal(stockAtcLabel(snapshot, 200, tr), "");
  }
});

test("compact carrotMan reads old and extended packets without shifting fields", () => {
  const window = {};
  runInNewContext(read("../js/realtime/vision_compact.js"), { window, TextDecoder, Uint8Array });
  const codec = window.CarrotVisionCompact;
  const fields = codec.catalog().find((entry) => entry.service === "carrotMan").fields;
  assert.equal(fields.at(-1).path, "stockAtcStatus");
  const sizes = { text: 2, bool: 1, i32: 4, f32: 4, u64: 8, u8: 1, f64: 8 };
  const size = fields.slice(0, -1).reduce((sum, f) => sum + sizes[f.type], 8);
  const old = Buffer.alloc(size);
  old.write("CVS1");
  old[4] = 5;
  assert.equal(codec.decodeFrame(old).decoded.stockAtcStatus, undefined);
  const packet = Buffer.concat([old, Buffer.from([4, 0]), Buffer.from("turn")]);
  assert.equal(codec.decodeFrame(packet).decoded.stockAtcStatus, "turn");
  assert.throws(() => codec.decodeFrame(packet.subarray(0, -1)));
});
