# NX4 CCNC와 Grid8 주차 전환기

투싼 NX4의 보호된 Jetson Orin Nano, L4T 36.4.7, TensorRT 10.3.0, V8 `84087a5b78118acc40234bfd8ef64235421f1aab-memfix` 전용입니다. [PC에서 결합본 준비](../px407/README.md)와 콤마4 업데이트가 별도로 필요합니다. 실기 설치·주행·지연은 아직 확인하지 않았습니다.

## 설치 전

- 실기 적용 승인을 받은 뒤 주차, P단, 운전 보조 해제, 전원 유지 상태에서 작업하세요. 주차를 확인할 수 없으면 중지합니다. `--parked`는 작업자의 확인입니다. 설치기는 차량 상태를 직접 읽지 않습니다.
- 기존 3.10.4 실행 중이면 콤마에서 LS2 Nav v2 A0로 돌아오고 V8 부팅 승인과 CCNC 정상을 확인합니다. 3.10.4는 새 전환기에서 선택할 수 없습니다.
- USB 외의 복구 연결을 확보합니다. 기존 `carrot-jetlink.service`는 `User=jetlink`, `Restart=always`, 원래 USB·공용 캐시·제어 소켓 인자를 유지해야 합니다. `CARROT_ROOT`를 쓰기 가능하게 다시 마운트하지 마세요.
- 새 `grid8-timing.tar`의 SHA-256을 PC 기록과 대조하고, 별도 루트 소유 디렉터리에 풉니다. `grid8-timing` 안에서 `sha256sum -c SHA256SUMS`로 `install.py`, `nx4_px_link.py`, `prepare_engine.py`, `frame_timing.py`, `host_sensors.py`, `README.md`를 확인하고 다음 명령을 실행합니다. `BUNDLES`에는 이미 전송한 두 결합본을 그대로 둡니다. 기존 묶음의 설치기를 실행하거나 서명된 런타임에 파일을 추가하지 마세요. 엔진을 준비하려면 `/run/carrot-data`에 2 GiB 이상 남아 있어야 합니다.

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
- **이전 Grid8 전환기가 이미 설치된 경우(지연 진단 포함판도 해당)**에는 먼저 주차 상태에서 LS2로 돌아와 정상 응답을 확인합니다. 위 정비 절차의 서비스 중지와 재시작 보호를 유지하고 세 설치 명령만 아래 명령으로 교체하세요. `remove`는 원본 V8을 복원하고 기존 Grid8 엔진과 데이터를 보존합니다. `check`가 실패하면 V8로 재시작하고 원인을 확인하세요.

```sh
sudo -n /usr/bin/python3 -I -B install.py remove --parked
sudo -n /usr/bin/python3 -I -B install.py check --parked
sudo -n /usr/bin/python3 -I -B install.py install --parked
```

## 송신 진단과 기록 보존

SSH 로그아웃 후에도 기록을 유지합니다. 서비스 중지·재시작 또는 전원 차단 전에 수집하세요.

기본 V8의 모든 주행 모델과 두 Grid8 프로필에서 추론 응답을 기록합니다. 기존 `prepare_timing.py` 오버레이를 중복 적용하지 마세요. `rx_queued_ns`는 리더가 완성된 요청을 큐에 넣기 직전의 시각입니다. 시작 직후처럼 같은 요청 객체임을 확인할 수 없을 때는 생략합니다. `dispatch_ns`는 추론 진입 시각이며 `usb_send_start_ns`와 `usb_send_done_ns`는 송신 잠금 안에서 전송 함수를 호출한 구간입니다. 커널 실행 대기 통계가 꺼져 있어도 CPU 시간과 경과 시간을 기록합니다.

전원을 끄기 전에 서비스 UID에 해당하는 파일과 각 파일의 직전 기록 `.1`을 수집합니다.

- `/run/carrot-jetlink/jetlink-timing-<UID>.jsonl`에 각 12 MiB까지 일반 기록을 보관합니다. 기록이 밀리면 추가 표본을 생략하고 `dropped`에 누적합니다.
- `/run/carrot-jetlink/jetlink-timing-slow-<UID>.jsonl`에 각 1 MiB까지 지연 표본을 별도 보관합니다. 송신 10 ms 이상, 큐 진입 직전부터 송신 종료까지 50 ms 이상, 송신 실패 중 하나에 해당하는 표본입니다. 큐 시각이 없으면 추론 진입부터 계산합니다. 콤마4 전체 왕복 시간과 구분하세요. 별도 기록 실패는 `slow_dropped`에 누적합니다. 두 종류에 같은 표본이 있으므로 섞어서 집계하지 마세요.

진단만 중지하려면 주차 후 서비스가 멈춘 정비 구간에 `sudo -n systemctl edit carrot-jetlink.service`로 기존 설정을 보존하면서 아래 내용을 추가합니다. 보호된 루트에 쓰기가 허용되지 않으면 `systemctl edit --runtime`으로 현재 부팅에만 적용합니다. 저장 후 `sudo -n systemctl daemon-reload`를 실행하고 정비 절차대로 서비스를 재시작합니다. 다시 기록하려면 추가한 항목만 지우고 같은 절차로 재시작하세요.

```ini
[Service]
Environment=JETLINK_TIMING=0
```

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

### 당근웹 젯슨 센서

기본 V8 서버의 USB 연결에도 Grid8 두 모델과 같은 센서 수집기를 연결합니다. 기존 Grid8 묶음에는 수집기가 들어 있어 중복 실행하지 않습니다. 지연 기록을 끄더라도 센서는 동작합니다. 콤마4 329053de의 당근웹 주행 모델 선택 창에서 확인합니다.

주차 후 LS2 Nav에서 GPU 사용률, VDD_IN 입력 전력, 팬 회전수를 확인하고 다른 모델로 전환한 뒤 다시 확인하세요. 첫 측정 전이나 읽기 실패, 연결 끊김, 측정 후 3초 이상 경과 시에는 해당 값이 비어 있을 수 있습니다. 0% 또는 0 rpm은 유효한 측정값입니다. USB 연결 중에도 지속적으로 비면 젯슨 서비스의 센서 접근 권한과 텔레메트리 갱신 간격을 확인하세요.
