# 콤마4 사전 컴파일 패키지

PC 또는 WSL의 AGNOS ARM64 릴리스 빌드 결과를 묶습니다. 빌드에 사용한 커밋을 지정하고, `--bin-dir`에는 `aarch64-unknown-linux-gnu/release` 디렉터리를 지정합니다.

```bash
bash rust/tools/tuna_c4_ui.sh /path/to/ui-stage
python3 rust/tools/tuna_c4_package.py pack --root . \
  --source-commit "$(git rev-parse HEAD)" \
  --bin-dir /path/to/aarch64-unknown-linux-gnu/release \
  --ui-dir /path/to/ui-stage \
  --output-dir /path/to/release
```

첫 명령은 PC의 AGNOS 교차 빌드 환경에서 실행합니다. 호스트의 Cap’n Proto 1.0.1, Rust 1.94.0과 wasm32 및 aarch64 대상, Node와 pnpm, 잠긴 Cargo 의존성, ARM64용 C++ 컴파일러와 SDK가 필요합니다. `CARGO_TARGET_DIR`는 작업 공간 밖의 절대 경로로, `CARROT_WEB_CAPNP_ROOT`는 대상 SDK의 Cap’n Proto `usr` 경로로 설정합니다. `ui-stage`는 없는 경로여야 합니다. 설정 변경 시 `node openpilot/selfdrive/carrot/webapp/web/apps/web/scripts/sync-catalog.mjs --write`로 목록을 갱신한 뒤 기본값과 번역을 검토합니다. 빌드는 원본 설정과 생성된 목록이 다르면 중단됩니다.

빈 출력 디렉터리를 사용합니다. `pack`은 기본 `tuna-c4.tar.gz`, 화면과 웹을 담은 `tuna-c4-ui.tar.gz`, `tuna-c4-manifest.json`, `SHA256SUMS`와 기본 실행 파일의 `tuna-c4-<이름>.xz`를 만듭니다. 생성된 매니페스트를 `rust/tuna-c4-manifest.json`으로 복사하고 이 파일만 변경하는 커밋을 빌드 커밋 바로 뒤에 둡니다. 게시 전 해당 커밋과 출력 디렉터리를 함께 검증합니다.

```bash
python3 rust/tools/tuna_c4_package.py verify --root . \
  --commit HEAD --archive /path/to/release/tuna-c4.tar.gz
python3 rust/tools/tests/test_tuna_c4_package.py -v
```

게시할 때는 검증한 출력 파일을 모두 같은 `tuna-c4-<빌드 커밋 SHA>` GitHub 릴리스에 올립니다. 기본 실행 파일 91개 기준으로 총 95개입니다. 중간 버전을 건너뛴 기기도 대상 릴리스 하나에서 필요한 파일을 받을 수 있도록 매번 전체 목록을 유지합니다. `SHA256SUMS`는 매니페스트와 압축 파일 두 개의 해시를 세 줄로 기록합니다. 개별 파일의 압축 전후 해시는 매니페스트에 기록되며 `verify`가 확인합니다.

이전 도우미는 기본 파일 91개 목록을 엄격히 검사하므로 화면과 웹을 별도로 포장합니다. `ac7de645d`에서 처음 올릴 때는 기존 도우미가 기본 패키지를 증분으로 준비하고 새 소스가 첫 부팅에서 추가 패키지를 받습니다. 정상 복귀까지 인터넷 연결을 유지하세요. 이후 업데이트에서는 두 패키지를 모두 미리 준비합니다. 새 도우미는 `ui`의 설정 해시, ABI, 압축 파일과 모든 구성 파일의 크기 및 SHA-256을 검사합니다. `rust/bin` 아래에 `libcarrot_onroad.so`, `carrot-web`, `carrot-collector`, `carrot-vision`과 `static`을 기본 프로그램과 한 번에 교체합니다. 검증에 실패하면 이전 설치를 보존합니다.

기본 패키지의 경우 아주 오래된 도우미는 전체 파일을 받습니다. 새 도우미가 설치된 뒤에는 크기와 SHA-256이 일치하는 실행 파일을 복사하고 나머지만 개별로 받습니다. 최초 설치, 증분 전송량이 전체 이상인 경우, 개별 파일 누락이나 검증 실패 시 전체 압축 파일을 사용합니다. 실행 파일 변경이 없어도 대상 커밋의 런타임 자산은 기존 절차로 확인합니다.

로컬 파일을 복사하고 해시를 확인하는 동안에는 다운로드 진행률이 갱신되지 않을 수 있습니다. 통신이 끊기면 같은 대상을 다시 시도할 때 완료된 파일을 검증해 재사용하고 중간에 끊긴 파일은 이어받습니다. 이전 `rust/bin`이 `rust/` 내부 디렉터리를 가리키는 심볼릭 링크이면 전체 패키지로 전환해 설치합니다.

이전 당근웹에서 처음 Git Pull을 하면 소스가 먼저 바뀌므로 재부팅 때 패키지를 받습니다. 새 업데이트 도우미가 설치된 뒤에는 수동 Git Pull에서 파일을 검증한 후 소스를 전환합니다. 콤마4는 Git에 포함된 런타임 자산을 준비하고 실행 파일을 설치합니다. 이후 현재 버전의 정상 부팅에는 패키지 다운로드가 필요 없습니다.

설치 중 전원이 끊기면 다음 부팅에서 이전 런타임을 복원한 뒤 설치를 다시 시도합니다. 설치가 실패하면 기존 실행 파일에 대응하는 이전 커밋으로 돌아갈 수 있는지 확인합니다. 전환과 충돌하는 로컬 수정이 있으면 Git의 `--keep` 검사에서 멈추고 복구 화면을 띄웁니다. 첫 설치에 실패해 기존 버전이 없을 때는 6999 복구 화면에서 오류 원인을 확인할 수 있습니다.

다운로드 전 Wi-Fi와 DNS가 준비될 시간을 두고 재시도합니다. 기존 Git 원격 이름이 `origin`이 아닌 경우에도 얕은 복제본의 누락된 빌드 커밋은 TUNA-RUST 공개 저장소에서 확인합니다. Git이 관리하는 펌웨어는 압축 자산에 있는 버전으로 교체하지 않습니다. Git LFS 자산은 파일의 크기와 해시, Git 필터가 만든 포인터가 소스와 일치해야 설치합니다. 기존 로컬 빌드 캐시와 주행 기록은 이 설치 도구에서 삭제하지 않습니다.
