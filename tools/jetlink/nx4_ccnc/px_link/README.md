# NX4 CCNC와 Parallax 4.2.1 · Springbock NOO v8 주차 전환기

투싼 NX4의 보호된 Jetson Orin Nano, L4T 36.4.7, TensorRT 10.3.0, V8 `84087a5b78118acc40234bfd8ef64235421f1aab-memfix` 전용입니다. [PC에서 4.2.1 결합본 준비](../px421/README.md)와 콤마4 업데이트가 별도로 필요합니다. 실기 설치·주행·지연은 아직 확인하지 않았습니다.

## 설치 전

- 실기 적용 승인을 받은 뒤 주차, P단, 운전 보조 해제, 전원 유지 상태에서 작업하세요. 주차를 확인할 수 없으면 중지합니다. `--parked`는 작업자의 확인입니다. 설치기는 차량 상태를 직접 읽지 않습니다.
- 기존 3.10.4, 4.0.7 또는 4.2.0을 사용 중이면 먼저 콤마에서 LS2 Nav v2 A0로 돌아오고 V8 부팅 승인과 CCNC 정상을 확인합니다. 이전 전환기와 엔진은 그대로 보존하세요.
- USB 외의 복구 연결을 확보합니다. 기존 `carrot-jetlink.service`는 `User=jetlink`, `Restart=always`, 원래 USB·공용 캐시·제어 소켓 인자를 유지해야 합니다. `CARROT_ROOT`를 쓰기 가능하게 다시 마운트하지 마세요.
- 새 `grid8-timing.tar`의 SHA-256을 PC 기록과 대조하고, 별도 루트 소유 디렉터리에 풉니다. `grid8-timing` 안에서 `sha256sum -c SHA256SUMS`로 `install.py`, `nx4_px_link.py`, `prepare_engine.py`, `frame_timing.py`, `host_sensors.py`, `README.md`를 확인합니다. `BUNDLES`에는 새 `nx4-parallax-px421.tar.gz`, `nx4-noo-px421.tar.gz` 두 개를 그대로 둡니다. 수신기는 두 파일명에 같은 접미사를 요구합니다. NOO 파일은 기존 `nx4-noo-px420.tar.gz`와 바이트 단위로 같으며 4.2.0 가중치를 유지합니다. 서명된 원본에 파일을 추가하지 마세요. 전송 후 `/run/carrot-data`에 2 GiB 이상 남아 있어야 합니다.

## 4.2.0 또는 4.0.7에서 이전하거나 처음 설치하기

아래 예시는 **기존 4.2.0 설치가 정상인 경우**입니다. 4.0.7에서 직접 올리려면 `migrate-420` 대신 `migrate-407`을 사용합니다. 처음 설치하거나 3.10.4에서 올리는 경우 `migrate-420` 한 줄을 아래의 `prepare` 명령으로 바꿉니다. 서비스는 정비 중에만 중지합니다. 설치나 검사가 실패해도 셸 종료 시 서비스를 다시 시작합니다. 연결이 끊기면 별도 복구 연결에서 서비스 상태를 확인하세요.

```sh
(
  set -eu
  BUNDLES=/run/carrot-data/grid8-px421-bundles
  sudo -n systemctl stop carrot-jetlink.service
  trap 'sudo -n systemctl start carrot-jetlink.service' EXIT
  sudo -n /usr/bin/python3 -I -B install.py migrate-420 --parked "$BUNDLES"
  sudo -n /usr/bin/python3 -I -B install.py check --parked
  sudo -n /usr/bin/python3 -I -B install.py install --parked
)
sudo -n systemctl is-active carrot-jetlink.service
```

`migrate-420`과 `migrate-407`은 이전 두 런타임과 엔진, 메타데이터, 준비 기록을 대조합니다. 같은 기기에서 검증된 공통 주행 엔진과 메타데이터만 새 캐시로 복사합니다. 4.2.0의 `nx4-grid8-px420`, `nx4_grid8_v420_bsd` 및 4.0.7의 `nx4-grid8`과 `nx4_grid8_v1`은 건드리지 않습니다. 주행 ONNX 없이도 이전할 수 있습니다.

신규 설치의 `prepare`는 공통 엔진을 한 번 빌드합니다. 다음 예시에서는 `jetlink` 사용자가 읽을 수 있는 원본 ONNX의 절대 경로를 지정합니다. 3.10.4 전용 캐시에 있던 `74830595ed4276e9.onnx`가 남아 있다면 `--model`과 그 인자를 생략해도 됩니다.

