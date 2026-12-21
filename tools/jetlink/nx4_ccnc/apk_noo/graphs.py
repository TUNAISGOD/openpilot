"""Pinned identities for the two offline Springbock NOO v8 Get bodies."""
import hashlib
import json
from pathlib import Path
from typing import NamedTuple


class Graph(NamedTuple):
  profile: str
  stem: str
  spec: dict
  spec_sha: str

  def check(self, spec):
    canonical = json.dumps(spec, sort_keys=True, separators=(',', ':'), allow_nan=False)
    if hashlib.sha256(canonical.encode()).hexdigest() != self.spec_sha:
      raise ValueError(f'{self.profile} graph contract mismatch')
    return spec


# Both releases have the same checkpoint, metadata, bindings and slice map.
# Pin their full ModelSpec digests independently, including size and source SHA.
APK98 = Graph(
  'springbock_noo_v8_apk98_replay_v1', 'springbock_noo_v8',
  json.loads(Path(__file__).with_name('apk98-spec.json').read_bytes()),
  '922a067df87f981040955f5f5adcd9af776828a48382fdb1e7e6d6f6547f8fe7',
)
R2 = Graph(
  'springbock_noo_v8_apk100_r2_replay_v1', 'springbock_noo_v8_r2',
  {**APK98.spec, 'nbytes': 840_876_760, 'sha256': '0e42a00ec008efcce119cbafecf3f4924102316671b2625ca919a4bf8f5ba030'},
  '971d000842c000f152a1cf8d592e11c16b27ad74f2dfc66f4fda53e4b6aa1b23',
)
for graph in (APK98, R2):
  graph.check(graph.spec)


def sha256(path: Path) -> str:
  with path.open('rb') as stream:
    return hashlib.file_digest(stream, 'sha256').hexdigest()


def identify(path: Path) -> Graph:
  size = path.stat().st_size
  for graph in (APK98, R2):
    spec = graph.check(graph.spec)
    if size == spec['nbytes'] and sha256(path) == spec['sha256']:
      return graph
  raise ValueError('Expected the exact APK 98 or APK 100 r2 Get body')
