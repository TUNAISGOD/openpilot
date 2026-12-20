# 투싼 NX4용 Grid8 결합본 만들기

Parallax 4.0.7과 Springbock NOO v8은 같은 주행 ONNX를 사용합니다. USB 정책 키와 결합본은 서로 다릅니다. 두 모델 모두 20 Hz에서 8프레임(0.4초) 간격으로 과거 16개 지점을 읽습니다. NOO v8은 지도 입력과 젯슨 전용 `turn.plan`, `curb.plan`을 더 사용합니다. 내비 경로에 따라 조향이 달라질 수 있는 실험 기능입니다.

## PC에서 두 프로필 재현

Linux의 Python 3.12, git, GNU tar, gzip, cryptography, numpy, onnxruntime과 런타임 의존성이 필요합니다. ONNX가 Git LFS 포인터인지 확인하고 실제 파일을 준비하세요. 이 디렉터리의 `parallax-release.json`, `noo-release.json`에 명시된 번들을 각각 `$ASSETS/parallax.tar.gz`, `$ASSETS/noo.tar.gz`로 놓고 공통 모델 경로를 `MODEL`로 지정합니다. `OUT`은 Linux 파일시스템의 새 출력 디렉터리입니다.

```bash
set -euo pipefail
: "${OUT:?}" "${ASSETS:?}" "${MODEL:?}"
umask 022
for t in parallax noo; do
  python3 -I -B prepare.py "$t" "$ASSETS/$t.tar.gz" "$MODEL" "$OUT/$t"
  OPENBLAS_NUM_THREADS=1 OMP_NUM_THREADS=1 python3 -I -B test_session.py --selector "$OUT/$t/runtime"
  LC_ALL=C tar --sort=name --mtime=@0 --owner=0 --group=0 -C "$OUT/$t" -cf - runtime nx4-manifest.json \
    | gzip -1n > "$OUT/nx4-$t-grid8.tar.gz"
done
sha256sum "$OUT"/nx4-*-grid8.tar.gz
```

| 결합본 | SHA-256 |
|---|---|
| `nx4-parallax-grid8.tar.gz` | `6e2810fc81c4efbbdfcb56048ec1bfc0bab645f6cdc6f6e945d5ab993e8fc759` |
| `nx4-noo-grid8.tar.gz` | `9b8c969efd66153e8cbf2ce45222129f9d30daab5e977f0449fccaad7347c03a` |

`prepare.py`가 원본 서명, 번들·ONNX 해시와 규격을 검증하고 CCNC 보조 연산·메모리 정리·센서 모듈 결합 후 바뀐 8개 파일을 `nx4-manifest.json`에 기록합니다. 결합본은 서명되지 않은 로컬 변형입니다. 주행 ONNX와 기기별 주행 엔진은 압축 파일에 포함하지 않습니다.

## 검증 범위와 설치

PC 시험은 실제 정책 코드와 차선 ONNX를 사용합니다. 카메라, 검출기와 TensorRT 출력은 모의 값입니다. 두 결합본과 [NX4 주차 전환기](../px_link/README.md)를 준비한 뒤 실기 적용 승인을 별도로 받아야 합니다. 콤마4 Git Pull만으로 젯슨 엔진을 설치할 수 없습니다.

전환기 설치 후 V8·LS2 복귀와 CCNC, 실제 USB 프레임 지연, NOO의 지도 유무와 경로 변경, 운전자 감시를 확인해야 합니다. PC 시험으로 GPU 지연과 실제 주행 제어는 확인할 수 없습니다.
