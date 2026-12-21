"""Run on a freshly prepared runtime with python -I -B test_session.py path/to/runtime."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import queue
import sys
import tempfile
import threading
from types import SimpleNamespace as NS
from unittest.mock import Mock, patch

HERE = Path(__file__).resolve().parent
SERVER = 'third_party/jetlink/jetlink/server'
GRAPH = 'openpilot/selfdrive/modeld/jetlink/jetson_model.json'


def exercise(root, cache_root, selector=False):
  import numpy as np
  os.environ.update(CCNC_AUX_MODEL_DIR=str(cache_root / "cache"), CCNC_AUX_GPU='0')
  sys.path.insert(0, str(root / 'tools/jetlink'))
  import server
  from jetlink import deferred_map, output_projection, request_chunks
  from jetlink.server import ccnc_lane_aux as aux
  from jetlink.server.session import Loaded, ModelSpec, P, Request, Session, px
  from jetlink.transport.base import LinkError, Message
  from jetlink.transport.tcp import TcpTransport
  from jetlink.transport.usbbulk import UsbBulkTransport
  sys.path.insert(0, str(HERE.parent / 'px_link'))
  import nx4_px_link as link
  import prepare_engine

  assert server.ROOT == root and Path(aux.__file__).parent == root / SERVER
  assert aux.usable(), 'Requires NumPy and ONNX Runtime'
  assert (aux.LOAD, aux.STATE, aux.CHUNK, aux.REQUEST, aux.RESPONSE) == tuple(range(0x4010, 0x4015))
  replies = queue.Queue()
  host = Mock(lock=threading.Lock(), sleep_after=0, loaded=None)
  host.backend.describe.return_value = {'backend': 'trt', 'runtime_version': '10.3.0'}
  host.telemetry.read.return_value = {}
  host.cache.inventory.return_value = []
  host.status.return_value = {'state': 'ready'}
  host.loaded_sha.return_value = None

  def connect(transport, cls=server.CarrotSession):
    def record(kind, seq, parts=(), flags=0):
      assert active.send_lock.locked()
      replies.put((kind, seq, b''.join(parts)))
    transport.send = record
    transport.recv = Mock(side_effect=LinkError('offline'))
    with patch('host_usb.BulkInput'), patch.object(server, 'SessionLease', return_value=None), \
         patch.object(server, 'HostForwarder', return_value=None), patch.object(server, 'health_worker', return_value=None):
      active = cls(transport, host)
    return active

  def send(kind, seq, body=b''):
    session.handle(Message(kind, seq, 0, memoryview(body)))

  def receive(kind, seq):
    actual, token, data = replies.get(timeout=10)
    assert (actual, token) == (kind, seq), (actual, token, kind, seq)
    return data

  def hello(*, jetson=True, contract=px.SPEC_SHA, capability=px.CAPABILITY, old_client=False):
    client = {'name': 'jetlinkd-rs', 'nonce': '00ffff00', capability: contract, output_projection.CAPABILITY: output_projection.descriptor(),
              deferred_map.CAPABILITY: deferred_map.descriptor()}
    if selector and not old_client:
      client[link.READY] = True
    is_file = Path.is_file
    with patch.object(Path, 'is_file', lambda p: jetson if str(p) == '/etc/nv_tegra_release' else is_file(p)):
      send(P.Msg.HELLO_REQ, 1, json.dumps({'client': client}).encode())
    response = json.loads(receive(P.Msg.HELLO_RESP, 1))
    assert response['carrot_aux_v1'] is response['carrot_aux_v2']
    assert response['carrot_aux_v1'] is (session._ccnc is not None)
    return response

  load = aux.encode({'sha256': 'a' * 64, 'nbytes': 6})
  for cls in (Session, server.CarrotSession):
    session = connect(TcpTransport(Mock()), cls)
    try:
      assert hello()['carrot_aux_v1'] is False
      send(aux.LOAD, 80, load)
      send(aux.CHUNK, 81, aux.encode({'sha256': 'a' * 64, 'offset': 0}, b'abc'))
      send(aux.REQUEST, 82, aux.encode({'id': 2}))
      assert session.last_seq == 1 and replies.empty() and not aux.MODEL_DIR.exists()
    finally:
      session.close()
  print('TCP, including read-ahead TCP, cannot advertise or dispatch CCNC')

  session = connect(UsbBulkTransport(None), Session)
  try:
    send(aux.LOAD, 99, load)
    assert session.last_seq == 0 and replies.empty()
    assert hello(jetson=False)['carrot_aux_v1'] is False
    with patch.object(aux, 'usable', return_value=False):
      assert hello()['carrot_aux_v1'] is False
    session.t.protocol_version = 3
    assert hello()['carrot_aux_v1'] is False
    session.t.protocol_version = 2
    assert hello()['carrot_aux_v1'] is True
  finally:
    session.close()
  print('Direct USB requires a runtime HELLO, Jetson, protocol 2 and auxiliary dependencies')

  usb = UsbBulkTransport(None)
  usb.peer = 'usb'
  cls = server.CarrotSession
  mode = link.NOO if px.V8 else link.PX
  if selector:
    sys.path.insert(0, str(HERE.parent))
    with patch.dict(os.environ, JETLINK_TIMING='1'), patch.object(threading.Thread, 'start'):
      import frame_timing
    with patch.object(link, 'activation', return_value='1:123'):
      cls = link.session_type(cls, P, UsbBulkTransport, mode, LinkError, frame_timing)
  session = connect(usb, cls)
  release = threading.Event()
  try:
    assert isinstance(session.t, server.ReadAheadTransport)
    if selector:
      from jetlink.server import host_sensors
      session.telemetry.health = Mock()
      session.telemetry.health.read.return_value = {}
      with patch.object(host_sensors, 'sensor_worker', return_value=NS(read=lambda: {'gpu_percent': 0, 'fan_rpm': 0})):
        host_sensors.attach_sensors(session.telemetry, usb)
    with patch.object(link, 'validate'):
      if selector and px.V8:
        original = hello(old_client=True)
        assert original[link.READY_420] == [link.NOO] and link.READY not in original
        assert original['carrot_springbock_noo_v8_px420_bsd'] == link.SPEC
        standard = hello(capability='carrot_parallax_v420_bsd', old_client=True)
        assert not any(key.startswith(link.POLICY_PREFIXES) for key in standard)
        assert not session._parallax_negotiated
      info = hello()
      if selector:
        assert info[link.CAP] == mode and set(info[link.READY]) == set(link.WIRE)
        assert info['telemetry']['carrot_sensors'] == {'gpu_percent': 0, 'fan_rpm': 0}
        host.request.return_value = {'state': 'ready', 'sha256': link.MODEL}
        send(P.Msg.ENGINE_REQ, 2, json.dumps({'sha256': link.MODEL, 'nbytes': link.SIZE, 'frame_skip': 4}).encode())
        assert json.loads(receive(P.Msg.ENGINE_RESP, 2))['state'] == 'ready'
        info = hello()
    assert info[px.CAPABILITY] == px.SPEC_SHA and info['carrot_aux_v1'] and info['carrot_host'] == 'jetson'
    assert info['carrot_source_commit'] == link.SOURCES[mode] and px.CAPABILITY == link.WIRE[mode]
    for extension in (output_projection, deferred_map, request_chunks):
      assert info[extension.CAPABILITY] == extension.descriptor()
    worker = session._ccnc
    lane = aux.MODEL.read_bytes()
    digest = hashlib.sha256(lane).hexdigest()
    send(aux.LOAD, 2, aux.encode({'sha256': digest, 'nbytes': len(lane)}))
    assert aux.decode(receive(aux.STATE, 2))[0]['state'] == 'ready'
    send(aux.LOAD, 2, load)
    send(aux.REQUEST, 1, aux.encode({'id': 99}))
    send(aux.CHUNK, 3, b'bad')
    send(P.Msg.PING, 3)
    assert session.last_seq == 3 and replies.empty() and not worker._uploads

    # Hold a simulated detector in the real heavy executor while the real lane ONNX and
    # Parallax policy run. check_aux.py covers actual YOLOX weights and chunk uploads.
    started = threading.Event()

    def detect(names, inputs):
      started.set()
      assert release.wait(10)
      return [np.full((1, 1, 85), inputs['images'].item(), np.float32)]

    detector = 'b' * 64
    worker._models[detector] = NS(heavy=True, input_name='images', input_elems=1, input_shape=(1,),
                                  output_names={'output'}, device='test', session=NS(run=detect))
    send(aux.REQUEST, 4, aux.encode({'id': 70, 'sha256': detector, 'input': 'u8', 'outputs_dtype': 'f16',
                                    'outputs': ['output']}, b'\xff'))
    assert started.wait(5)
    send(aux.REQUEST, 5, aux.encode({'id': 71, 'sha256': digest, 'outputs': ['color', 'type']}, bytes(3 * 128 * 128 * 4)))
    head, data = aux.decode(receive(aux.RESPONSE, 5))
    assert head['id'] == 71 and head['ok'] and [o['shape'] for o in head['outputs']] == [[1, 3], [1, 5]]
    assert len(data) == 32 and np.isfinite(np.frombuffer(data, '<f4')).all()

    spec = ModelSpec.from_dict(json.loads((root / GRAPH).read_bytes()))
    policy = px.HostPolicy(spec)
    engine = Mock(last_gpu_us=0)
    engine.run.return_value = {'outputs': np.zeros(spec.output_nelem, np.float32)}
    inputs = {'traffic_convention': np.array([1., 0.], np.float32)}
    backend = policy
    if px.V8:
      from concurrent.futures import ThreadPoolExecutor
      from jetlink.noo_host import Policy
      inputs.update(action_t=np.zeros(2, np.float32), desire=np.zeros(8, np.float32))
      backend = object.__new__(Policy)
      backend.stock, backend.px = engine, policy
      backend.executor = ThreadPoolExecutor(max_workers=1)
      backend.history = np.zeros(1, np.float32)
      buffers = {key: np.zeros_like(value) for key, value in inputs.items()}
      buffers.update(stock_outputs=np.zeros(spec.output_nelem, np.float32), view_39=np.zeros(16384, np.float16),
                     nav_map=np.zeros(65536, np.uint8), navigation=np.zeros(47, np.float32))
      for key in ('state_map_features_q', 'state_navigation_features_q'):
        buffers[key] = np.zeros(1, np.float32)
      backend.turn = NS(host_input=buffers.__getitem__, run=lambda: {
        'lateral_values': np.zeros(166), 'steering_candidate': np.zeros((1, 1)),
        'next_state_map_features_q': np.zeros(1), 'next_state_navigation_features_q': np.zeros(1)})
      backend.reset()
    host.loaded = Loaded(spec.sha256, spec, engine, Mock(), inputs, backend)
    session.request = Request(spec.sha256, spec.nbytes, spec.frame_skip)
    motion = px.motion(2, 10., 0., False, False, 17, 1_000_000_000, left_blindspot=True, right_blindspot=True)
    assert motion[3] == 12
    frame = P.pack_infer_req(17) + bytes(spec.warped_nbytes + spec.packed_nbytes) + motion.tobytes()
    if px.V8:
      frame += bytes((px.PIXELS.start - px.MOTION) * 4)
    send(P.Msg.INFER_REQ, 6, frame)
    data = receive(P.Msg.INFER_RESP, 6)
    assert P.unpack_infer_resp(data)[:2] == (17, P.Status.OK)
    assert len(data) == P.INFER_RESP_SIZE + 4 * px.REPLY and policy.runner.context.last_frame_id == 17
    assert policy.runner.context.blindspot == (True, True)
    if selector:
      timing = frame_timing._writer.pending.get_nowait()
      assert (timing['mode'], timing['wire_seq'], timing['frame_id'], timing['model_sha256']) == (mode, 6, 17, link.MODEL)
      assert timing['dispatch_ns'] <= timing['usb_send_start_ns'] <= timing['usb_send_done_ns'] <= timing['send_done_ns']
    release.set()
    head, data = aux.decode(receive(aux.RESPONSE, 4))
    assert head['id'] == 70 and head['ok'] and head['outputs_dtype'] == 'f16'
    assert len(data) == 170 and np.all(np.frombuffer(data, '<f2') == 1.) and session.last_seq == 6
    if selector:
      assert session._lane_ok and not session._observed
      row = np.zeros(px.REPLY, np.float32)
      row[px.PREFIX] = 2
      parts = (P.pack_infer_resp(18, P.Status.OK, 0, 0, 0), row)
      with patch('builtins.print') as marker:
        session._send(P.Msg.INFER_RESP, 6, parts)
        receive(P.Msg.INFER_RESP, 6)
        marker.assert_called_once_with(link.PROBES[mode], '1:123', flush=True)
    print('Lane and Parallax replies precede a blocked detector response and keep their own sequences')

    send(aux.LOAD, 7, load)
    assert aux.decode(receive(aux.STATE, 7))[0]['state'] == 'need_upload'
    part = next(aux.MODEL_DIR.glob('*.part'))
    chunk = aux.encode({'sha256': 'a' * 64, 'offset': 0}, b'abc')
    send(aux.CHUNK, 8, chunk)
    send(aux.CHUNK, 8, chunk)
    assert replies.empty() and part.exists()
    with patch.object(link, 'validate'):
      assert px.CAPABILITY not in hello(contract='wrong')
    if selector:
      assert not session._observed
    assert worker.closed and not part.exists() and session.last_seq == 1
    worker.send(aux.RESPONSE, 4, (b'late',))
    session.request = Request(spec.sha256, spec.nbytes, spec.frame_skip)
    send(P.Msg.INFER_REQ, 2, frame)
    assert P.unpack_infer_resp(receive(P.Msg.INFER_RESP, 2))[1] == P.Status.BAD_SHAPE
    engine.run.assert_called_once()
    if selector:
      # Exercise the device probe with both real CPU policies and the fake GPU.
      if px.V8:
        backend.curb = NS(run=lambda *args: [np.zeros((1, 33), np.float32)])
        stage_turn = backend._stage_turn
        routes = []

        def stage(wire, inputs):
          assert threading.current_thread() is not threading.main_thread()
          active = stage_turn(wire, inputs)
          routes.append(active)
          return active

        backend._stage_turn = stage
      host._warm.return_value = host.loaded
      prepare_engine.probe(host, spec, Path('synthetic.plan'))
      assert engine.run.call_count == 37
      ctx = policy.runner.context
      assert (ctx.past_count, ctx.past_stride, ctx.lamp_width, ctx.lamp_count) == (16, 2, 160, 36)
      assert np.flatnonzero(ctx.lamp_buf[:36, 5]).tolist() == [11]
      assert np.flatnonzero(ctx.lamp_buf[:36, 6]).tolist() == [23]
      if px.V8:
        assert routes == [None] * 15 + [((1, 0, 0, 0), 10)] * 9 + [((2, 0, 0, 0), 15)] * 8 + [None] * 4
        assert backend.last_route is None and not buffers['nav_map'].any()
        print('NOO worker staged no map, left, changed route/right and cancellation while keeping the stock bindings')
      with patch.object(link, 'validate'):
        target = link.PX if px.V8 else link.NOO
        response = hello(capability=link.WIRE[target])
        assert response[link.CAP] == mode and not set(link.WIRE.values()).intersection(response)
        assert not session._parallax_negotiated
        try:
          send(P.Msg.HELLO_REQ, 2, json.dumps({'client': {'name': 'jetlinkd-rs', 'nonce': '00ffff00',
                                                         link.READY: True, link.WIRE[target]: link.SPEC},
                                              link.SELECT: target, link.PARKED: True}).encode())
        except LinkError as error:
          assert 'fresh USB' in str(error)
        else:
          raise AssertionError('post-inference handover reused a USB session')
      print('Grid8 HELLO, sensors, send timing, CPU lane and 36 simulated frames including left/right BSD checked:', mode)
    current = session._ccnc
    host.session = session
  finally:
    release.set()
    session.close()
    if px.V8 and "backend" in locals() and hasattr(backend, "executor"):
      backend.executor.shutdown(wait=True)
  current.send(aux.STATE, 9, (b'late',))
  assert current.closed and replies.empty() and host.session is None
  print('Replays, partial uploads, stale callbacks, incompatible Parallax handover and shutdown checked')


if __name__ == '__main__':
  if not sys.flags.isolated or not __debug__:
    raise RuntimeError('Run with python -I and without -O')
  parser = argparse.ArgumentParser(description=__doc__)
  parser.add_argument('bundle', type=Path)
  parser.add_argument('--selector', action='store_true')
  args = parser.parse_args()
  with tempfile.TemporaryDirectory() as cache:
    exercise(args.bundle.resolve(strict=True), Path(cache), args.selector)
