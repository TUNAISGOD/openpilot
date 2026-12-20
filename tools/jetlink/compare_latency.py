"""Compare UTF-8 Jetlink diagnostics offline, one JSON object per key.

  python3 tools/jetlink/compare_latency.py c4.jsonl jetson.jsonl > comparison.jsonl

Use paired captures from one session. Conflicting C4 timestamps or multiple
Jetson rows for a key are ambiguous. Disjoint C4 fragments are complementary.
Restarts without observable key conflicts cannot be detected.

Durations use ns unless marked _us. For legacy captures, roundtrip_residual_ns
subtracts Jetson rx_first through send_start from C4 write_first_submit
through read_done. It includes both directions and host scheduling. USB send
completion can overlap host receive, so it is not subtracted separately.
"""
import argparse
import json
import math
import re
import sys
from collections import Counter

C4 = ('write_first_submit_ns', 'write_last_done_ns', 'read_first_ns', 'read_done_ns')
JET = ('rx_first_ns', 'rx_done_ns', 'lock_ns', 'engine_start_ns', 'submit_ns',
       'sync_ns', 'feedback_ns', 'send_start_ns', 'send_done_ns')
DURATIONS = ('thread_cpu_ns', 'runqueue_wait_ns', 'cuda_elapsed_us', 'rx_cpu_ns', 'rx_wait_ns',
             'rx_reads', 'dropped')
COUNTERS = ('write_attempts', 'write_retries', 'write_short', 'read_chunks', 'read_retries', 'read_pending_retries',
            'write_cpu_ns', 'read_cpu_ns', 'write_runqueue_wait_ns', 'read_runqueue_wait_ns',
            'aux_messages', 'aux_dispatch_us')
DETAIL = ('dispatch_ns', 'lock_start_ns', 'converted_ns', 'finite_ns')


def c4_context(row):
  msg = row.get('msg')
  if isinstance(msg, str) and msg.lstrip().startswith('{'):
    msg = json.loads(msg)
  if isinstance(msg, dict):
    row = msg
  for name in ('runtimeTiming.jetlinkd', 'runtimeTiming', 'jetlinkd'):
    if isinstance(row.get(name), dict):
      row = row[name]
  if row.get('component', 'jetlinkd') != 'jetlinkd' and 'peak_sample' in row:
    return {}
  if 'peak_sample' in row:
    return row['peak_sample']['context']
  return row


# Schema 2 instruments the common reply path, without modifying the TensorRT runtime.
SEND = ('dispatch_ns', 'send_start_ns', 'send_lock_start_ns', 'send_lock_ns',
        'usb_send_start_ns', 'usb_send_done_ns', 'send_done_ns')
METRICS = ('status', 'send_failed', 'gpu_us', 'queue_us', 'total_us', 'send_cpu_ns', 'send_wait_ns',
           'thread_cpu_ns', 'runqueue_wait_ns', 'dropped', 'slow_dropped')


def index(lines, is_c4, session=None):
  samples, counts, ambiguous = {}, Counter(), set()
  skipped = 0
  for line in lines:
    try:
      row = json.loads(line)
      if is_c4:
        row = c4_context(row)
      v2 = not is_c4 and row.get('schema') == 2
      if session is not None and (not v2 or row.get('session_id') != session):
        continue
      key = row['frame_id'], row['wire_seq']
      if any(type(n) is not int or n < 0 for n in key):
        raise ValueError
      source = row['usb'] if is_c4 else row
      if not isinstance(source, dict):
        raise ValueError
      values = {}
      fields = C4 + COUNTERS if is_c4 else JET + DETAIL + DURATIONS
      if v2:
        fields = ('rx_queued_ns',) + SEND + METRICS
        values['schema'] = 2
        for tag in ('session_id', 'mode', 'model_sha256'):
          value = row.get(tag)
          if isinstance(value, str) and re.fullmatch(r'[a-zA-Z0-9_.:-]{1,96}', value):
            if tag != 'model_sha256' or re.fullmatch('[a-f0-9]{64}', value):
              values[tag] = value
      for field in fields:
        n = (row if field.startswith('aux_') else source).get(field)
        if field == 'send_failed' and type(n) is bool:
          n = int(n)
        if type(n) is int and (n > 0 or (n == 0 and field in DURATIONS + COUNTERS + METRICS)):
          values[field] = n
        elif field == 'cuda_elapsed_us' and type(n) is float and math.isfinite(n) and n >= 0:
          values[field] = n
    except (AttributeError, KeyError, TypeError, ValueError):
      skipped += 1
      continue
    sample = samples.setdefault(key, {})
    if counts[key] and (not is_c4 or any(sample.get(k, v) != v for k, v in values.items())):
      ambiguous.add(key)
    counts[key] += 1
    sample.update(values)
  return samples, counts, ambiguous, skipped


def intervals(sample, fields):
  stamps = [sample[k] for k in fields if k in sample]
  if stamps != sorted(stamps):
    raise ValueError
  return {f'{a[:-3]}_to_{b}': sample[b] - sample[a]
          for a, b in zip(fields, fields[1:]) if a in sample and b in sample}


