"""Run from tools/jetlink with python3 -B -m unittest test_compare_latency."""
import io
import json
import subprocess
import sys
import unittest
from pathlib import Path

if __package__:
  from . import compare_latency as tool
else:
  import compare_latency as tool

KEY = dict(frame_id=0, wire_seq=4)
HOST = dict(KEY, usb=dict(zip(tool.C4, (100, 110, 190, 200))))
JET = dict(KEY, **{k: 10**17 + i * 10 for i, k in enumerate(tool.JET)},
           thread_cpu_ns=0, runqueue_wait_ns=7, cuda_elapsed_us=1.25)


def run_rows(hosts, devices):
  return list(tool.compare(map(json.dumps, hosts), map(json.dumps, devices)))


class TestCompare(unittest.TestCase):
  def test_response_before_writer_wakes(self):
    host = dict(KEY, usb=dict(zip(tool.C4, (100, 255, 240, 250))))
    row, = run_rows([host], [JET])
    self.assertEqual(row['status'], 'matched')
    self.assertEqual(row['c4']['reader_overlap_ns'], 15)
    self.assertEqual(row['c4_roundtrip_ns'], 150)

  def test_rlog_extraction_and_zero_counters(self):
    if __package__:
      from .extract_latency import sample
    else:
      from extract_latency import sample
    context = dict(HOST, aux_messages=1, note='secret', usb=dict(HOST['usb'], write_retries=0, blob='private'))
    records = [sample(json.dumps({'msg': value})) for value in (
      dict(context, event='jetlinkUsbFrame'), dict(event='runtimeTiming', component='jetlinkd', peak_sample={'context': context}))]
    self.assertEqual(records[0], records[1])
    self.assertNotIn('secret', str(records))
    self.assertNotIn('private', str(records))
    row, = run_rows(records, [JET])
    self.assertEqual(row['c4']['aux_messages'], 1)
    self.assertEqual(row['c4']['write_retries'], 0)
    self.assertIsNone(sample('{"frame_id":22611}'))

  def test_unrelated_epochs(self):
    row, = run_rows([HOST], [JET])
    self.assertEqual(row['status'], 'matched')
    self.assertEqual(row['roundtrip_residual_ns'], 30)
    self.assertEqual(row['jetson']['submit_to_sync_ns'], 10)
    self.assertEqual(row['jetson']['cuda_elapsed_us'], 1.25)
    self.assertEqual(row['jetson']['thread_cpu_ns'], 0)
    self.assertEqual(row['jetson']['runqueue_wait_ns'], 7)
    shifted = dict(JET, **{k: JET[k] - 10**17 + 1 for k in tool.JET})
    self.assertEqual(run_rows([HOST], [shifted]), [row])

  def test_complementary_peak_and_owner(self):
    first = dict(KEY, usb=dict(write_first_submit_ns=100, write_last_done_ns=110))
    last = dict(KEY, usb=dict(write_first_submit_ns=0, read_first_ns=190, read_done_ns=200))
    peak = {'component': 'jetlinkd', 'peak_sample': {'context': last}, 'frame_id': 9}
    for msg in (peak, json.dumps(peak), {'runtimeTiming': {'jetlinkd': peak}}, {'runtimeTiming.jetlinkd': peak}):
      row, = run_rows([first, first, {'msg': msg}], [JET])
      self.assertEqual(row['status'], 'matched')
      self.assertEqual(row['c4_rows'], 3)
      self.assertEqual(row['roundtrip_residual_ns'], 30)

  def test_restart(self):
    for hosts, devices in (([HOST, dict(KEY, usb={'read_done_ns': 300})], [JET]), ([HOST], [JET, JET])):
      row, = run_rows(hosts, devices)
      self.assertEqual(row['status'], 'ambiguous')
      self.assertNotIn('roundtrip_residual_ns', row)

  def test_both_ids_required(self):
    rows = run_rows([HOST], [dict(JET, wire_seq=5), dict(JET, frame_id=1)])
    self.assertEqual([r['status'] for r in rows], ['missing_jetson', 'missing_c4', 'missing_c4'])

  def test_incomplete_or_invalid(self):
    for usb, status in (({'read_done_ns': 7}, 'partial'),
                        ({'write_first_submit_ns': 9, 'read_done_ns': 7}, 'invalid_order'),
                        ({'write_first_submit_ns': 9, 'read_done_ns': 10}, 'inconsistent_timing')):
      row, = run_rows([dict(KEY, usb=usb)], [JET])
      self.assertEqual(row['status'], status)
      self.assertNotIn('roundtrip_residual_ns', row)

  def test_redaction(self):
    errors = io.StringIO()
    lines = [b'\xff', 'secret', '{}', json.dumps(dict(HOST, location='secret'))]
    row, = tool.compare(lines, [json.dumps(dict(JET, serial='secret'))], errors)
    self.assertNotIn('secret', str(row) + errors.getvalue())
    self.assertEqual(json.loads(errors.getvalue())['skipped_c4'], 3)

  @unittest.skipUnless(sys.platform == 'linux', 'Linux file descriptors')
  def test_cli_utf8(self):
    data = json.dumps(dict(HOST, note='비공개'), ensure_ascii=False).encode()
    proc = subprocess.run([sys.executable, '-B', str(Path(tool.__file__)), '/dev/stdin', '/dev/null'],
                          input=data, capture_output=True, check=True)
    self.assertEqual(json.loads(proc.stdout)['status'], 'missing_jetson')
    self.assertNotIn('비공개', proc.stdout.decode())


