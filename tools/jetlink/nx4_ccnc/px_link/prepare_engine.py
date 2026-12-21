"""Unprivileged Grid8 build/probe worker. Invoked in a fresh interpreter for each policy."""
import json
import os
from pathlib import Path
import pwd
import runpy
import sys
from types import SimpleNamespace


def check(ok, detail):
  if not ok:
    raise RuntimeError(detail)


def probe(host, spec, plan):
  import numpy as np
  import onnxruntime as ort
  from jetlink.server import ccnc_lane_aux as aux
  from jetlink.server.session import P, Session, px

  # Exercise the real CPU provider as well as the exact runtime's GPU policy.
  options = ort.SessionOptions()
  options.intra_op_num_threads = 2
  lane = ort.InferenceSession(str(aux.MODEL), options, providers=['CPUExecutionProvider'])
  outputs = lane.run(['color', 'type'], {lane.get_inputs()[0].name: np.zeros((1, 3, 128, 128), np.float32)})
  check([v.shape for v in outputs] == [(1, 3), (1, 5)] and all(np.isfinite(v).all() for v in outputs), 'CCNC lane probe')
  engine = host._load_engine(plan)
  try:
    host.loaded = host._warm(engine, spec)
  except BaseException:
    engine.close()
    raise
  replies = []

  def receive(kind, seq, parts, flags=0):
    check(kind == P.Msg.INFER_RESP and P.unpack_infer_resp(parts[0])[:2] == (seq, P.Status.OK), 'bad inference')
    row = parts[1]
    check(row.shape == (px.REPLY,) and np.isfinite(row).all(), 'invalid Grid8 reply')
    replies.append(row[px.PREFIX])

  session = Session(SimpleNamespace(protocol_version=2, send=receive), host)
  try:
    session._greet(SimpleNamespace(seq=0, payload=json.dumps({'client': {px.CAPABILITY: px.SPEC_SHA}}).encode()))
    packed = np.zeros(spec.packed_nelem, '<f4')
    packed[8] = 1  # desire[8], traffic convention[2], action[2]
    for frame in range(1, 37):
      sample = np.zeros(px.WIRE, '<f4')
      sample[:px.MOTION] = px.motion(2, 10., 0., False, False, frame, 1_000_000_000 + frame * 50_000_000,
                                    left_blindspot=frame == 12, right_blindspot=frame == 24)
      px.add_sensors(sample, np.zeros((2, 80, 80), np.uint8), None)
      if px.V8 and 16 <= frame <= 32:
        sample[px.SPEED] = 10.
        sample[px.ROUTE.start] = 1. if frame < 25 else 2.
        sample[px.COMMAND.start + (10 if frame < 25 else 15)] = sample[px.PIXELS.start] = 1.
      context = packed.tobytes() + sample.tobytes()
      if px.V8:
        context = b''.join(px.compact_noo(memoryview(context), spec))
      body = P.pack_infer_req(frame) + bytes(spec.warped_nbytes) + context
      session._infer(host.loaded, SimpleNamespace(seq=frame, payload=memoryview(body)))
    check(len(replies) == 36 and replies[-1] == 2, 'Grid8 did not produce a forecast')
  finally:
    session.close()


def worker(action, root, mode, wire, model, tag):
  check(os.getuid() != 0 and os.getuid() == pwd.getpwnam('jetlink').pw_uid, 'jetlink account required')
  runtime = root / mode / 'runtime'
  runpy.run_path(str(runtime / 'tools/jetlink/server.py'))
  from jetlink.server.backends.trt import TrtBackend
  from jetlink.server.cache import EngineCache
  from jetlink.server.session import EngineHost, px
  from jetlink.spec import ModelSpec, spec_from_onnx

  spec = ModelSpec.from_dict(json.loads((runtime / 'openpilot/selfdrive/modeld/jetlink/jetson_model.json').read_bytes()))
  px.validate(spec)
  check(px.CAPABILITY == wire, 'Grid8 policy mismatch')
  backend = TrtBackend()
  check(backend.tag() == tag, 'TensorRT or GPU mismatch')
  cache = EngineCache(root / ('scratch' if action == 'build' else 'cache'), backend)
  entry = cache.entry(spec.sha256)
  if action == 'build':
    check(not entry.path.exists() and spec_from_onnx(str(model), spec.frame_skip).to_dict() == spec.to_dict(), 'ONNX mismatch')
    # Passing the full spec selects the signed runtime's low-memory Orin builder.
    backend.build(model, entry.path, meta_extra={'spec': spec.to_dict()},
                  report=lambda stage, frac, detail: print(stage, f'{frac:.0%}', detail, flush=True))
  elif action == 'probe':
    check(entry.exists and entry.meta()['spec'] == spec.to_dict(), 'prebuilt engine required')
    host = EngineHost(cache)
    try:
      probe(host, spec, entry.path)
    finally:
      host.close()
    print('Grid8 GPU / CCNC probe OK:', mode, flush=True)
  else:
    raise ValueError(action)


if __name__ == '__main__':
  worker(sys.argv[1], Path(__file__).resolve().parent, sys.argv[2], sys.argv[3], Path(sys.argv[4]), sys.argv[5])
