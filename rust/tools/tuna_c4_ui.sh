#!/usr/bin/env bash
# Linux PC only. Use the same AGNOS toolchain environment as the TUNA runtime.
set -euo pipefail
cd "$(dirname "$0")/../.."
root=$PWD
target=aarch64-unknown-linux-gnu
app=$root/openpilot/selfdrive/carrot/webapp
ui=$root/openpilot/selfdrive/ui/onroad_native
out=${1:?path to a fresh UI staging directory}
[[ $out == /* && ! -e "$out" && ! -e /AGNOS && $(uname -m) == x86_64 ]]
: "${CARGO_TARGET_DIR:?absolute PC build directory}" "${CARROT_WEB_CAPNP_ROOT:?target Capn Proto usr directory}"
: "${CXX_aarch64_unknown_linux_gnu:?target C++ compiler}" "${AR_aarch64_unknown_linux_gnu:?target archiver}"
[[ $CARGO_TARGET_DIR == /* && $CARROT_WEB_CAPNP_ROOT == /* ]]
node "$app/web/apps/web/scripts/sync-catalog.mjs"
mkdir -p "$out"
export CXXSTDLIB_STATIC=1 CARROT_ONROAD_PC=0
build=(cargo build --locked --offline --target "$target" --release)
(cd "$ui"; "${build[@]}")
(cd "$app/../vision"; "${build[@]}" -p device --bin carrot-vision)
# capnpc is a host tool. Generate C++ with the version of the target SDK.
test "$(capnpc --version)" = "Cap'n Proto version 1.0.1"
export CARROT_WEB_NATIVE_DIR=$CARGO_TARGET_DIR/bridge-agnos
native=$CARROT_WEB_NATIVE_DIR
gen="$native/cereal/gen/cpp"
mkdir -p "$gen"
cereal=openpilot/cereal
car=opendbc_repo/opendbc/car
python3 "$cereal/services.py" > "$native/cereal/services.h"
capnpc --src-prefix="$cereal" --src-prefix="$car" --import-path="$car" \
    "$cereal"/{log,deprecated,custom}.capnp "$car/car.capnp" -o "c++:$gen"
compiler=("$CXX_aarch64_unknown_linux_gnu" -std=c++17 -O2 -fPIC -I"$native" -I"$gen"
          -I"$CARROT_WEB_CAPNP_ROOT/include" -Imsgq_repo -Iopenpilot)
"${compiler[@]}" -c msgq_repo/msgq/msgq.cc -o "$native/msgq.o"
"$AR_aarch64_unknown_linux_gnu" rcs "$native/libmsgq.a" "$native/msgq.o"
objects=()
for schema in log deprecated custom car; do
  "${compiler[@]}" -c "$gen/$schema.capnp.c++" -o "$native/$schema.o"
  objects+=("$native/$schema.o")
done
"$AR_aarch64_unknown_linux_gnu" rcs "$native/libcereal.a" "${objects[@]}"
cd "$app"
"${build[@]}" -p cereal-bridge --bin carrot-collector
"${build[@]}" -p carrot-web --features candidate --bin carrot-web
install -m755 "$CARGO_TARGET_DIR/$target/release"/{carrot-web,carrot-collector,carrot-vision,libcarrot_onroad.so} "$out/"
# pnpm run build uses host rustc for both wasm modules. Keep target link flags out of it.
(cd web; unset RUSTFLAGS CARGO_ENCODED_RUSTFLAGS; export CARGO_TARGET_DIR="$CARGO_TARGET_DIR/wasm"
 pnpm install --frozen-lockfile
 pnpm run build)
node --input-type=module -e 'import {stageStatic} from "./deploy/static.mjs"; stageStatic(process.argv[1])' "$out"
sha256sum "$root/openpilot/selfdrive/carrot_settings.json" | cut -d' ' -f1 > "$out/catalog.sha256"
