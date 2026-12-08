# ComicFlow 소스 빌드 안내

이 문서는 릴리스에 첨부되는 소스 번들(`ComicFlow-<version>-source.zip`)에 포함됩니다.
LGPL-2.1로 배포되는 `rawler`를 수정한 뒤 다시 빌드하려는 사용자를 위한 안내입니다.

## 번들 구성

```text
ComicFlow-<version>-source/
  comicflow/          ComicFlow 애플리케이션 소스 (MIT)
  rawler-0.8.0/       rawler 원본 소스 (LGPL-2.1, 수정 없음)
  licenses/LGPL-2.1.txt
  SOURCE-OFFER.txt
  SOURCE-MANIFEST.txt
```

## 요구 사항

- Windows 10/11 x64
- Rust stable 1.98 이상 (MSVC 툴체인)
- Visual Studio 2022 Build Tools (C++ 데스크톱, Windows 10/11 SDK)
- NASM (AVIF `rav1d` 어셈블리 빌드용, `scoop install nasm`)
- 선택: `pdfium.dll` (PDF 지원), 7-Zip, Inno Setup 6

## 그대로 빌드

```powershell
cd comicflow
cargo build --release
```

`target\release\comicflow.exe`가 생성됩니다. 패키징까지 하려면 `tools\build.ps1`을
실행하세요. 이때 `pdfium.dll`이 필요하면 `tools\prepare_runtime.ps1`을 먼저 실행합니다.

## 수정한 rawler로 다시 빌드 (재링크)

1. `rawler-0.8.0` 폴더의 소스를 원하는 대로 수정합니다. 수정한 부분은 LGPL-2.1에
   따라 소스와 수정 내역을 함께 공개해야 합니다.
2. `comicflow/Cargo.toml`의 기존 `[patch.crates-io]` 항목에 rawler 경로를 추가합니다.

   ```toml
   [patch.crates-io]
   egui-wgpu = { path = "vendor/egui-wgpu" }
   rawler = { path = "../rawler-0.8.0" }
   ```

3. 다시 빌드합니다.

   ```powershell
   cd comicflow
   cargo build --release
   ```

4. rawler의 공개 API가 바뀌었다면 `comicflow/crates/comicflow-core/src/decode/raw.rs`의
   호출부를 함께 수정합니다.

## 참고

- `comicflow/vendor/egui-wgpu`는 HDR 출력을 위한 로컬 포크입니다. 빌드에 필요하므로
  삭제하지 마세요.
- ComicFlow 애플리케이션 코드는 MIT 라이선스입니다. 자세한 내용은
  `comicflow/LICENSE`와 `SOURCE-OFFER.txt`를 참고하세요.
- 이 번들은 특정 시점의 작업 트리를 그대로 담습니다. `SOURCE-MANIFEST.txt`의 커밋
  해시와 빌드 환경을 함께 확인하세요.
