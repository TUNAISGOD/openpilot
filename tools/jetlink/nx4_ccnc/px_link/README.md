# NX4 CCNC와 Grid8 주차 전환기

투싼 NX4의 보호된 Jetson Orin Nano, L4T 36.4.7, TensorRT 10.3.0, V8 `84087a5b78118acc40234bfd8ef64235421f1aab-memfix` 전용입니다. [PC에서 결합본 준비](../px407/README.md)와 콤마4 업데이트가 별도로 필요합니다. 실기 설치·주행·지연은 아직 확인하지 않았습니다.

## 설치 전

- 실기 적용 승인을 받은 뒤 주차, P단, 운전 보조 해제, 전원 유지 상태에서 작업하세요. 주차를 확인할 수 없으면 중지합니다. `--parked`는 작업자의 확인입니다. 설치기는 차량 상태를 직접 읽지 않습니다.
- 기존 3.10.4 실행 중이면 콤마에서 LS2 Nav v2 A0로 돌아오고 V8 부팅 승인과 CCNC 정상을 확인합니다. 3.10.4는 새 전환기에서 선택할 수 없습니다.
- USB 외의 복구 연결을 확보합니다. 기존 `carrot-jetlink.service`는 `User=jetlink`, `Restart=always`, 원래 USB·공용 캐시·제어 소켓 인자를 유지해야 합니다. `CARROT_ROOT`를 쓰기 가능하게 다시 마운트하지 마세요.
- 신뢰하는 루트 소유 디렉터리에 `install.py`, `nx4_px_link.py`, `prepare_engine.py`를 함께 놓습니다. 아래 예시는 그 디렉터리에서 실행합니다. 두 결합본을 복사한 뒤 `/run/carrot-data`에 2 GiB 이상 남아 있어야 합니다. 예시의 `BUNDLES`는 두 결합본 디렉터리입니다.

## 최초 준비와 연결

기존 서비스는 정비 중에만 중지합니다. 아래 예시는 설치나 검사가 실패해도 셸 종료 시 서비스를 다시 시작합니다. 연결이 끊기면 별도 복구 연결에서 서비스 상태를 확인하세요.

```sh
(
  set -eu
  BUNDLES=/run/carrot-data/grid8-bundles
  sudo -n systemctl stop carrot-jetlink.service
  trap 'sudo -n systemctl start carrot-jetlink.service' EXIT
  sudo -n /usr/bin/python3 -I -B install.py prepare --parked "$BUNDLES"
  sudo -n /usr/bin/python3 -I -B install.py check --parked
  sudo -n /usr/bin/python3 -I -B install.py install --parked
)
sudo -n systemctl is-active carrot-jetlink.service
```

- `prepare`는 3.10.4 전용 캐시에 있는 `74830595ed4276e9.onnx`를 읽기만 합니다. 이 파일이 없으면 같은 SHA-256의 원본을 `--model /절대/경로/big_driving_supercombo.onnx`로 지정하세요. `jetlink` 사용자에게 읽기 권한이 있어야 합니다.
- 새 Grid8 캐시의 주행 엔진은 두 결합본의 공통 그래프·규격으로 한 번 빌드합니다. 각 런타임을 별도 프로세스에 불러와 차선 ONNX와 합성 36프레임을 검사합니다. NOO의 지도 입력 유무와 루트 소유 `turn.plan`, `curb.plan`도 확인합니다. 런타임과 엔진은 두 시험이 모두 성공해야 `/run/carrot-data/nx4-grid8`에 등록합니다. 준비한 폴더를 덮어쓰지 않으므로 재시도 시 이미 준비된 경우 `check`부터 실행합니다.
- `install`은 알려진 V8 원본 또는 기존 3.10.4 전환기에서만 시작합니다. 원본을 `tools/jetlink/nx4_grid8_v1/server.py.original`에 보관하고 부팅 게이트 뒤의 진입점을 교체합니다. 교체 직후 검증 실패 시 직전 진입점을 복원합니다. `current` 링크, V8 엔진과 공식 업데이트 정책은 유지합니다.

## 전환 및 복구

USB v2에서 첫 HELLO 응답의 `tuna_nx4_px_v1`은 현재 서버(`base`, `parallax407`, `springbock_noo_v8`)입니다. `tuna_nx4_grid8_v1`은 준비된 Grid8 ID 배열입니다. 손상된 보조 엔진은 NOO만 차단하고 공통 주행 엔진 변경은 두 모델 모두 차단합니다.

콤마가 주차를 확인한 직후 다음 HELLO에 같은 `client.name=jetlinkd-rs`와 `nonce`, 연속 순번, 상위 `tuna_nx4_select_v1` 및 `tuna_nx4_parked=true`를 보냅니다. 추론 이력이 있는 연결은 종료하고 새 연결에서 주차를 다시 확인합니다. 두 Grid8 사이에서도 전환할 수 있습니다. 재접속 뒤 현재 정책 키와 규격 해시, CCNC v1/v2가 맞아야 엔진을 요청할 수 있습니다. 실행 중에는 모델 업로드와 엔진 재빌드를 차단합니다.

기본 서버 복귀, Grid8 시작·로드 실패 또는 종료 시 기존 systemd 서비스가 V8부터 시작합니다. 문제 발생 시 콤마에서 LS2를 선택하고 주차를 다시 확인한 뒤 위 정비 절차의 세 설치 명령을 아래 한 줄로 바꿉니다. Grid8 후보나 부팅 승인 기록이 없어도 알려진 원본을 복원할 수 있습니다.

```sh
sudo -n /usr/bin/python3 -I -B install.py remove --parked
```

재시작 뒤 V8과 LS2의 USB 응답, CCNC 차선·주변 차량 표시를 확인합니다. 두 Grid8 및 LS2 양방향 전환, 재부팅, 동시 부하에서 콤마4 전체 응답 지연 50 ms 이하를 확인하기 전에는 실주행 검증으로 간주하지 마세요.

## 3.10.4 정리

**복구 경로를 검증한 다음에만** 수행합니다. 같은 부팅에서 PX407의 정상 예측과 CCNC 차선 응답, 이후 LS2 USB 프레임이 서비스 저널에 순서대로 남고 마지막 V8 엔진도 LS2여야 합니다. 실제 정상 동작을 직접 확인하고 정리 승인을 받은 뒤 위 정비 절차의 세 설치 명령을 아래 명령으로 바꿉니다.

```sh
sudo -n /usr/bin/python3 -I -B install.py retire-3104 --parked --confirmed-px407-ccnc --confirmed-ls2
```

기존 `nx4-px-3104-1220/candidate`의 3.10.4 런타임·ONNX·주행 엔진·메타데이터를 대조해 제거합니다. 기존 CCNC 자료와 나머지 파일은 `nx4-grid8/retired-3104`에 남깁니다. 저널이 없거나 파일이 바뀌었으면 정리하지 않습니다. PC 모의 시험은 이 디렉터리에서 `python3 -I -B test_px_link.py`로 실행할 수 있습니다.
