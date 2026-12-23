#!/usr/bin/env python3
"""PC only. Store the three files of a signed Jetson release on the comma 4.

A Git Pull in Carrot Web then uses them instead of downloading. Only files named
by their SHA-256 in /data/jetson-pull/cache are written. The Jetson, the pairing
keys, `enabled` and the Git checkout are never touched, and nothing is installed.
"""
import argparse
import base64
import hashlib
import json
from pathlib import Path
import re
import shutil
import subprocess
import sys
import time

ROOT = '/data/jetson-pull'
REPO = '/data/openpilot'
LOCK = '/tmp/carrot_repo_update.lock'  # Held by Carrot Web during a Git Pull.
SPEC = 'tools/jetlink/nx4_ccnc/jetson-release.json'
FEATURE = 'rust/crates/carrot-server/src/tools/offline_pull.rs'
MARGIN = 1 << 30
CHUNK = 64 << 20
WAIT = 10

# Runs as `sh -c SCRIPT stage ACTION ...`. `state` and `size` change nothing. A lost
# connection leaves the lock after five minutes at the latest.
REMOTE = r'''
set -eu
umask 077
root=@ROOT@ repo=@REPO@ cache=$root/cache
fail() { echo "ERROR $1"; exit 3; }
size() {
  if [ -L "$1" ]; then echo other
  elif [ -f "$1" ]; then stat -c %s "$1"
  elif [ -e "$1" ]; then echo other
  else echo 0; fi
}
hash() { sha256sum "$1" | cut -c1-64; }
locked() {
  (: >>@LOCK@) 2>/dev/null || fail lock
  exec 9>>@LOCK@
  flock -n 9 || { echo BUSY; exit 4; }
}
if [ -L "$root" ] || [ -L "$cache" ] || [ ! -d "$cache" ] || [ ! -w "$cache" ]; then fail cache; fi
action=$1 sha=$2; shift 2
part=$cache/$sha.part
case $action in
state)
  echo "FREE $(($(stat -f -c '%a * %S' "$cache")))"
  echo "HEAD $(git -C "$repo" rev-parse HEAD 2>/dev/null || :)"
  echo "LIST $(git -C "$repo" show "HEAD:@SPEC@" 2>/dev/null || :)"
  echo "SIG $(git -C "$repo" show "HEAD:@SPEC@.sig" 2>/dev/null || :)"
  active=$(cat "$repo/rust/.device-built" 2>/dev/null || :)
  git -C "$repo" cat-file -e "$active:@FEATURE@" 2>/dev/null && echo "OFFLINE yes" || echo "OFFLINE no"
  while [ $# -gt 0 ]; do
    sha=$1 total=$2; shift 2
    part=$cache/$sha.part full=no digest=-
    [ "$(size "$cache/$sha")" = "$total" ] && [ "$(hash "$cache/$sha")" = "$sha" ] && full=yes
    now=$(size "$part")
    [ "$full" = yes ] || [ "$now" = other ] || [ "$now" = 0 ] || [ "$now" -gt "$total" ] || digest=$(hash "$part")
    echo "FILE $sha $full $now $digest"
  done;;
size) echo "SIZE $(size "$part")";;
put)
  locked
  [ "$1" != 0 ] || rm -f "$part"
  [ "$(size "$part")" = "$1" ] || { echo "SIZE $(size "$part")"; exit 0; }
  timeout -k 5 300 cat >>"$part" || :
  echo "SIZE $(size "$part")";;
finish)
  locked
  [ "$(size "$part")" = "$1" ] || fail size
  if [ "$(hash "$part")" != "$sha" ]; then rm -f "$part"; echo BAD; exit 0; fi
  chmod 600 "$part"
  sync "$part"
  mv -fT "$part" "$cache/$sha"
  echo DONE;;
*) fail action;;
esac
'''


class Refused(Exception):
  pass


def require(ok, message):
  if not ok:
    raise Refused(message)


def digest(path, length=None):
  h = hashlib.sha256()
  with path.open('rb') as f:
    while (length is None or length) and (block := f.read(1 << 20 if length is None else min(1 << 20, length))):
      h.update(block)
      length = None if length is None else length - len(block)
  return h.hexdigest()


