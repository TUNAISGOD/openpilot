# 투싼 NX4용 Parallax 4.0.7 / Springbock NOO v8 준비본

TUNA-RUST b0b69bf3 기준으로 carrot-wip 683732e..04c3bc80의 변경을 검토했다.
이 디렉터리는 PC 검증용이다. 차량에 복사하거나 기존 V8·3.10.4 전환기에 등록하지 않는다.
기존 모델, CCNC, 모드 0~3, 운전자 감시 및 CAN/DBC 동작은 그대로다.

## Grid8 호환성

20 Hz에서 8프레임(0.4초)마다 과거 16개 지점을 읽는다. 두 서명본의 가중치와
USB 기능 키가 변경됐다. 기존 v407 및 3.10.4와 섞어 쓰지 않는다.
지도 입력을 사용하는 NOO v8은 Parallax와 별도 프로필이다.
공식 C3X 전용 raylib 보정 변경은 콤마4 Rust UI에 적용하지 않는다.

## PC에서 두 프로필 재현

Linux의 Python 3.12, git, cryptography, numpy, onnxruntime 및 각 런타임 의존성이 필요하다.
각 release JSON에 지정된 bundle과 공통 모델을 준비한다. 저장소의 실제 LFS 파일도 필요하다.
아래 명령은 이 디렉터리에서 실행한다. OUT 아래의 프로필 경로는 새 경로여야 한다.

```sh
set -eu
: "${OUT:?}" "${ASSETS:?}" "${MODEL:?}"
for t in parallax noo; do
  python3 -I -B prepare.py "$t" "$ASSETS/$t.tar.gz" "$MODEL" "$OUT/$t"
  python3 -I -B test_session.py "$OUT/$t/runtime"
done
```

원본의 Ed25519 서명, 모델·번들 SHA-256 및 런타임 규격을 확인한다.
CCNC 보조 연산·메모리 정리·센서 모듈 결합 후 바뀐 8개 파일을 검사하고
nx4-manifest.json에 기록한다. 결과물은 서명되지 않은 로컬 변형이다.
주행 ONNX와 기기별 엔진은 별도다. NOO에는 turn.plan과 curb.plan이 추가된다.
모의 USB 시험은 실제 차선 ONNX와 정책 코드에 가상 카메라·검출기·TensorRT 출력을 사용한다.
지도에 따른 실제 조향 및 GPU 처리 시간은 확인할 수 없다.

## Rust 준비 범위와 적용 전 확인

저장소 루트에서 Rust 1.94로 독립 시험을 실행한다.

```sh
rustc --edition=2021 --test rust/crates/card/src/cruise/parallax/px407.rs -o /tmp/card407-test && /tmp/card407-test
rustc --edition=2021 --test rust/crates/jetlink/src/px407_wire.rs -o /tmp/wire407-test && /tmp/wire407-test
```

- 모드 3 LFA 대기 전환, 교차로 통과, 커브·정지 선행차 감속 후보를 독립 판정한다.
  기존 회전·분기 종료는 8초, 새 교차로 출발은 9초다. 미세 음수 속도 허용은 제외했다.
- 모델 해시만으로 정책을 선택하지 않는다. USB 규격, 지도 입력, 초기 예측,
  차선·도로 경계·선행차 표시용 응답을 검증한다. 표시용 선행차를 제어에 쓰지 않는다.
- Rust 코덱과 구간 선택 어댑터를 포함했다. 기존 버스에서 검증된 Grid8 세션 정보를 제공하지 않으므로 실차 제어에 사용하지 않는다. 연결 전에 세션·프레임 대응, 예열 및
  복귀, 모드별 제어 한계, 운전자 감시 경고 유지와 실로그를 검증해야 한다.
- 당근웹 선택·경고, 콤마4 화면, 전용 Jetson 전환기와 복구 경로는 추가 통합이 필요하다.
  NOO v8은 Jetson 전용 실험판이며 내비 경로에 따라 조향이 바뀔 수 있다.
  기존 엔진 및 CCNC 보존, 실기 지연 50ms 이하, ARM64 빌드와 검증 전 배포하지 않는다.