class TestSendTiming(unittest.TestCase):
  def reply(self, **updates):
    row = dict(KEY, schema=2, mode='base', session_id='session-1', status=0, gpu_us=22695,
               queue_us=1155, total_us=23989, send_cpu_ns=105, model_sha256='1' * 64,
               **dict(zip(tool.SEND, [100, 200, 210, 230, 240, 270, 280])))
    row.update(updates)
    return row

  def test_every_policy_and_any_model(self):
    for mode in ['base', 'parallax407', 'springbock_noo_v8', 'future_policy']:
      row, = run_rows([HOST], [self.reply(mode=mode, payload='private')])
      self.assertEqual((row['status'], row['mode']), ('matched', mode))
      self.assertEqual(row['jetson']['send_lock_wait_ns'], 20)
      self.assertEqual(row['jetson']['usb_send_ns'], 30)
      self.assertEqual(row['jetson']['send_elapsed_ns'], 80)
      self.assertEqual(row['jetson']['status'], 0)
      self.assertNotIn('send_wait_ns', row['jetson'])
      self.assertNotIn('roundtrip_residual_ns', row)
      self.assertNotIn('private', str(row))

  def test_restart_same_frame_and_seq(self):
    rows = [self.reply(), self.reply(session_id='session-2', model_sha256='2'*64)]
    pair, = run_rows([HOST], rows)
    self.assertEqual(pair['status'], 'ambiguous')
    only, = tool.compare([json.dumps(HOST)], map(json.dumps, rows), session='session-2')
    self.assertEqual(only['model_sha256'], '2'*64)
    self.assertEqual(only['session_id'], 'session-2')

  def test_missing_lock_does_not_imply_zero(self):
    row, = run_rows([HOST], [self.reply(send_lock_ns=None, send_wait_ns=0, model_sha256=None)])
    self.assertEqual(row['status'], 'partial')
    self.assertNotIn('send_lock_wait_ns', row['jetson'])
    self.assertEqual(row['jetson']['send_wait_ns'], 0)
    self.assertNotIn('model_sha256', row)

  def test_reversed_timestamp(self):
    row, = run_rows([HOST], [self.reply(usb_send_done_ns=205)])
    self.assertEqual(row['status'], 'invalid_order')

  def test_keep_timings_without_inventing_a_peer(self):
    one, = run_rows([], [self.reply()])
    self.assertEqual(one['status'], 'missing_c4')
    self.assertEqual(one['jetson']['send_lock_wait_ns'], 20)
    two, = run_rows([HOST], [])
    self.assertEqual(two['status'], 'missing_jetson')
    self.assertEqual(two['c4']['write_last_done_to_read_first_ns'], 80)

  def test_send_failure_even_with_ok_header(self):
    for hosts, failed in (([HOST], True), ([], 1)):
      row, = run_rows(hosts, [self.reply(send_failed=failed)])
      self.assertEqual(row['jetson']['status'], 0)
      self.assertEqual(row['jetson']['send_failed'], 1)

  def test_optional_queued_and_cpu_estimate(self):
    pair, = run_rows([HOST], [self.reply(rx_queued_ns=70, send_cpu_ns=17)])
    self.assertEqual(pair['jetson']['rx_queued_to_dispatch_ns'], 30)
    self.assertEqual(pair['jetson']['send_non_cpu_estimate_ns'], 63)
    self.assertNotIn('send_wait_ns', pair['jetson'])
    plain, = run_rows([HOST], [self.reply()])
    self.assertNotIn('rx_queued_to_dispatch_ns', plain['jetson'])
    self.assertEqual(plain['jetson']['send_non_cpu_estimate_ns'], 0)
    invalid, = run_rows([HOST], [self.reply(rx_queued_ns=101)])
    self.assertEqual(invalid['status'], 'invalid_order')

  def test_slow_thresholds_and_missing_queue(self):
    def reasons(**fields):
      row, = run_rows([HOST], [self.reply(**fields)])
      return row.get('slow_reasons', [])
    self.assertEqual(reasons(send_done_ns=10_000_199), [])
    self.assertEqual(reasons(send_done_ns=10_000_200), ['send_ge_10ms'])
    self.assertEqual(reasons(send_failed=1), ['send_failed'])
    self.assertEqual(reasons(send_done_ns=50_000_100)[1], 'dispatch_to_send_done_ge_50ms')
    self.assertEqual(reasons(rx_queued_ns=60, send_done_ns=50_000_060)[1], 'rx_queued_to_send_done_ge_50ms')
