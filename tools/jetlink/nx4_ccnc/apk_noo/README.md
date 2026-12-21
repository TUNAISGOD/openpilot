# Jetlink Springbock NOO v8 오프라인 비교

앱의 Get으로 내려받은 원본의 크기와 SHA-256을 함께 검사합니다. APK 98과 APK 100 r2는 같은 입출력 규격을 사용합니다. 파일명과 관계없이 원본 바이트로 구분하며, 시험 결과와 TensorRT 입력 파일 이름에 버전을 반영합니다. 이 경로는 차량용 프로필을 등록하지 않습니다.

| Get 항목 | 바이트 | SHA-256 |
| --- | ---: | --- |
| APK 98 · SB-NOO8 | 840,876,396 | `8481d32731445ff8e06e2190c3ceab00dae52e4d57557ca78e0c3c950a768e97` |
| APK 100 · SB-NOO8r2 | 840,876,760 | `0e42a00ec008efcce119cbafecf3f4924102316671b2625ca919a4bf8f5ba030` |

```sh
python3 prepare.py --jetlink-images /path/to/springbock_noo_v8_r2.onnx /path/to/new-output
APK_NOO_ONNX=/path/to/springbock_noo_v8_r2.onnx python3 -I -B test_replay.py
```

출력에 원본 ONNX, TensorRT 입력 ONNX, 모델 규격과 비교 결과를 적은 `model.json`이 들어갑니다. TensorRT 입력은 `org.tinygrad::Contiguous` 함수를 원래 함수의 본문인 ONNX `Identity`로 펼칩니다. `--jetlink-images`는 기존 Jetlink 변환을 사용해 픽셀과 카메라 이력의 저장 형식을 FP16으로 바꿉니다. 이 옵션은 저장소에서 실행합니다. 원본의 0–255 픽셀 값은 FP16에 정확히 담을 수 있으며, 이전 출력 상태를 다음 프레임에 넣어 원본과 결과를 비교합니다.

## 조향 검증 범위

r2는 기본·회전 분기에서 `Gather` 8개의 마지막 인덱스 `-1`을 축 길이에 따라 `0` 또는 `287`로 바꿉니다. 기존 가중치와 출력 구간은 동일합니다. 20개 합성 Grid8 프레임에서 두 원본과 r2 변환본의 CPU 출력 22,240개와 상태 5개가 프레임마다 일치했습니다. 분리형 PX420의 기본 ONNX도 앞 22,040개와 공통 상태 3개가 일치했습니다.

지도 픽셀은 0–255이고 거리 항목은 미터를 100으로 나눈 값입니다. 명령 10·15 중 하나가 활성화되고 거리가 0–100m이며 지도가 유효할 때 회전 분기가 동작합니다. `noo_steer`는 조향 후보입니다. 분리형의 보조 엔진, 경로 보정, Parallax와 콤마4의 최종 조향 처리는 이 CPU 비교 범위에서 빠집니다. Android와 Orin의 최종 조향 검증 전에는 r2를 활성화하지 않습니다. 기존 TensorRT 리플레이는 APK 98 전용이며 r2 규격을 거부합니다.

## Orin 엔진 빌드

별도 시험용 Orin Nano에서 대상 Jetson과 같은 JetPack 및 TensorRT를 사용합니다. 원본과 빌드 입력의 해시는 `model.json`에서 확인합니다. 빌드 산출물은 시험 폴더에 생성합니다.

```sh
/usr/src/tensorrt/bin/trtexec \
  --onnx=springbock_noo_v8_r2.orin-build.onnx \
  --saveEngine=springbock_noo_v8_r2.orin.plan \
  --memPoolSize=workspace:256M --builderOptimizationLevel=1 \
  --fp16 --noTF32 --skipInference
```

TensorRT 10.3에서 `256M`은 256MiB로 해석됩니다. 빌드 로그에 `Memory Pools: workspace: 256 MiB`가 기록됐는지 확인합니다.

엔진 생성 후 동일한 프레임 순서로 ONNX Runtime의 결과와 출력 6개를 비교합니다. 카메라 이력과 내비 이력, 경로 추가·변경·해제, 재연결 시 상태 초기화를 확인합니다.

## APK 100 r2 Orin 진단 결과

2026년 12월 21일, 주차 상태에서 Jetson Orin Nano와 TensorRT 10.3으로 격리 시험했습니다. 빌드 입력의 SHA-256은 `b9ff8223814162212ff94a31cb6097af8f862e87050bff835ec3e4ae8bcbbb27`입니다. 빌드 중 메모리 할당 경고가 있었고, 직후 같은 프로세스의 재로딩은 메모리 부족으로 실패했습니다. 별도 프로세스에서 생성된 790,006,828바이트 엔진을 다시 로드해 6개 출력 텐서를 확인했습니다. 엔진 SHA-256은 `59ff64e15c9d6271268b50298b9a29e82d80146a9282e3153bd5efea2df6aafa`입니다.

- 합성 Grid8 요청 172프레임의 TensorRT 출력은 호스트 상태 되먹임과 GPU 상태 되먹임에서 일치했습니다. CPU 기준 대비 `noo_steer` 부호 변경은 0건이었습니다. 기본 `action[0]`은 같은 합성 화면이 반복된 6프레임에서 0 근처의 부호가 바뀌었습니다.
- GPU 상태 되먹임을 사용한 젯슨 단독 20Hz 시험에서 120프레임의 호스트 처리 시간은 최대 30.504ms였습니다. 50ms 이상인 프레임은 없었습니다.
- r2의 실제 USB 왕복, 콤마4 최종 조향 및 연석 보정이 작동하는 입력은 검증 범위에 남아 있습니다. 시험 종료 후 LS2 활성 상태를 확인했습니다. 이 디렉터리는 오프라인 검증 도구와 결과를 제공합니다.

## 오프라인 지연 측정

`profile_engine.py`에 엔진 파일, SHA-256, Jetlink 런타임 경로와 TRT 시험 코드 경로를 전달합니다. `--feedback device`는 다섯 이력을 GPU에 유지하고, `--feedback host`는 같은 엔진에서 이력을 호스트로 옮깁니다. 두 조건은 같은 합성 입력으로 예열 후 20Hz에서 측정합니다. 출력의 유한값 검사와 CUDA 스트림, 호스트 프레임 시간을 함께 기록합니다.

앱 모델을 실행할 때는 Jetson GPU의 기존 LS2 엔진과 실행 시간이 겹치지 않게 합니다. USB 송수신과 콤마4의 출력 처리를 포함한 전체 지연은 주차 상태의 Jetlink 실기 시험에서 별도로 확인합니다.

## 차량 설치 조건

이 모델은 입력 11개, 출력 6개를 쓰고, 지도와 방향 정보 및 다섯 개의 상태 텐서를 직접 처리합니다. 현재의 분리형 Springbock NOO v8 프로필에는 다른 ONNX 해시와 입력 규격이 고정돼 있습니다. 앱 모델을 위한 Jetlink 프로필과 연결 코드를 준비하고, 기존 NOO 조향 보정이 중복 실행되지 않는지 확인해야 합니다.

주차 상태에서 새 모델의 실행, CCNC, 50ms 이내 Jetlink 지연과 LS2 복귀를 확인할 때까지 이전 Springbock NOO v8을 보관합니다. 검증 후 정리 대상은 이전 Springbock NOO v8 전용 파일입니다. 공유 주행 엔진, LS2, Parallax의 파일과 설정은 삭제 대상에서 제외합니다.
