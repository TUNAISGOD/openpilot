#!/usr/bin/env bash
# PC only. Reproduce the unsigned NX4 set and reject any change to split NOO v8.
set -euo pipefail
umask 022
if [[ $# != 4 ]]; then
  echo "usage: bash build.sh PARALLAX_421.tar.gz NOO_420.tar.gz MODEL.onnx NEW_OUTPUT_DIR" >&2
  exit 2
fi
here=$(cd "$(dirname "$0")" && pwd)
model=$3
out=$4
mkdir -- "$out"
export OMP_NUM_THREADS=1 OPENBLAS_NUM_THREADS=1
build_profile() {
  local name=$1 version=$2 bundle=$3
  python3 -I -B "$here/../px420/prepare.py" --version "$version" "$name" "$bundle" "$model" "$out/$name"
  python3 -I -B "$here/../px420/test_session.py" --selector "$out/$name/runtime"
  LC_ALL=C tar --sort=name --mtime=@0 --owner=0 --group=0 -C "$out/$name" -cf - runtime nx4-manifest.json \
    | gzip -1n > "$out/nx4-$name-px421.tar.gz"
}
build_profile parallax 421 "$1"
build_profile noo 420 "$2"
python3 -I -B "$here/../package_selector.py" "$out/grid8-timing.tar"
python3 -I -B - "$here" "$out" <<'PY'
import hashlib
import json
from pathlib import Path
import runpy
import sys

here, out = map(Path, sys.argv[1:])
manifest = runpy.run_path(str(here.parent / 'comma_pull/sign_release.py'))['manifest'](out, 2, '421')
draft = 'jetson-release.unsigned.json'
if manifest != (here / draft).read_bytes():
  raise SystemExit('The package set differs from the reviewed draft')
files = json.loads(manifest)['files']
original = json.loads((here.parent / 'pull_update/initial-release.json').read_bytes())['files'][2]
if files[2] != {**original, 'name': 'nx4-noo-px421.tar.gz'}:
  raise SystemExit('Unexpected change to the original NOO v8 archive')
(out / draft).write_bytes(manifest)
checks = [item['sha256'] + '  ' + item['name'] for item in files]
checks.append(hashlib.sha256(manifest).hexdigest() + '  ' + draft)
(out / 'SHA256SUMS').write_text('\n'.join(checks) + '\n')
PY
(cd "$out" && sha256sum -c SHA256SUMS)
