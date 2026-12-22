#!/bin/sh
# Run as the account that runs carrot-server. No personal SSH credentials.
set -eu
umask 077
root=/data/jetson-pull
case "${1:-}" in
  init)
    test ! -L "$root"
    mkdir -p "$root/cache"
    test ! -L "$root/cache"
    chmod 700 "$root" "$root/cache"
    if ! test -e "$root/id_ed25519"; then
      ssh-keygen -q -t ed25519 -N '' -C nx4-pull -f "$root/id_ed25519"
    fi
    ssh-keygen -y -f "$root/id_ed25519"
    ;;
  enable)
    # Pass the host public key obtained via the existing trusted management path.
    test -f "$root/id_ed25519"
    test -f "$2"
    read -r kind key rest <"$2"
    test "$kind" = ssh-ed25519
    printf '%s %s\n' "$kind" "$key" | ssh-keygen -lf - >/dev/null
    printf 'nx4-jetson %s %s\n' "$kind" "$key" >"$root/hosts.new"
    if test -e "$root/known_hosts"; then
      cmp "$root/hosts.new" "$root/known_hosts"
    fi
    mv "$root/hosts.new" "$root/known_hosts"
    : >"$root/enabled"
    ;;
  seed)
    test -d "$root/cache"
    case "${3:-420}" in
      420|421|42102) version=${3:-420};;
      *) echo 'expected Grid8 version 420, 421 or 42102' >&2; exit 2;;
    esac
    if test "$version" = 42102; then
      first="$2/nx4-parallax-px42102.tar.gz"
      second="$2/nx4-noo-px42102.tar.gz"
      for part in "$first" "$second"; do
        test -f "$part" && test ! -L "$part" || exit 2
        test "$(wc -c <"$part")" -eq 395003414
      done
      plan=$(cat "$first" "$second" | sha256sum)
      test "${plan%% *}" = 59ff64e15c9d6271268b50298b9a29e82d80146a9282e3153bd5efea2df6aafa
    fi
    for asset in grid8-timing.tar "nx4-parallax-px$version.tar.gz" "nx4-noo-px$version.tar.gz"; do
      file="$2/$asset"
      digest=$(sha256sum "$file")
      digest=${digest%% *}
      cp "$file" "$root/cache/$digest.part"
      mv "$root/cache/$digest.part" "$root/cache/$digest"
    done
    ;;
  disable)
    rm -f "$root/enabled"
    ;;
  *) echo 'pair.sh init | seed DIRECTORY [420|421|42102] | enable HOST_PUBLIC_KEY | disable' >&2; exit 2;;
esac