```sh
sudo -n /usr/bin/python3 -I -B install.py prepare --parked "$BUNDLES" --model /절대/경로/big_driving_supercombo.onnx
```

두 방식 모두 각 런타임을 별도 프로세스에 불러와 차선 ONNX와 합성 36프레임을 검사합니다. NOO의 지도 추가·경로 변경·해제와 루트 소유 `turn.plan`, `curb.plan`도 확인합니다. 두 시험이 모두 성공해야 `/run/carrot-data/nx4-grid8-px421`에 등록합니다. 이미 준비했으면 정비 절차에서 `check`부터 실행합니다. 검사 실패 시 중단하고 이전 설치를 유지하세요.

`install`은 알려진 V8 원본, 기존 3.10.4, 4.0.7 또는 4.2.0 전환기에서 시작합니다. V8 원본을 `tools/jetlink/nx4_grid8_v421_bsd/server.py.original`에 보관하고 부팅 승인 뒤의 진입점만 교체합니다. 교체 직후 검증 실패 시 직전 진입점을 복원합니다. `current` 링크, V8 엔진과 공식 업데이트 정책은 유지합니다.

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

USB v2에서 첫 HELLO 응답의 `tuna_nx4_px_v1`은 현재 서버(`base`, `parallax421`, `springbock_noo_v8`)입니다. 새 콤마는 `client.tuna_nx4_grid8_v421_bsd=true`로 일반 Parallax 4.2.1과 기존 NOO v8의 준비 목록을 요청합니다. 콤마나 젯슨 한쪽만 업데이트한 경우 `tuna_nx4_grid8_v420_bsd` 목록에서는 기존 NOO v8만 선택할 수 있습니다. 4.0.7 목록 및 여러 버전의 목록이 섞인 응답은 사용하지 않습니다. 손상된 보조 엔진은 NOO만 차단하고 공통 주행 엔진 변경은 두 모델 모두 차단합니다.

콤마가 주차를 확인한 직후 다음 HELLO에 같은 `client.name=jetlinkd-rs`와 `nonce`, 연속 순번, 상위 `tuna_nx4_select_v1` 및 `tuna_nx4_parked=true`를 보냅니다. 새 프로필로 전환할 때 두 HELLO 모두 대상 정책 키 하나와 같은 규격 해시를 보내야 합니다. Parallax는 `carrot_parallax_v421_bsd`, NOO는 `carrot_springbock_noo_v8_px420_bsd`입니다. 추론 이력이 있는 연결은 종료하고 새 연결에서 주차를 다시 확인합니다. 재접속 뒤 현재 정책 키와 규격 해시, CCNC v1/v2가 맞아야 엔진을 요청할 수 있습니다. 실행 중에는 모델 업로드와 엔진 재빌드를 차단합니다.

### 4.2.0 전환기 복구

4.2.0 정리 전에는 주차 후 LS2로 복귀하고 위 정비 절차에서 서비스 중지와 재시작 보호를 유지한 채 세 설치 명령을 다음 한 줄로 바꿀 수 있습니다. 이전 설치기의 원본, 전환기, 두 프로필과 캐시를 모두 재검증합니다. 새 콤마4에서도 복구 후 LS2와 기존 NOO v8을 선택할 수 있습니다. 일반 Parallax 4.2.0을 다시 선택하려면 대응하는 콤마4 버전이 필요합니다. 수신기의 서명과 배포 번호 기록은 보존합니다.

```sh
sudo -n /usr/bin/python3 -I -B install.py rollback-420 --parked
```

### 4.0.7 전환기 복구

LS2로 복귀 후 위 정비 절차의 서비스 중지와 재시작 보호를 유지하고, 세 설치 명령을 다음 한 줄로 바꿉니다. 이전 전환기와 부속 파일, 두 4.0.7 프로필과 엔진이 남아 있고 검증돼야 합니다. 설치된 콤마4가 4.2.1 전용이면 복구 뒤에는 LS2를 유지하세요. 구형 프로필을 다시 쓰려면 대응하는 콤마4 버전도 필요합니다.

```sh
sudo -n /usr/bin/python3 -I -B install.py rollback-407 --parked
```

### 원래 V8 서버 복구

