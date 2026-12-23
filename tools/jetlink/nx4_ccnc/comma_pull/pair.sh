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
      420|421|42102|42902|421102|421202|421402) version=${3:-420};;
      *) echo 'expected Grid8 version 420, 421, 42102, 42902, 421102, 421202 or 421402' >&2; exit 2;;
    esac
    # The PX weights follow the second half of the unchanged r2 plan.
    tail=3276662
    case "$version" in
      42102) tail=0; pinned=;;
      42902) pinned=c32f37ca468e6000f88f5de090e825fc431071407c3c1decb00b705806f7b9b8;;
      421102) pinned=131ceca47292fd5089f25c9152b16e0a2f48c8cbd3cde3bba034a31b74c2bde5;;
      421202) pinned=87cc950f9617258caadd604877825bb8a884b82c183e5b4cdcc4d4ec0a6cfca5;;
      421402) tail=4656038; pinned=9d7d0728e778b81c0b0a1ace2e61c86081c672a3d770d14cda9a0bacfca98fe6;;
      *) tail=;;
    esac
    if test -n "$tail"; then
      first="$2/nx4-parallax-px$version.tar.gz"
      second="$2/nx4-noo-px$version.tar.gz"
      half=395003414
      for part in "$first" "$second"; do
        test -f "$part" && test ! -L "$part" || exit 2
      done
      test "$(wc -c <"$first")" -eq "$half"
      test "$(wc -c <"$second")" -eq "$((half + tail))"
      plan=$( { cat "$first"; head -c "$half" "$second"; } | sha256sum)
      test "${plan%% *}" = 59ff64e15c9d6271268b50298b9a29e82d80146a9282e3153bd5efea2df6aafa
      if test "$tail" -gt 0; then
        weights=$(tail -c "$tail" "$second" | sha256sum)
        test "${weights%% *}" = "$pinned"
      fi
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
  *) echo 'pair.sh init | seed DIRECTORY [420|421|42102|42902|421102|421202|421402] | enable HOST_PUBLIC_KEY | disable' >&2; exit 2;;
esac
