# 투싼 NX4용 Parallax 4.2.0과 Springbock NOO v8 결합본 만들기

공식 Git `97bd415b4`의 배포 명세를 사용합니다. 두 프로필은 같은 주행 ONNX와 4.2.0 가중치를 쓰며, 20 Hz에서 8프레임(0.4초) 간격으로 과거 16개 지점을 읽습니다. 새 USB 규격은 좌우 사각지대 상태도 받습니다. NOO v8은 지도 입력과 젯슨 전용 `turn.plan`, `curb.plan`을 더 사용합니다. 내비 경로에 따라 조향이 달라질 수 있는 실험 기능입니다.

> 이 문서는 초기 4.2.0 패키지의 복구용 기록입니다. 아래 전환기와 시험을 그대로 재현하려면 `0b4e669e00110ccf29c6d34d0d4c1033619ea301`의 작업 사본을 사용하세요. 현재 전환기는 [4.2.1 준비본](../px421/README.md) 전용입니다.

## 공식 서명 원본

| 배포 명세 | 젯슨 런타임 소스 커밋 | 바이트 | 번들 SHA-256 |
|---|---|---:|---|
| [Parallax 4.2.0](parallax-release.json) | `6d4f9e6f251c6a53c878c83699210269f408e822` | 71,599,872 | `a098d631246aba2c54c57962ac26dbbc3aa80dd81c84871b678454b08cc5e626` |
| [Springbock NOO v8 · PX 4.2.0](noo-release.json) | `8259e3e08d88c8cd92d128e48feec5351acb3869` | 139,450,435 | `92dbe7e7309d9211f2232ca2a6d4e566fe9d6d326864eb043886b3a2b33d861a` |

공통 `big_driving_supercombo.onnx`는 766,236,295바이트이며 SHA-256은 `74830595ed4276e9b897b3a38bb214f93fa58e684e1d1ccd3ee47241813e8be9`입니다. 두 번들의 `parallax_v4.npz`는 `9a9f503c6e0e12f3a30549aeb10092e571b8e739652fe8c544e85c93e970d248`입니다.

## PC에서 두 프로필 재현

Linux의 Python 3.12, Git, GNU tar, gzip, cryptography, numpy, onnxruntime과 런타임 의존성이 필요합니다. 이 디렉터리에서 실행합니다. 위 명세의 `bundle.url`로 받은 파일을 각각 `$ASSETS/parallax.tar.gz`, `$ASSETS/noo.tar.gz`로 놓고 `model.url`의 공통 ONNX 원본 경로를 `MODEL`로 지정합니다. `OUT`은 Linux 파일시스템의 새 출력 디렉터리입니다. [서명 검증 도구](../../../tuna_parallax/README.md)로 원본만 따로 검사할 수도 있습니다.

```bash
set -euo pipefail
: "${OUT:?}" "${ASSETS:?}" "${MODEL:?}"
umask 022
for t in parallax noo; do
  python3 -I -B prepare.py "$t" "$ASSETS/$t.tar.gz" "$MODEL" "$OUT/$t"
  OPENBLAS_NUM_THREADS=1 OMP_NUM_THREADS=1 python3 -I -B test_session.py --selector "$OUT/$t/runtime"
  LC_ALL=C tar --sort=name --mtime=@0 --owner=0 --group=0 -C "$OUT/$t" -cf - runtime nx4-manifest.json \
    | gzip -1n > "$OUT/nx4-$t-px420.tar.gz"
done
sha256sum "$OUT"/nx4-*-px420.tar.gz
python3 -I -B ../package_selector.py "$OUT/grid8-timing.tar" > "$OUT/grid8-timing.tar.sha256"
```

| NX4 결합본 | 바이트 | SHA-256 |
|---|---:|---|
| `nx4-parallax-px420.tar.gz` | 74,583,574 | `18acc527b92b4de5805bfb46e48a90c29cdbcf80d5e4956cb8c5eef8c25465f5` |
| `nx4-noo-px420.tar.gz` | 142,605,381 | `76bbe36376fd6ecd370e4f13d885beda7e23e0f8e9abc6d7d27b652eb6d100f1` |

`prepare.py`가 원본 서명, 번들·ONNX·가중치·NOO 보조 엔진 해시와 규격을 검증합니다. CCNC 보조 연산·메모리 정리·센서 모듈 결합 후 바뀐 8개 파일을 `nx4-manifest.json`에 기록합니다. 결합본은 서명되지 않은 로컬 변형입니다. 주행 ONNX와 기기별 주행 엔진은 압축 파일에 포함하지 않습니다. 전환기는 위 결합본 두 개의 해시를 확인합니다. 구형 4.0.7 묶음과 섞어 쓰지 마세요.

## 검증 범위와 설치

PC 시험은 실제 정책 코드와 차선 ONNX를 사용합니다. 프로필별 36프레임에 좌우 사각지대 입력을 넣고 NOO에서는 경로 추가·변경·해제도 확인합니다. 카메라, 검출기와 TensorRT 출력은 모의 값입니다. 두 결합본과 [NX4 주차 전환기](../px_link/README.md)를 준비한 뒤 실기 적용 승인을 별도로 받아야 합니다. 콤마4 Git Pull만으로 젯슨 엔진을 설치할 수 없습니다.

전환기 설치 후 V8·LS2 복귀와 CCNC, 실제 USB 프레임 지연, NOO의 지도 유무와 경로 변경, 운전자 감시를 확인해야 합니다. PC 시험으로 GPU 지연과 실제 주행 제어는 확인할 수 없습니다.