def load(folder):
  """The same list format as the comma and the receiver accept. Every byte is checked here first."""
  listed, sig = folder / 'jetson-release.json', folder / 'jetson-release.json.sig'
  require(listed.is_file() and sig.is_file(), f'서명된 배포 목록이 없습니다: {folder}')
  raw = listed.read_bytes().rstrip(b'\r\n')
  sig = sig.read_bytes().strip()
  require(re.fullmatch(rb'[0-9a-f]{128}', sig), '서명 형식 오류')
  require(0 < len(raw) <= 2048 and raw.isascii() and b'\n' not in raw and b'\r' not in raw, '배포 목록 형식 오류')
  try:
    release = json.loads(raw)
    files = release['files']
    require(set(release) == {'target', 'serial', 'files'} and release['target'] == 'nx4-jetson-grid8-v2' and
            type(release['serial']) is int and release['serial'] > 1 and len(files) == 3, '배포 목록 형식 오류')
    version = re.fullmatch(r'nx4-parallax-px([0-9]{3,6})\.tar\.gz', files[1]['name'])
    require(version and [f['name'] for f in files] ==
            ['grid8-timing.tar', files[1]['name'], f'nx4-noo-px{version[1]}.tar.gz'], '배포 파일 이름 오류')
    for f, limit in zip(files, (2, 512, 512), strict=True):
      require(set(f) == {'name', 'size', 'sha256'} and type(f['size']) is int and 0 < f['size'] <= limit << 20 and
              re.fullmatch('[0-9a-f]{64}', f['sha256']), '배포 목록 형식 오류')
  except (KeyError, TypeError, ValueError) as error:
    raise Refused('배포 목록 형식 오류') from error
  sums = folder / 'SHA256SUMS'
  if sums.exists():
    known = dict(reversed(line.split(maxsplit=1)) for line in sums.read_text('ascii').splitlines() if line.strip())
    known = {name.lstrip('*'): sha for name, sha in known.items()}
    for f in files:
      require(known.get(f['name']) == f['sha256'], f'SHA256SUMS와 배포 목록이 다릅니다: {f["name"]}')
  for f in files:
    path = folder / f['name']
    require(path.is_file() and path.stat().st_size == f['size'] and digest(path) == f['sha256'],
            f'PC 파일의 크기 또는 SHA-256이 배포 목록과 다릅니다: {path}')
    print(f'PC 확인: {f["name"]} ({f["size"] / 1e6:.1f} MB)')
  return raw, sig, release['serial'], files


class Comma:
  def __init__(self, ssh, host):
    require(re.fullmatch(r'[A-Za-z0-9][A-Za-z0-9._@-]*', host), 'SSH 이름 형식 오류')
    self.prefix = [ssh, '-T', '-oBatchMode=yes', '-oConnectTimeout=15', '-oServerAliveInterval=10',
                   '-oServerAliveCountMax=3', host]

  def run(self, action, *args, source=None, length=0, sent=lambda n: None):
    """The answer lines, or None when the connection failed."""
    script = REMOTE
    for name in ('ROOT', 'REPO', 'LOCK', 'SPEC', 'FEATURE'):
      script = script.replace(f'@{name}@', globals()[name])
    # Encoded, so that neither Windows nor the login shell can change a quote.
    text = base64.b64encode(script.encode()).decode()
    command = f'sh -c "$(echo {text} | base64 -d)" stage {action} ' + ' '.join(str(a) for a in args)
    child = subprocess.Popen([*self.prefix, command], stdin=subprocess.PIPE, stdout=subprocess.PIPE)
    try:
      while length and (block := source.read(min(1 << 20, length))):
        child.stdin.write(block)
        length -= len(block)
        sent(len(block))
      child.stdin.close()
    except OSError:
      pass
    out = child.stdout.read().decode('utf-8', 'replace').splitlines()
    child.stdout.close()
    code = child.wait()
    if code == 3 and out:
      raise Refused({'ERROR cache': '콤마4에 젯슨 연동 캐시 폴더가 없거나 쓸 수 없습니다. 최초 연동(pair.sh)을 먼저 완료하세요.'}
                    .get(out[-1], f'콤마4 응답: {out[-1]}'))
    if code == 4 and out == ['BUSY']:
      return out
    return out if code == 0 and out else None

  def one(self, action, *args, **kwargs):
    out = self.run(action, *args, **kwargs)
    return out[-1] if out else None

  def state(self, files):
    out = self.run('state', '-', *(v for f in files for v in (f['sha256'], f['size'])))
    require(out, '콤마4에 SSH로 연결할 수 없습니다.')
    info = dict((line + ' ').split(' ', 1) for line in out if not line.startswith('FILE '))
    found = {row[1]: row[2:] for row in (line.split() for line in out if line.startswith('FILE '))}
    require({'FREE', 'HEAD', 'LIST', 'SIG', 'OFFLINE'} <= set(info) and set(found) == {f['sha256'] for f in files},
            '콤마4 응답 형식 오류')
    return {k: v.strip() for k, v in info.items()}, found


