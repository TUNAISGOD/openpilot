# Parallax 4.2.1과 Springbock NOO v8 서명 검증

저장소 루트에서 Python 3.12와 cryptography로 [두 공식 배포 명세](../jetlink/nx4_ccnc/px421/README.md)의 Ed25519 서명, 런타임 커밋, 공통 ONNX와 그래프 규격, 일반 Parallax 4.2.1 가중치와 NOO의 기존 4.2.0 가중치·전용 엔진을 확인합니다. 검증은 PC에서만 실행하며 파일을 설치하지 않습니다.

```sh
python3 -I -B tools/tuna_parallax/verify.py --version 421 --profile parallax "$ASSETS/parallax.tar.gz" "$MODEL"
python3 -I -B tools/tuna_parallax/verify.py --version 420 --profile noo "$ASSETS/noo.tar.gz" "$MODEL"
```

검증 뒤 [NX4 CCNC 결합본 준비](../jetlink/nx4_ccnc/px421/README.md)와 [주차 전환기 설치·복구](../jetlink/nx4_ccnc/px_link/README.md)를 따르세요. 기존 4.2.0 원본 검증에는 `--version 420`을 지정합니다. 4.2.0 또는 4.0.7에서 이전할 때는 기존 엔진을 검증해 별도 경로로 복사할 수 있습니다.

## 이전 Parallax Personal 3.10.4

3.10.4는 당근웹 선택 목록에서 제외됐습니다. 기존 버전의 검증 자료는 이전 장치의 복귀와 공통 ONNX 확인을 위해 보관합니다. 이 폴더의 도구로 새 런타임을 설치하지 마세요.

- 새 모델은 [NX4 CCNC와 Grid8 모델 선택](../../docs/TUNA-RUST/Jetson.md)을 참고하세요.
- 기존 3.10.4 장치에서는 P단 정차와 주행 보조 해제를 확인하고 기본 V8 서버로 복귀하세요. 기존 LS2 선택 정보는 유지합니다.
- [젯슨 전환기](../jetlink/nx4_ccnc/px_link/README.md)의 전용 정리 절차는 새 엔진과 CCNC 작동 및 LS2 복귀 확인 후 사용합니다. 두 신규 프로필의 공통 파일과 V8 캐시는 보존해야 합니다.

### 3.10.4 원본만 검증

이전 명령과의 호환성을 위해 `--profile` 생략 시 3.10.4를 검사합니다. 아래 첫 명령은 서명과 두 파일, 번들 내부 커밋과 모델 규격을 검사합니다. 두 번째는 NumPy가 필요합니다. 고정 해시를 통과한 번들의 지정된 파일만 임시 폴더에 복사하여 실제 측면 이력의 4·5프레임 경계, 미래 프레임 배제, 초기화와 영상 전송을 시험합니다.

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
