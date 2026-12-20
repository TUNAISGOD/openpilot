#!/usr/bin/env bash

export OMP_NUM_THREADS=1
export MKL_NUM_THREADS=1
export NUMEXPR_NUM_THREADS=1
export OPENBLAS_NUM_THREADS=1
export VECLIB_MAXIMUM_THREADS=1

# models get lower priority than ui
# - ui is ~5ms
# - modeld is 20ms
# - DM is 10ms
# in order to run ui at 60fps (16.67ms), we need to allow
# it to preempt the model workloads. we have enough
# headroom for this until ui is moved to the CPU.
export QCOM_PRIORITY=12

if [ -f /AGNOS ]; then
  # A restart can inherit the previous checkout's target from tmux.
  agnos_model="$(tr -d '\000\r\n' 2>/dev/null < /sys/firmware/devicetree/base/model | tr '[:upper:]' '[:lower:]')"
  case "${agnos_model#comma }" in
    tici|c3|tizi|c3x) export AGNOS_VERSION="19.8-carrot-bt1" ;;
    mici|c4) export AGNOS_VERSION="20.8-carrot-bt1" ;;
    *)
      # An older updater sourcing this checkout must not stage the C4 image.
      AGNOS_VERSION="$(< /VERSION)" || { return 1 2>/dev/null || exit 1; }
      export AGNOS_VERSION
      ;;
  esac
  unset agnos_model
elif [ -z "${AGNOS_VERSION:-}" ]; then
  export AGNOS_VERSION="19.8-carrot-bt1"
fi

export STAGING_ROOT="/data/safe_staging"
