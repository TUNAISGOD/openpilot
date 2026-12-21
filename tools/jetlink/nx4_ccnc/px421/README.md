# NX4 Jetson용 Parallax 4.2.1 준비본

일반 **Parallax만 4.2.1**로 올립니다. Springbock NOO v8은 기존 분리형 4.2.0 구성과 가중치를 유지합니다. 일반 Parallax는 공식 Git `23e807d05`, NOO v8은 `97bd415b4`의 서명된 Jetson 배포 명세로 검증합니다. 두 모델의 공통 주행 ONNX, 2,214개 응답 값의 배열과 차량 제어 조건은 그대로입니다. APK .98용 통합 모델과 이후 별도 조향·액션 변경은 포함하지 않습니다.

기존 수신기는 두 파일의 버전 접미사가 같아야 설치합니다. 따라서 `nx4-noo-px421.tar.gz`는 전송할 때만 쓰는 이름입니다. 내용은 초기 배포 `nx4-noo-px420.tar.gz`와 같은 142,605,381바이트이며 SHA-256은 `76bbe36376fd6ecd370e4f13d885beda7e23e0f8e9abc6d7d27b652eb6d100f1`입니다. NOO 원본, 4.2.0 가중치, `turn.plan`·`curb.plan`과 USB 정책 키를 유지합니다.

## 원본과 대상 기기

| 명세 | Jetson 소스 | 바이트 | 원본 번들 SHA-256 |
|---|---|---:|---|
| [Parallax](parallax-release.json) | `a13462183fecceab35199ae8169fa4d896ede6a1` | 71,601,384 | `5d9a78502cf57effa31e17814e08aa63e3f4da45d361ced3661d6ef55d071633` |
| [Springbock NOO v8](../px420/noo-release.json) | `8259e3e08d88c8cd92d128e48feec5351acb3869` | 139,450,435 | `92dbe7e7309d9211f2232ca2a6d4e566fe9d6d326864eb043886b3a2b33d861a` |

- Jetson Orin Nano Super, L4T 36.4.7, TensorRT 10.3.0, 보호된 V8 memfix 전용입니다.
- 주행 ONNX 766,236,295바이트의 SHA-256은 `74830595ed4276e9b897b3a38bb214f93fa58e684e1d1ccd3ee47241813e8be9`입니다.
- 기존 NOO v8의 `parallax_v4.npz` SHA-256은 `9a9f503c6e0e12f3a30549aeb10092e571b8e739652fe8c544e85c93e970d248`입니다.
- 일반 Parallax 4.2.1의 `parallax_v4.npz` SHA-256은 `1a6d35942efb7add6a7ada28188f8328379e4dd79c9313d71a7515affcdf6ee5`입니다.

## PC 재현

Linux에서 Python 3.12 이상, cryptography, NumPy, ONNX Runtime과 Jetlink 런타임 의존성, Git, GNU tar, gzip을 준비합니다. 위 명세의 `bundle.url` 두 원본을 일반 Parallax 4.2.1과 기존 NOO v8 순으로 지정합니다. `MODEL`은 양쪽 명세에 공통인 `model.url`의 원본입니다. `OUT`에 아직 존재하지 않는 Linux 로컬 경로를 지정하고 이 디렉터리에서 실행합니다.

```bash
bash build.sh "$PX421_BUNDLE" "$NOO420_BUNDLE" "$MODEL" "$OUT"
python3 -I -B ../px_link/test_px_link.py
python3 -I -S -B ../pull_update/test_receiver.py
```

[빌드 스크립트](build.sh)는 각 원본에 CCNC, 센서, 메모리 정리 패치를 결합해 8개 파일의 변경을 기록합니다. 두 정책의 모의 시험 뒤 결정적 압축을 적용하고, [서명 전 목록](jetson-release.unsigned.json)의 세 파일과 [초기 배포](../pull_update/initial-release.json)의 NOO 바이트 수와 해시를 대조합니다. 주행 ONNX와 기기별 주행 엔진은 압축 파일에 들어 있지 않습니다. 배포 키를 사용하지 않습니다.

## 설치와 정리 조건

1. [수신기](../pull_update/README.md)의 초기 배포 번호 1과 기존 4.2.0 허용 해시는 유지합니다. 서명 전 목록은 활성 배포 목록과 분리합니다. 실제 Git Pull에는 [오프라인 서명 절차](../comma_pull/README.md), 기기에 등록된 릴리스 공개키, 승인된 게시와 대응하는 콤마4 배포가 필요합니다.
2. [주차 전환기](../px_link/README.md)는 검증된 4.2.0 엔진과 메타데이터를 별도 저장소로 복사합니다. 둘 다 없으면 Git Pull에서 새 엔진을 빌드하지 않습니다. 신규 설치에는 대상 GPU에서 공통 주행 ONNX로 별도 빌드가 필요합니다.
3. 일반 4.2.0의 선택·예열 기록으로 일반 4.2.1을 시작할 수 없습니다. 콤마와 젯슨 중 한쪽만 업데이트해도 기존 NOO v8을 선택할 수 있습니다. 양쪽 기기가 준비된 뒤 P단에서 명시적으로 다시 선택하고 실제 USB·CCNC, NOO 경로, LS2 복귀와 지연을 확인해야 합니다.
4. [4.2.0 정리](../px_link/README.md#설치와-실기-검증-후-parallax-420만-정리)는 별도 주차 정비 단계입니다. 업데이트와 재시도 중에는 삭제하지 않습니다. 실기 검증 후 일반 Parallax 4.2.0만 정리하며 이전 NOO, 공통 캐시와 복구 자료는 남깁니다.

PC 시험에서는 각 36프레임에 실제 Parallax 정책과 차선 ONNX를 사용합니다. 카메라와 TensorRT 출력은 모의 값입니다. 실기 설치, 실제 USB·GPU 지연 50 ms 이내 유지, 주행, 전원 장애 복구는 확인하지 않았습니다.
