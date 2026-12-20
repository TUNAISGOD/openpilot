// Only a receipt for carrotMan itself can keep a live request visible.
export function stockAtcLabel(snapshot, now, translate) {
  const cm = snapshot?.hudState?.carrotMan;
  const stamp = snapshot?.receivedAtMonotonic?.carrotMan;
  if (!cm || snapshot.connectionState !== "connected" || !Number.isFinite(stamp)
      || !Number.isFinite(now) || now < stamp || now - stamp > 800) return "";
  const status = cm.stockAtcStatus;
  if (!Object.hasOwn(labels, status)) return "";
  const side = cm.xTurnInfo === 1 ? "left" : cm.xTurnInfo === 2 ? "right" : null;
  const turn = (status === "turn" || status === "turn_speed") && side;
  const direction = turn ? translate("stock_atc_" + side, side === "left" ? "Left" : "Right") + " · " : "";
  return "vNAVI ATC · " + direction + translate("stock_atc_" + status, labels[status]);
}

const labels = Object.freeze({
  route_off: "Route driving off",
  inactive: "Waiting for control",
  external: "External route in use",
  driver: "Driver override",
  invalid: "Check vehicle signals",
  driver_speed: "Driver steering · speed target only",
  inactive_speed: "Steering inactive · speed target only",
  invalid_speed: "Steering fault · speed target only",
  stale: "Signal expired",
  no_route: "No stock route",
  no_turn: "Waiting for turn",
  non_city: "Not a city turn",
  no_match: "Junction unconfirmed",
  approach: "Approaching turn",
  turn: "Turn requested",
  speed: "Speed target set",
  turn_speed: "Turn and speed requested",
  below_target: "Below target speed",
  other_limit: "Other speed target in use",
  passed: "Turn passed",
});
