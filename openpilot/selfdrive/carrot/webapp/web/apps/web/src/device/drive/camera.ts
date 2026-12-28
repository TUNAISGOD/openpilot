import { createSignal } from 'solid-js';
import { supportsFeature, type Capabilities } from '@carrot/protocol';

/** `device` follows the CarrotVisionCamera setting. The others only count for this browser. */
export const cameras = ['device', 'road', 'wide', 'driver'] as const;
export type CameraChoice = typeof cameras[number];

const key = 'cw-vision-camera-v1';

function saved(): CameraChoice {
  try {
    const value = localStorage.getItem(key);
    return cameras.find(camera => camera === value) ?? 'device';
  } catch { return 'device'; }
}

export function createCamera(features: () => Capabilities | undefined) {
  const [camera, setCamera] = createSignal<CameraChoice>(saved());
  const supported = () => supportsFeature(features(), 'road_cameras' as Parameters<typeof supportsFeature>[1]);
  return {
    supported, camera,
    path: () => '/api/v1/drive/video' + (supported() ? '?camera=' + camera() : ''),
    choose(next: CameraChoice) {
      setCamera(next);
      try {
        if (next === 'device') localStorage.removeItem(key);
        else localStorage.setItem(key, next);
      } catch { /* Until the page closes. */ }
    },
  };
}

export type CameraSource = ReturnType<typeof createCamera>;
