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

// Fallback when there is no usable planner distance. A hidden marker returns 0.
export function referenceGapM(hudState, params) {
  const carState = hudState?.carState;
  if (isParkGear(carState)) return 0;

  const personality = numberOrNull(hudState?.selfdriveState?.personality);
  if (personality === null) return 0;
  const index = Math.min(DEFAULT_FOLLOW_TIMES.length - 1, Math.max(0, Math.trunc(personality)));
  const time = setting(params?.[`TFollowGap${index + 1}`], 500, DEFAULT_FOLLOW_TIMES[index]);
  const stop = setting(params?.StopDistanceCarrot, 2000, DEFAULT_STOP_DISTANCE);
  const speed = egoSpeed(carState) ?? 0;
  return Math.min(204.5, stop + Math.max(0, speed) * time);
}

function egoSpeed(carState) {
  return numberOrNull(carState?.vEgo) ?? numberOrNull(carState?.vEgoCluster);
}

const TIME_CONSTANT_S = 0.4;
const MAX_RATE_MPS = 16;
const DROPOUT_HOLD_S = 0.2;
const RESET_AFTER_S = 0.5;
const SPEED_JUMP_MPS = 5;

// Private to one renderer. Live time is monotonic, replay time follows the video.
export function createGapMarker() {
  let previous = null;

  function reset() {
    previous = null;
  }

  function update(hudState, params, radar, nowS) {
    const reference = referenceGapM(hudState, params);
    const speed = egoSpeed(hudState?.carState);
    if (reference <= 0 || speed === null) {
      reset();
      return reference;
    }
    const hasLead = radar?.leadOne?.status || radar?.leadTwo?.status;
    const desired = numberOrNull(hudState?.longitudinalPlan?.desiredDistance);
    const dynamic = Boolean(hasLead) && desired !== null && desired > 0;
    const stop = setting(params?.StopDistanceCarrot, 2000, DEFAULT_STOP_DISTANCE);
    const target = dynamic ? Math.min(204.5, Math.max(stop, desired)) : reference;
    if (!Number.isFinite(nowS)) {
      reset();
      return target;
    }
    let distance = target;
    let lastDynamicS = dynamic ? nowS : -Infinity;
    const dt = nowS - previous?.time;
    if (previous && dt >= 0 && dt <= RESET_AFTER_S && Math.abs(speed - previous.speed) <= SPEED_JUMP_MPS) {
      if (!dynamic) lastDynamicS = previous.lastDynamicS;
      const hold = !dynamic && nowS - lastDynamicS <= DROPOUT_HOLD_S;
      const alpha = hold ? 0 : 1 - Math.exp(-dt / TIME_CONSTANT_S);
      const limit = MAX_RATE_MPS * dt;
      const step = (target - previous.distance) * alpha;
      distance = previous.distance + Math.max(-limit, Math.min(limit, step));
    }
    previous = { time: nowS, speed, distance, lastDynamicS };
    return distance;
  }
  return { update, reset };
}