def upload(comma, path, f, offset):
  sha, size = f['sha256'], f['size']
  shown = -1
  done = offset

  def sent(n):
    nonlocal shown, done
    done += n
    if (percent := done * 100 // size) // 5 > shown // 5 or shown < 0:
      shown = percent
      print(f'  {f["name"]} {done / 1e6:.1f} / {size / 1e6:.1f} MB ({percent}%)', flush=True)

  stalls = 0
  lost = False
  with path.open('rb') as source:
    while offset < size:
      source.seek(offset)
      done = offset
      answer = comma.one('put', sha, offset, source=source, length=min(CHUNK, size - offset), sent=sent)
      if answer == 'BUSY':
        # After a lost connection our own previous command can still hold it.
        require(lost, '콤마4에서 Git Pull 또는 빌드가 실행 중입니다. 끝난 뒤 다시 실행하세요.')
      elif answer is None:
        lost = True
        answer = comma.one('size', sha)
      now = int(answer[5:]) if answer and re.fullmatch('SIZE [0-9]+', answer) else None
      require(answer != 'SIZE other' and (now is None or now <= size), f'콤마4의 임시 파일이 비정상입니다: {sha}.part')
      stalls = 0 if now is not None and now > offset else stalls + 1
      require(stalls < 40 if lost else stalls < 3, '전송이 진행되지 않습니다. 다시 실행하면 받은 부분부터 이어집니다.')
      if stalls:
        time.sleep(WAIT)
      if now is not None:
        offset = now
  for _ in range(40):
    answer = comma.one('finish', sha, size)
    if answer not in (None, 'BUSY') or not lost and answer == 'BUSY':
      break
    lost = True
    time.sleep(WAIT)
    if answer is None and comma.state([f])[1][sha][0] == 'yes':
      answer = 'DONE'
      break
  require(answer != 'BAD', f'콤마4에서 SHA-256이 달라 저장하지 않고 지웠습니다. 다시 실행하세요: {f["name"]}')
  require(answer == 'DONE', '콤마4에서 마지막 검증을 끝내지 못했습니다. 다시 실행하면 이어집니다.')


def advice(info, raw, sig):
  if info['LIST'].encode() != raw or info['SIG'].encode() != sig:
    return ('콤마4의 현재 버전(HEAD)은 이 젯슨 배포를 아직 포함하지 않습니다. 콤마4를 인터넷에 연결해 당근웹 Git Pull로 '
            '콤마4 업데이트를 한 번 받아야 합니다. 이때 젯슨 파일은 새로 받지 않고 저장된 파일을 씁니다.')
  if info['OFFLINE'] != 'yes':
    return ('콤마4의 현재 버전(HEAD)이 이 젯슨 배포를 포함합니다. 지금 실행 중인 콤마4 버전은 오프라인 적용을 지원하지 않으므로 '
            'Git Pull을 누를 때 인터넷 연결이 필요합니다. 젯슨 파일은 새로 받지 않습니다.')
  return ('콤마4의 현재 버전(HEAD)이 이 젯슨 배포를 포함합니다. 인터넷이 없어도 P단 정차(또는 시동 꺼짐), JetlinkMode 0 상태에서 '
          '당근웹 → 도구 → Git Pull을 누르면 젯슨에 적용됩니다.')


def stage(folder, comma, dry_run):
  raw, sig, serial, files = load(folder)
  info, found = comma.state(files)
  todo = []
  for f in files:
    full, now, part = found[f['sha256']]
    if full == 'yes':
      print(f'콤마4에 이미 있음(검증됨): {f["name"]}')
      continue
    # Continue only behind bytes that are the beginning of this very file.
    offset = int(now) if now.isdigit() and 0 < int(now) <= f['size'] else 0
    if offset and digest(folder / f['name'], offset) != part:
      offset = 0
    todo.append((f, offset))
    print(f'보낼 파일: {f["name"]} {(f["size"] - offset) / 1e6:.1f} MB' + (f' ({offset / 1e6:.1f} MB부터 이어서)' if offset else ''))
  # A part that is started again is removed first, so its space comes back.
  need = sum(f['size'] - offset for f, offset in todo)
  back = sum(int(found[f['sha256']][1]) for f, offset in todo if not offset and found[f['sha256']][1].isdigit())
  free = int(info['FREE'])
  print(f'콤마4 여유 공간: {free / 2**30:.2f} GiB, 전송 {need / 2**30:.2f} GiB + 여유 1 GiB 필요')
  require(not todo or free + back >= need + MARGIN, '콤마4 저장 공간이 부족합니다.')
  if dry_run:
    print('확인만 했습니다(--dry-run). 콤마4에 쓴 내용은 없습니다.')
  else:
    for f, offset in todo:
      upload(comma, folder / f['name'], f, offset)
      print(f'콤마4 저장·검증 완료: {f["name"]}')
    print(f'젯슨 배포 {serial}번 파일 3개가 콤마4에 모두 있습니다.')
  print(advice(info, raw, sig))


def main():
  parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
  parser.add_argument('folder', type=Path, help='서명된 배포 폴더 (예: nx4-jetson-7)')
  parser.add_argument('--host', default='comma4-ts', help='SSH 설정 이름 (기본 comma4-ts)')
  # On WSL the Windows client has the keys and the host names.
  parser.add_argument('--ssh', default=shutil.which('ssh.exe') or 'ssh', help='SSH 실행 파일')
  parser.add_argument('--dry-run', action='store_true', help='PC와 콤마4 상태만 확인')
  args = parser.parse_args()
  try:
    stage(args.folder, Comma(args.ssh, args.host), args.dry_run)
  except (Refused, OSError) as error:
    sys.exit(f'중단: {error}')


if __name__ == '__main__':
  main()
