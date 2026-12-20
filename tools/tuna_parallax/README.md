# Parallax Personal 3.10.4 젯슨 패키지 검증과 복구

[젯슨 모델 선택 안내](../../docs/TUNA-RUST/Jetson.md) · [공식 배포 목록](https://github.com/ajouatom/openpilot/commit/a44c8c6b78ba21fd2a8194d5f37cdad6d176ff5a) · [광각 영상과 측면 이력 최적화](https://github.com/ajouatom/openpilot/commit/c335f5e14a242a2ea9f72f8769b19626d6877173)

기존 LS2 Nav 선택과 복귀 순서는 `orin-model`에 유지합니다. 새 선택은 콤마의 Jetlink 캐시(기본 `/data/jetlink`)에 `parallax-personal-v3104`로 따로 저장합니다. 3.10.2 준비용 설정은 사용하지 않습니다. 이전 버전과 카메라 ONNX가 같아도 호스트 정책이 다릅니다. [서명된 배포 정보](../../rust/crates/jetlink/data/parallax-release.json)와 [모델 규격](../../rust/crates/jetlink/data/parallax.json)을 함께 사용합니다.

## 적용 조건

### NX4 CCNC 전용 전환 모듈이 있는 젯슨

별도 엔진과 [전환 모듈](../jetlink/nx4_ccnc/px_link/README.md)을 미리 설치한 장치에서만 사용할 수 있습니다. Git Pull은 콤마4만 업데이트합니다. 기본 V8 서버와 기존 엔진은 보존하며, Parallax는 CCNC를 추가한 별도 로컬 실행본과 전용 캐시를 사용합니다. NOO 입력은 지원하지 않으며 당근크루즈모드도 자동 변경하지 않습니다.

1. 정차 후 P단에서 주행 보조를 해제하고 전원과 USB를 유지하세요. **당근웹 → 도구 → 모델 변경 → 젯슨 모델 → 변경**에서 **Parallax Personal 3.10.4**를 선택합니다.
2. 안내에 **기존 V8 서버와 NX4 CCNC 보조 연산이 유지**된다고 표시되는지 확인하세요. 공식 서버 교체 경고가 보이면 취소하세요. 연결이나 엔진 확인에 실패하면 기존 파일을 지우지 말고 연결 상태를 확인하세요.
3. 저장 후 젯슨은 켜 둔 채 **콤마4만 재부팅**하세요. 저장된 이름과 실제 Jetlink 실행 모델은 다를 수 있습니다. 실제 모델과 CCNC가 준비될 때까지 주행하지 마세요.
4. 복귀할 때는 같은 화면의 **이전 젯슨 모델로 복귀**를 누르고 콤마4만 재부팅하세요. 이전에 LS2 Nav를 사용했다면 실행 모델에 LS2 Nav가 다시 표시되는지 확인하세요.

### 일반 젯슨의 공식 설치 경로

- Jetson Orin USB, aarch64, L4T 36.4.7, TensorRT 10.3.0, 보호 저장 형식 1이 대상입니다. 기존 부팅 업데이트가 설치돼 있거나 해당 공식 호스트와 엔진이 이미 있어야 합니다. 서버가 준비되고 USB로 엔진 목록을 확인해야 합니다. 기본 콤마 Git Pull만으로 커스텀 젯슨에 부팅 업데이트 기능을 설치하지 않습니다.
- 주차 후 **당근웹 → 도구 → 외부 주행 모델 → 모델 변경 → Jetson Orin USB**에서 경고를 확인하고 선택합니다. 두 장치를 함께 재부팅하면 콤마가 서명된 배포 정보를 전송합니다. 젯슨의 기존 부팅 업데이트 서비스가 인터넷으로 내려받고 서명·크기·해시·호환성을 검증합니다. 엔진 생성과 시험 추론에 성공해야 활성화합니다. 준비 중에는 P단·정지·주행 보조 해제, 전원과 USB 연결을 유지하세요.
- 새 엔진이 필요한데 6개 이상이 보고되면 저장을 보류합니다. 오래된 서버는 호환되지 않거나 메타데이터가 없는 플랜을 누락할 수 있습니다. 기존 캐시와 저장 공간을 먼저 확인하세요.
- Jetlink v2에서 `carrot_parallax_v3104` 규격과 호스트 커밋 `c335f5e14a242a2ea9f72f8769b19626d6877173`을 확인하고 초기 추론 10회를 검증합니다. NOO 지도·내비 명령과 오디오 입력은 사용하지 않습니다. 광각 Y 영상의 2×2 합으로 평균과 밝기 변환을 한 번에 처리합니다. 젯슨은 측면 특징이 없는 시점에 최대 4프레임 전까지의 결과만 재사용합니다. 제어 응답은 별도이며 지연이 50 ms 이상이면 해당 후보를 버립니다.

## PC에서 검증

Python 3.11 이상을 사용합니다. 첫 명령은 cryptography로 Ed25519 서명과 두 파일, 번들 내부 커밋과 모델 규격을 검사합니다. 두 번째는 NumPy가 필요합니다. 고정 해시를 통과한 번들의 지정된 파일만 임시 폴더에 복사하여 실제 측면 이력의 4·5프레임 경계, 미래 프레임 배제, 초기화와 영상 전송을 시험합니다. 기기 설치는 진행하지 않습니다.

```sh
python3 -B tools/tuna_parallax/verify.py /path/to/precompiled-runtime.tar.gz /path/to/big_driving_supercombo.onnx
python3 -I -B tools/tuna_parallax/check_runtime.py /path/to/precompiled-runtime.tar.gz
cargo test --manifest-path rust/Cargo.toml --locked -p openpilot-jetlink -p openpilot-carrot-server --lib
node --test openpilot/selfdrive/carrot/web/tests/model_library.test.mjs
```

| 공식 파일 | 바이트 | SHA-256 |
|---|---:|---|
| precompiled-runtime.tar.gz | 70,073,435 | `39fb52da1e47b441919cce00e995f1651d284da26d77e36f270f816e2277bd65` |
| big_driving_supercombo.onnx | 766,236,295 | `74830595ed4276e9b897b3a38bb214f93fa58e684e1d1ccd3ee47241813e8be9` |

## 복귀와 NX4 전용 기능

공식 호스트에는 [NX4 CCNC 차선·주변 차량 보조 모듈](../jetlink/nx4_ccnc/README.md)이 없습니다. 전환 전 기존 V8 배포본, 적용한 패치와 복구 자료를 확보하세요. 공식 업데이트 서비스는 `/opt/carrot-jetlink/releases/<커밋>`에서 후보를 확인하고 성공하면 `current` 링크를 바꿉니다. `updates/previous.json`에는 종전 경로와 마지막 모델이 남습니다. 다음 적용 시 바뀔 수 있어 별도 복구 자료가 필요합니다. 검증에 실패하면 기존 릴리스를 유지하더라도 부팅 단계에서 추론이 보류될 수 있습니다.

주차 후 **이전 젯슨 모델로 복귀**를 누릅니다. 이 선택은 호스트 연결이 끊겨도 저장할 수 있습니다. 이미 적용했다면 두 장치를 함께 재부팅합니다. 기존 기본 배포 정보와 모델 선택으로 복귀합니다. NX4 전용 서버 패치가 필요하면 승인된 V8 복구 절차로 원래 배포본과 CCNC 모듈을 별도 복원하고 서버·모듈 해시와 `carrot_aux_v2` 응답을 확인하세요. 공식 서명 번들에 V8 패치를 덮어쓰거나 보호된 루트 파일시스템을 강제로 쓰기 가능하게 바꾸지 마세요.

실기 설치·복구, 실차 제어와 Jetlink 프레임 지연은 검증 전입니다.