def compare(c4_lines, jetson_lines, errors=None, *, session=None):
  hosts, hc, ha, hs = index(c4_lines, True)
  devices, dc, da, ds = index(jetson_lines, False, session)
  if hs or ds:
    print(json.dumps({'skipped_c4': hs, 'skipped_jetson': ds}), file=errors or sys.stderr)
  for key in sorted(hosts.keys() | devices.keys()):
    result = dict(frame_id=key[0], wire_seq=key[1], c4_rows=hc[key], jetson_rows=dc[key])
    if key in ha or key in da:
      yield dict(result, status='ambiguous', ambiguous_c4=key in ha, ambiguous_jetson=key in da)
      continue
    h, d = hosts.get(key, {}), devices.get(key, {})
    try:
      # The reader runs independently and can finish before the writer is scheduled again.
      result['c4'] = intervals(h, C4[:2])
      result['c4'].update(intervals(h, (C4[0], C4[2], C4[3])))
      if C4[1] in h and C4[2] in h:
        delta = h[C4[2]] - h[C4[1]]
        result['c4']['write_last_done_to_read_first_ns' if delta >= 0 else 'reader_overlap_ns'] = abs(delta)
      if d.get('schema') == 2:
        timing = intervals(d, ('rx_queued_ns',) + SEND)
        for name, alias in (('send_lock_start_to_send_lock_ns', 'send_lock_wait_ns'),
                            ('usb_send_start_to_usb_send_done_ns', 'usb_send_ns')):
          if name in timing:
            timing[alias] = timing.pop(name)
        timing.update({k: d[k] for k in METRICS if k in d})
        if 'send_done_ns' in d and 'send_start_ns' in d:
          timing['send_elapsed_ns'] = d['send_done_ns'] - d['send_start_ns']
        reasons = ['send_failed'] if d.get('send_failed') else []
        if timing.get('send_elapsed_ns', -1) >= 10_000_000:
          reasons.append('send_ge_10ms')
        start = 'rx_queued' if 'rx_queued_ns' in d else 'dispatch'
        if 'send_done_ns' in d and start + '_ns' in d:
          elapsed = d['send_done_ns'] - d[start + '_ns']
          timing[start + '_to_send_done_ns'] = elapsed
          if elapsed >= 50_000_000:
            reasons.append(start + '_to_send_done_ge_50ms')
        if reasons:
          result['slow_reasons'] = reasons
        # The CPU clock brackets a slightly wider span. Never report a
        # negative difference or attribute the gap to the scheduler alone.
        if 'send_cpu_ns' in d and 'send_elapsed_ns' in timing:
          timing['send_non_cpu_estimate_ns'] = max(0, timing['send_elapsed_ns'] - d['send_cpu_ns'])
        result.update({k: d[k] for k in ('schema', 'session_id', 'mode', 'model_sha256') if k in d})
        result['jetson'] = timing
      else:
        result['jetson'] = intervals(d, JET)
    except ValueError:
      yield dict(result, status='invalid_order')
      continue
    result['c4'].update({k: h[k] for k in COUNTERS if k in h})
    if C4[0] in h and C4[-1] in h:
      result['c4_roundtrip_ns'] = h[C4[-1]] - h[C4[0]]
    if key not in hosts or key not in devices:
      yield dict(result, status='missing_c4' if key not in hosts else 'missing_jetson')
      continue
    if d.get('schema') == 2:
      required = SEND + ('mode', 'session_id', 'status')
      missing = [k for k in C4 if k not in h] + [k for k in required if k not in d]
      result['status'] = 'partial' if missing else 'matched'
      if missing:
        result['missing_fields'] = missing
      yield result
      continue
    result['jetson'].update({k: d[k] for k in DURATIONS if k in d})
    try:
      for steps in (('rx_done_ns', 'dispatch_ns', 'lock_start_ns', 'lock_ns'),
                    ('sync_ns', 'converted_ns', 'finite_ns', 'feedback_ns')):
        result['jetson'].update(intervals(d, steps))
    except ValueError:
      yield dict(result, status='invalid_order')
      continue
    missing = [k for k in C4 if k not in h] + [k for k in JET if k not in d]
    result['status'] = 'partial' if missing else 'matched'
    if missing:
      result['missing_fields'] = missing
    if C4[0] in h and C4[-1] in h and 'rx_first_ns' in d and 'send_start_ns' in d:
      result['jetson_rx_to_send_start_ns'] = d['send_start_ns'] - d['rx_first_ns']
      residual = result['c4_roundtrip_ns'] - result['jetson_rx_to_send_start_ns']
      if residual < 0:
        result['status'] = 'inconsistent_timing'
      else:
        result['roundtrip_residual_ns'] = residual
    yield result


def main():
  parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
  parser.add_argument('c4')
  parser.add_argument('jetson')
  parser.add_argument('--session', help='select one schema 2 Jetson session before pairing')
  args = parser.parse_args()
  try:
    with open(args.c4, 'rb') as host, open(args.jetson, 'rb') as device:
      for row in compare(host, device, session=args.session):
        print(json.dumps(row, allow_nan=False))
  except OSError:
    parser.error('cannot read inputs or write output')


if __name__ == '__main__':
  main()
