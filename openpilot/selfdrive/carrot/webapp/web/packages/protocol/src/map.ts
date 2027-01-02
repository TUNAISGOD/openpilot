export type NooInput = 'model' | 'stock' | 'waiting' | 'released' | 'no_map';

/** Independent from the legacy raster-ready bit, even on older devices. */
export function modelInput(raw: unknown) {
  if (!raw || typeof raw !== 'object') return;
  const { state, ttl_ms: ttl } = raw as { state: NooInput; ttl_ms: number };
  if (!['model', 'stock', 'waiting', 'released', 'no_map'].includes(state)
    || !Number.isInteger(ttl) || ttl < 0 || ttl > 150) return;
  return { state, ttl };
}

export interface MapGuidance {
  status: string;
  maneuver: 'turn' | 'exit' | 'ramp' | 'merge' | 'ahead' | null;
  direction: 'left' | 'right' | null;
  distance_m: number | null;
  confirmed: boolean;
  noo: boolean;
}

export type MapPoint = [number, number];
export interface CameraPose { position: MapPoint; bearing: number; view: number }
export interface FollowFrame extends CameraPose {
  id: string;
  at: number;
  ttl: number;
  width: number;
  ego: number;
  route: MapPoint[];
  previous?: [string, MapPoint, number] | null;
  png?: string;
}

export function mapGuidance(raw: unknown): MapGuidance | undefined {
  if (!raw || typeof raw !== 'object') return;
  const data = raw as MapGuidance;
  const { status, maneuver, direction, distance_m: meters, confirmed, noo } = data;
  if (typeof confirmed !== 'boolean' || typeof noo !== 'boolean'
    || !['ready', 'location', 'route_match', 'route_wait', 'last_fix', 'tiles', 'position'].includes(status)
    || (noo && status !== 'ready')
    || ![null, 'turn', 'exit', 'ramp', 'merge', 'ahead'].includes(maneuver)
    || ![null, 'left', 'right'].includes(direction)
    || (meters !== null && (!Number.isFinite(meters) || meters < 0 || meters > 100000))
    || (maneuver && maneuver !== 'ramp' && meters === null)
    || (maneuver && maneuver !== 'ahead' && !confirmed)
    || ((maneuver === 'turn' || maneuver === 'exit') && !direction)) return;
  return data;
}

const point = (p: unknown) => Array.isArray(p) && p.length === 2 && p.every(Number.isFinite);
const id = (value: unknown) => typeof value === 'string' && /^[a-zA-Z0-9_-]{1,64}$/.test(value);

/** The device sends relative metres only. Never decode arbitrary image URLs. */
export function isFollowFrame(frame: FollowFrame): boolean {
  return !!frame && id(frame.id) && point(frame.position)
    && Array.isArray(frame.route) && frame.route.length <= 16384 && frame.route.every(point)
    && [frame.bearing, frame.view, frame.width, frame.ego, frame.at, frame.ttl].every(Number.isFinite)
    && frame.view > 0 && frame.width > 0 && frame.ego >= 0 && frame.ego <= 1
    && frame.ttl > 0 && frame.ttl <= 2000
    && (frame.png === undefined || (typeof frame.png === 'string' && frame.png.startsWith('iVBORw0KGgo')))
    && (frame.previous == null || (Array.isArray(frame.previous) && frame.previous.length === 3
      && id(frame.previous[0]) && point(frame.previous[1]) && Number.isFinite(frame.previous[2]) && frame.previous[2] > 0));
}
