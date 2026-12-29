# Parallax V4.2.14와 Springbock NOO v8 r2 설치와 주차 검증

`nx4-jetson-10`은 서명된 PX421(번호 2), 첫 r2(번호 3), V4.2.9(번호 4), V4.2.11(번호 5), V4.2.12(번호 6) 또는 V4.2.14(번호 7~9)가 설치된 페어링 기기용입니다. 일반 Parallax와 r2가 함께 쓰는 Parallax 가중치는 V4.2.14이며 번호 7~9와 모델, 가중치, USB 기능 이름이 같습니다. 번호 8은 r2 지연 원인 기록을 추가했고, 번호 9는 그 기록에서 찾은 r2 지연을 줄입니다. 당근웹에서 Git Pull을 누르기 전에 주행 보조를 해제하고 P단과 전자식 주차 브레이크(EPB)를 확인한 뒤 완전히 정지해 주세요. 정차 판정에는 P단, 정지 신호, `|vEgo| < 0.01 m/s`가 모두 필요합니다. EPB는 운전자가 확인합니다. 전원과 USB 연결을 유지하세요. 사용하던 젯슨 모델은 바꾸지 않고 CCNC가 준비된 뒤 시작합니다. 시동이 꺼졌거나 콤마4가 차량과 분리된 상태에서도 설치할 수 있습니다. **젯슨 수신기 업데이트 필요**로 보류되면 [수신기를 한 번 교체](../pull_update/README.md#수신기-한-번-교체하기)하거나 주차 중 LS2 Nav v2 A0로 바꾸고 CCNC를 확인한 뒤 Git Pull을 다시 누르세요.

## 시동 직후 재연결

번호 10을 양쪽에 설치한 뒤에는 **P단에서 한 번 다시 승인**해야 합니다. 젯슨에는 `nx4-boot-pair-v1`을 지원하는 [수신기](../pull_update/README.md#수신기-한-번-교체하기)가 필요합니다. 기존 수신기로 설치해도 주행 중 재연결 권한은 발급되지 않습니다. 콤마4의 서명 목록과 젯슨의 설치 영수증, 모델·규격·엔진·선택 기록이 일치해야 합니다. 서명 목록이 아직 번호 9인 개발 소스에서는 새 기능이 꺼져 있습니다.

시동 때 V8 부팅 확인이 끝나면 마지막으로 승인한 Parallax 또는 r2를 바로 읽습니다. D단에서는 게이트가 설치된 V8 커밋을 USB로 확인해 줘야 합니다. 기기 교체, 모델 재선택, 배포 변경, 오류 또는 승인 정보 손상이 있으면 P단에서 다시 확인하세요. 기본 모델로 전환하면 자동 복귀 기록이 지워집니다. 부팅 중에는 콤마4 자체 모델을 사용합니다. 37프레임의 비공개 검증에서 50ms 이상인 응답이나 잘못된 출력이 나오면 주행 중 인계하지 않습니다. 재연결에 실패한 기록은 다음 시동에 반복 사용하지 않습니다.

## 구분과 복구

- 설치 후 USB 목록에는 **Parallax V4.2.14**와 **Springbock NOO v8 r2 (PX V4.2.14)**가 나타납니다. 내부 선택 이름 `parallax421`과 `springbock_noo_v8_r2`는 그대로지만 USB 기능 이름은 새로 정했습니다. 번호 6 이하의 가중치로 저장한 선택은 새 모델로 이어지지 않고 페어링 기기의 기본 모델인 **LS2 Nav v2 A0**로 돌아갑니다. 이때는 주차 중에 새 모델을 다시 골라야 합니다. 번호 7~9에서 올리면 USB 기능 이름이 같아 저장한 선택을 그대로 씁니다. 콤마4와 젯슨 중 한쪽만 업데이트되면 두 모델은 선택할 수 없고 LS2를 사용합니다. LS2 엔진과 선택은 바꾸지 않습니다.
- 새 모델을 사용하려면 당근웹 **도구 → 모델 변경 → 젯슨 모델 → 변경**에서 선택하고 확인하세요. r2는 실험 모델이며 내비 경로에 따라 조향이 달라질 수 있습니다. USB에서 설치가 확인되기 전에는 선택할 수 없습니다. 복귀하려면 주차 중 LS2 Nav v2 A0를 선택하고 모델과 CCNC의 실제 연결을 확인하세요.
- 주행 그래프 SHA-256은 `0e42a00ec008efcce119cbafecf3f4924102316671b2625ca919a4bf8f5ba030`, 정규화한 원본 규격은 `971d000842c000f152a1cf8d592e11c16b27ad74f2dfc66f4fda53e4b6aa1b23`입니다. 790,006,828바이트 Orin 엔진은 `59ff64e15c9d6271268b50298b9a29e82d80146a9282e3153bd5efea2df6aafa`만 허용합니다. 배포 번호 3~9와 같은 엔진입니다. 첫 조각은 번호 3~9와 바이트 단위로 같고 두 번째 조각 끝에 V4.2.14 가중치를 붙였습니다. 두 조각 모두 번호 7~9의 파일과 같습니다. 과거 진단용 빌드에 있던 메모리 경고는 다시 검증하지 않았습니다.
- USB v2의 `carrot_parallax_v4214_bsd`, `carrot_springbock_noo_v8_r2_px4214_bsd`와 `tuna_nx4_r2_plan_sha256`을 확인합니다. 설치기는 검증된 `nx4-grid8-px421`의 4.2.1 호스트에서 고정 목록 550개 파일을 `nx4-grid8-px4214-boot1/runtime`으로 복사하면서 `parallax_v4.npz`, 두 기록 파일과 여섯 소스 파일만 [고정된 변경](px4214.py)으로 바꾸고 새 소스 파일 `navinput.py`와 `mapinput.py`를 더한 뒤 전체 SHA-256을 다시 대조합니다. 새 파일은 원본의 선택형 지도 입력입니다. 두 모델 모두 이 입력을 넣지 않으며 r2의 경로 입력과도 별개입니다. 두 모델은 이 호스트를 함께 사용합니다. 일반 Parallax는 PX421의 공통 카메라 엔진을 계속 읽고 r2는 자체 엔진을 사용합니다. r2는 22,240개 값 중 보정한 2,066개와 보정 전 카메라 출력으로 계산한 148개를 결합합니다. 다섯 GPU 상태 큐와 단일 BLAS 스레드를 사용합니다. 경로 변경 시 내비 큐 두 개만 지우고 프레임 불연속·재연결 시 전체 상태를 초기화합니다.
- r2 추론이 실패하거나 50ms를 넘기면 실패 응답(`status=3`)에 측정한 GPU·전처리·전체 시간을 0 대신 담고, 젯슨 서비스 로그에 `r2 infer timeout` 또는 `r2 infer failed`로 원인을 남깁니다. 로그는 1초에 한 번까지 쓰고 생략한 횟수를 함께 적습니다. 정상 응답과 모델 출력은 바뀌지 않습니다. 이 시간을 읽는 콤마4 버전은 `8214bd943` 이상입니다. 콤마4를 먼저 업데이트하세요.
- 번호 9부터 r2는 프레임을 다음과 같이 처리합니다. 카메라 RESET에서는 PX 상태를 바로 초기화하고, 떼어 낸 이전 이력의 메모리는 카메라 프레임마다 최대 256개 항목씩 해제합니다. PX 작업 스레드는 GPU 그래프가 제출된 다음 계산을 시작합니다. 50ms 제한, 응답 형식과 모델 출력은 바뀌지 않습니다. 실제 젯슨에서의 지연 개선은 확인하지 않았습니다.
- r2는 프레임마다 단계별 시간을 `/run/carrot-jetlink/jetlink-timing-<UID>.jsonl` 행에 덧붙입니다. 단계는 `decode_us`, `submit_us`, `copy_us`, `engine_wall_us`, `px_join_us`(`finish_us`에 포함), `finish_us`이고, PX 작업 스레드는 `px_queue_wait_us`(작업을 맡긴 때부터 스레드가 꺼낼 때까지), `px_gate_us`(꺼낸 뒤 그래프 제출을 기다린 시간), `px_prep_us`, `px_cpu_us`, `px_thread`입니다. `px_prep_us`와 `px_cpu_us`에는 기다린 시간이 들어가지 않습니다. 카메라 RESET 행에는 직전까지 쌓인 이력 프레임 수 `px_prev_ticks`도 남습니다. `px_gate_us`와 `px_prev_ticks`는 번호 9에서 추가했습니다. `cuda_elapsed_us`는 기다리지 않고 읽은 GPU 구간이며 끝의 상태 복사를 포함합니다. 호스트가 그래프를 거는 도중에 멈춰도 늘어나므로, 그 구간의 호스트 시간인 `gpu_launch_us`와 함께 봅니다. `null`은 아직 끝나지 않았거나 읽지 못했다는 뜻이고, 항목이 없으면 실행 전이거나 측정을 끈 것입니다. 실패 행에는 `log_us`, `reset_us`, `px_reset_us`(PX 상태를 초기화하고 이력을 떼어 내는 시간. 나눠 하는 메모리 해제는 포함하지 않음), `px_reset_frames`(정리 직전 이력 프레임 수), `sched_schedstats`가 추가됩니다. 이 값이 1이 아니면 `runqueue_wait_ns`는 기록되지 않습니다.
- 직전 행 이후 파이썬 메모리 정리(GC)가 끝났으면 `gc_count`, `gc_max_gen`, `gc_max_us`, `gc_total_us`, `gc_start_ns`, `gc_at_us`(추론 시작 기준), `gc_thread`, `gc_overlap`도 남깁니다. 응답을 보낸 뒤 실패는 `r2 infer detail`, 2ms 이상 걸리거나 40ms 이상인 프레임과 겹친 GC는 `r2 gc`로 서비스 로그에 각각 1초에 한 번까지 씁니다. r2 엔진을 쓰는 동안 자동 0·1세대 GC는 그대로 두고, 자동 2세대(전체) GC는 주행 프레임과 겹치지 않도록 미룹니다. 카메라 없이 상태만 비우는 RESET에 응답을 보낸 뒤, 미뤄 둔 정리가 필요하면 전체 GC를 한 번 실행합니다. 이 GC는 다음 행에 기록되며 걸리는 시간에 상한은 없습니다. r2 엔진을 내리면 원래 GC 설정으로 되돌립니다. `JETLINK_TIMING_CUDA=0`은 GPU 이벤트만 끕니다.
- 설치에는 기존 수신기의 서명된 `nx4-pull-v2`를 사용합니다. `421402`는 V4.2.14 가중치를 포함한 두 조각의 접미사입니다. 두 `.tar.gz` 파일은 순서가 정해진 원시 데이터이며 크기는 각각 395,003,414바이트와 399,659,452바이트입니다. 압축을 풀지 마세요. 각 파일의 크기와 해시, 합친 엔진과 가중치의 해시를 검사합니다. 일시적으로 두 조각과 조립본, 호스트 공간 32MiB와 별도 여유 2GiB가 필요합니다.
- 준비 중에는 기존 모델을 유지합니다. GPU 검사, 진입점 교체, 확장 모듈 검증을 마치면 이전 r2 저장소 `nx4-grid8-r2`, `nx4-grid8-px429`, `nx4-grid8-px4211`, `nx4-grid8-px4212`, `nx4-grid8-px4214`, `nx4-grid8-px4214-diag2`, `nx4-grid8-px4214-stall1`과 남아 있는 `nx4-grid8-px421/springbock_noo_v8`만 수신기의 비공개 임시 폴더로 옮깁니다. 서비스 재시작이나 영수증 기록 실패 시 기존 진입점과 저장소를 복원합니다. 설치 성공 후 수신기가 임시 폴더를 삭제합니다. PX421의 `parallax421`, `cache`, `ccnc_models`와 기본 LS2 저장소는 유지합니다. 이후 `rollback-421`은 Parallax 4.2.1과 LS2로 돌아가며 삭제된 번호 9, 번호 8, 번호 7, V4.2.12, V4.2.11, V4.2.9, 이전 r2와 NOO v8은 복원하지 않습니다. Parallax 4.2.1을 다시 고르려면 대응하는 이전 콤마4 버전도 필요합니다. 강제 전원 차단과 수신기 강제 종료는 실기 미검증입니다. 실패한 설치의 파일을 임의로 삭제하거나 낮은 배포 번호로 덮어쓰지 마세요.

## PC에서 준비

저장소 루트의 Linux 작업 복사본에서 실행합니다. `PY`는 NumPy와 검증한 PX420 호스트 의존성이 있는 Python 3.12, `PX421`은 4.2.1 결합본의 `split/out/parallax421`, `NOO`는 `split/out/noo`, `WEIGHTS`는 공식 커밋 `32af7d9ef2`의 `parallax_v4.npz`(4,656,038바이트), `EVIDENCE`는 2026-12-21 기록 폴더입니다. 임시 출력은 비어 있는 전용 공간에 둡니다. `parked.bin`은 기존 4.2.0 가중치로 응답 형식과 지연을 재는 진단 자료입니다. V4.2.14 응답값과는 일치하지 않습니다.

```bash
R=tools/jetlink/nx4_ccnc/r2_runtime
"$PY" -IB "$R/test_package.py"
"$PY" -IB "$R/test_r2_diag.py"
"$PY" -IB "$R/test_r2_diag_v2.py"
"$PY" -IB "$R/test_host.py" "$PX421" "$WEIGHTS" "$EVIDENCE"
"$PY" -IB "$R/parked.py" fixture "$NOO" "$EVIDENCE" "$WORK/parked.bin"
cargo run --locked --manifest-path rust/Cargo.toml -p openpilot-driving-modeld --example r2_parked -- --offline "$WORK/parked.bin"
```

AGNOS용으로 설정한 PC 크로스 빌드 환경에서 아래 세 개를 별도로 빌드합니다. 기기에서 컴파일하지 마세요. ARM64 ELF, 의존성, 소스 커밋, 파일별 SHA-256을 확인하고 승인된 관리 경로로 콤마4의 `/data/tmp/nx4-r2/`에 세 실행 파일과 `parked.bin`을 준비합니다. PC용 테스트 바이너리를 복사하면 안 됩니다.

```bash
cargo build --locked --release --target aarch64-unknown-linux-gnu --manifest-path rust/Cargo.toml -p openpilot-jetlink --bin jetlinkd-rs
cargo build --locked --release --target aarch64-unknown-linux-gnu --manifest-path rust/Cargo.toml -p openpilot-driving-modeld --example r2_parked
cargo build --locked --release --target aarch64-unknown-linux-gnu --manifest-path rust/Cargo.toml -p openpilot-carrot-server --example r2_install
```

## 다음 P단에서 한 번에 확인

1. 기존 콤마4의 USB 모델, 실행 중인 세대, Jetson 서비스와 선행 PX421 서명 영수증을 기록합니다. 설치 전 확인할 수 있는 모델은 `springbock_noo_v8`, `parallax421` 또는 `ls2-nav-v2-a0`입니다. 구형 NOO v8에서 설치하면 이후 진단 복귀 기준은 LS2입니다. 별도 실기 승인과 USB 외 복구 수단이 없으면 장비 시험을 진행하지 마세요.
2. 콤마4의 `./r2_parked --check-park`가 성공한 상태에서만 PC의 다음 명령으로 기존 진단용 파일을 **읽기 전용**으로 가져옵니다. 전송 전후에 콤마4의 최신 P단 신호를 검사합니다. 조각·조립본·원본에 PC 임시 공간 약 2.4GB 이상을 확보합니다. 아래 명령은 설치 번호 2~9에서 10으로 올리는 예입니다. 이미 승인받아 PC에 복사한 원본이 있다면 두 번째 명령만 사용합니다.

```bash
"$PY" -IB "$R/parked.py" retrieve-parked "$WEIGHTS" "$WORK/unsigned" --serial 10 --ssh ssh.exe
# 또는
"$PY" -IB "$R/parked.py" package "$PLAN" "$WEIGHTS" "$WORK/unsigned" --serial 10
```

3. `a32a3bdee`의 기존 `jetlinkd-rs`에는 시험 인계 기능이 없습니다. **관리자와 전원 감시는 계속 실행합니다.** 별도 실기 적용 승인 후 P단에서 원본 실행 파일과 복구 수단을 확보하고, 검증된 새 ARM64 `jetlinkd-rs`를 관리자가 사용하는 `/data/openpilot/rust/bin/jetlinkd-rs` 경로에 원자적으로 설치합니다. 기존 관리자 자식 중 **정확한 `jetlinkd-rs --run` 하나만** 정상 종료(SIGTERM)하여 관리자가 같은 경로에서 재실행하도록 합니다. PID와 부모, 실행 경로와 해시를 재확인합니다. 관리자 변경·재시작은 필요 없습니다. 임시 폴더에 새 파일을 복사하기만 하면 기존 프로세스가 계속 동작합니다. 새 소유자 하나와 `/data/jetson-pull/r2-lease.sock`, 최초 프로필의 새 USB 세대, CCNC 및 검증된 모델을 확인하지 못하면 중단합니다. 기존 소켓이나 잠금을 삭제하거나 두 번째 소유자를 시작하지 마세요.
4. `JetlinkMode=0`과 최신 P단·정차·보조 해제 상태를 유지합니다. NOO v8과 PX421은 그래프 해시를 공유하므로 실제 USB 모드, Grid8 ID, 해시, 기존 선택과 모델 검증 세대가 모두 일치해야 합니다. 다음은 NOO v8일 때만 쓰는 예입니다. 기존 수신기의 별도 기본 저장소는 여전히 LS2여야 합니다.
5. **별도 승인된 설치에 한해** PC에서 기존 페어링 키에 맞게 `comma_pull/sign_release.py`로 `421402` 목록에 오프라인 서명하고 미서명본과 비교합니다. 시험 폴더 `signed`에 `jetson-release.json`, `jetson-release.json.sig`, `grid8-timing.tar`와 원시 조각 2개를 준비해 파일별 SHA-256을 대조합니다. 서명용 개인키를 보내지 마세요. 아래 설치 예제는 지정한 폴더만 읽고 기존 수신기의 서명·번호·주차 확인과 복구 절차를 사용합니다. 운영 Git 목록을 바꾸지 않습니다. `hold.sock`은 이 설치 중 USB를 유지할 때만 사용합니다. 설치 후 LS2의 새 연결 세대와 r2 제공 여부를 확인합니다. 이미 같은 설치라면 재설치하지 않습니다.

```sh
cd /data/tmp/nx4-r2
./r2_parked --offline parked.bin &&
./r2_parked --check-park &&
./r2_install --install-signed springbock_noo_v8 ./signed &&
./r2_parked --stage-private ls2-nav-v2-a0
```

6. 이전 시험 디렉터리가 남았거나 세대가 달라지면 중단됩니다. 아래 **PC Bash** 명령은 콤마4 관리 연결의 표준 입력으로 1초마다 `+`를 보냅니다. 콤마4 내부에서 신호를 생성하거나 SSH 입력을 분리하지 마세요. 젯슨 USB 재연결과 무관한 콤마4 관리 경로를 사용합니다.

```bash
while printf +; do sleep 1; done | ssh -T comma4-ts 'cd /data/tmp/nx4-r2 && exec ./r2_parked --parked-usb parked.bin --latency-out latency.jsonl'
```

7. 감독 중인 소유자가 잠금을 계속 보유하고, 기존 작업자를 종료한 뒤 전용 캐시와 소켓을 사용합니다. 주차 조건 상실, 모드 변경, 종료·강제 종료에 따른 소켓 단절, 3초간 신호 없음 또는 120초 만료 시 진단을 중지하고 운영 경로로 복귀합니다. 소유자 자체가 사라지면 관리자가 운영 모드로 재실행합니다. 주차 조건이 사라지면 시험은 무효입니다. 모델 전환에는 다시 안전한 주차 상태가 필요합니다. 젯슨의 진단용 120초 타이머는 별도로 유지됩니다.
8. 172개 응답의 2,214개 값, 예측 114건, 기본 곡률 47건, 조향 보정 44건과 직렬화 해시가 일치해야 합니다. 두 구간은 각각 최솟값·p50·p95·p99·최댓값을 출력합니다. 조향·직렬화 포함 **모든 프레임이 50ms 미만**이어야 합니다. JSONL에는 콤마4 단조 시각과 두 지연값(ns), 젯슨 GPU·GPU 전처리·호스트 전체(us), USB 왕복 구간(ns)이 기록됩니다. USB 구간에는 호스트 처리도 포함됩니다. 오프라인은 로컬 디코딩 시간만 측정합니다. 실제 차량 명령은 발행하지 않습니다.
9. 성공 시 `restored=ls2-nav-v2-a0 fresh_generation=...`, 실제 USB·CCNC와 검증된 모델의 같은 세대, 잠금 소유자 하나와 양쪽 서비스 상태를 대조합니다. 단절·오류 후에는 별도로 복귀를 확인합니다. 기준 모델 복귀가 확인되지 않으면 주행하지 마세요. 실기·공개 배포 승인은 별개입니다.