기본 서버 복귀, Grid8 시작·로드 실패 또는 종료 시 기존 systemd 서비스가 V8부터 시작합니다. 문제 발생 시 콤마에서 LS2를 선택하고 주차를 다시 확인한 뒤 위 정비 절차의 세 설치 명령을 아래 한 줄로 바꿉니다. Grid8 후보나 부팅 승인 기록이 없어도 알려진 원본을 복원할 수 있습니다.

```sh
sudo -n /usr/bin/python3 -I -B install.py remove --parked
```

재시작 뒤 V8과 LS2의 USB 응답, CCNC 차선·주변 차량 표시를 확인합니다. 두 Grid8 및 LS2 양방향 전환, 재부팅, 동시 부하에서 콤마4 전체 응답 지연 50 ms 이하를 확인하기 전에는 실주행 검증으로 간주하지 마세요.

## 설치와 실기 검증 후 Parallax 4.2.0만 정리

Git Pull과 설치기는 기존 파일을 자동 삭제하지 않습니다. 별도 정리 승인을 받은 뒤에만 아래 절차를 사용하세요. 현재 4.2.1 설치 상태에서 같은 부팅 중 두 프로필의 실제 USB 예측과 CCNC 차선 응답이 모두 기록된 다음, 기본 V8의 LS2 USB 응답이 있어야 합니다. 마지막 V8 엔진도 LS2여야 합니다. 설치 직후의 모의 시험이나 이전 설치의 기록은 인정하지 않습니다.

위 정비 절차의 주차·서비스 중지·재시작 보호를 유지하고 세 설치 명령을 이 한 줄로 바꿉니다.

```sh
sudo -n /usr/bin/python3 -I -B install.py retire-420 --parked --confirmed-px421-ccnc --confirmed-noo-ccnc --confirmed-ls2
```

일반 Parallax 4.2.1과 기존 NOO v8의 런타임과 엔진, 이전 4.2.0 설치본과 파일 목록을 다시 대조합니다. `nx4-grid8-px420/parallax420` 아래 명세에 있는 일반 Parallax 전용 파일만 정리합니다. 이전 NOO v8, 공통 엔진·메타데이터, CCNC 자료, V8·LS2, 이전 전환기와 백업은 보존합니다. 정리 후에는 기존 파일만으로 `rollback-420`을 실행할 수 없습니다. 원본 4.2.0 패키지는 PC에 보관하세요.

## 3.10.4 정리

**복구 경로를 검증한 다음에만** 수행합니다. 같은 부팅에서 PX421의 정상 예측과 CCNC 차선 응답, 이후 LS2 USB 프레임이 서비스 저널에 순서대로 남고 마지막 V8 엔진도 LS2여야 합니다. 실제 정상 동작을 직접 확인하고 정리 승인을 받은 뒤 위 정비 절차의 세 설치 명령을 아래 명령으로 바꿉니다.

```sh
sudo -n /usr/bin/python3 -I -B install.py retire-3104 --parked --confirmed-px421-ccnc --confirmed-ls2
```

기존 `nx4-px-3104-1220/candidate`의 3.10.4 런타임·ONNX·주행 엔진·메타데이터를 대조해 제거합니다. 기존 CCNC 자료와 나머지 파일은 `nx4-grid8-px421/retired-3104`에 남깁니다. 저널이 없거나 파일이 바뀌었으면 정리하지 않습니다. PC 모의 시험은 이 디렉터리에서 `python3 -I -B test_px_link.py`로 실행할 수 있습니다.

### 당근웹 젯슨 센서

기본 V8 서버의 USB 연결에도 Grid8 두 모델과 같은 센서 수집기를 연결합니다. 두 결합본에는 수집기가 들어 있어 중복 실행하지 않습니다. 지연 기록을 끄더라도 센서는 동작합니다. 콤마4 당근웹 주행 모델 선택 창에서 확인합니다.

주차 후 LS2 Nav에서 GPU 사용률, VDD_IN 입력 전력, 팬 회전수를 확인하고 다른 모델로 전환한 뒤 다시 확인하세요. 첫 측정 전이나 읽기 실패, 연결 끊김, 측정 후 3초 이상 경과 시에는 해당 값이 비어 있을 수 있습니다. 0% 또는 0 rpm은 유효한 측정값입니다. USB 연결 중에도 지속적으로 비면 젯슨 서비스의 센서 접근 권한과 텔레메트리 갱신 간격을 확인하세요.
