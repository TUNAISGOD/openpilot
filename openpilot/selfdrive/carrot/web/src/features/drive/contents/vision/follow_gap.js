/* Mirrors rust/crates/ui-core/src/follow_gap.rs. */

/* params_keys.h defaults: cm, then 0.01 s from the closest gap to the farthest. */
const DEFAULT_STOP_DISTANCE = 550;
const DEFAULT_FOLLOW_TIMES = [110, 120, 140, 160];

function numberOrNull(value) {
  if (value === null || value === undefined || value === "") return null;
  const number = Number(value);
  return Number.isFinite(number) ? number : null;
}

/* A missing or impossible setting keeps its own default. */
function setting(value, highest, fallback) {
  const number = numberOrNull(value);
  return (number !== null && number > 0 && number <= highest ? number : fallback) / 100;
}

export function isParkGear(carState) {
  return String(carState?.gearShifter ?? "").trim().toLowerCase() === "park";
}

/* The driver's gap at the current speed, with or without a lead:
 * StopDistanceCarrot + vEgo * TFollowGapN. The planner's tFollow also moves with
 * acceleration, the driving mode and the lead, so it is not used.
 * Returns 0 when there is nothing to draw. */
export function referenceGapM(hudState, params) {
  const carState = hudState?.carState;
  if (isParkGear(carState)) return 0;

  const personality = numberOrNull(hudState?.selfdriveState?.personality);
  if (personality === null) return 0;
  const index = Math.min(DEFAULT_FOLLOW_TIMES.length - 1, Math.max(0, Math.trunc(personality)));
  const time = setting(params?.[`TFollowGap${index + 1}`], 500, DEFAULT_FOLLOW_TIMES[index]);
  const stop = setting(params?.StopDistanceCarrot, 2000, DEFAULT_STOP_DISTANCE);
  const speed = numberOrNull(carState?.vEgo) ?? numberOrNull(carState?.vEgoCluster) ?? 0;
  return stop + Math.max(0, speed) * time;
}
