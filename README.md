<p align="center"><img src="crates/comicflow-app/assets/icon.png" width="96" alt=""></p>

<h1 align="center">ComicFlow</h1>

<p align="center">만화·웹툰·사진을 위한 Windows 이미지 뷰어</p>

---

## 특징

- **빠른 페이지 넘김** – 화면 크기에 맞춰 디코드하고, 다음/이전 페이지를 미리 준비합니다. 8K 세로 웹툰 연속 보기는 프레임 시간 p95 16.7 ms로 측정했습니다(60 fps 한계 수준).
- **두 페이지 보기 + RTL** – 스프레드, 표지 단독 보기, 오른쪽→왼쪽 읽기를 지원합니다. RTL에서는 화면 클릭의 좌/우 넘김도 함께 반전됩니다.
- **페이지 경계 안내** – 첫/마지막 페이지에서 더 이동하려 하면 “첫 번째 페이지입니다.” / “마지막 페이지입니다.” 토스트를 표시합니다.
- **맑은 고딕 UI** – Windows 기본 맑은 고딕 regular/bold를 사용하고, 100% DPI에서도 정수 크기로 렌더링합니다. 고정폭 값만 Consolas를 사용합니다.
- **연속 보기(웹툰)** – 긴 이미지를 세로로 이어 보며, 화면에 필요한 부분만 타일로 업로드합니다.
- **거의 모든 이미지 포맷** – JPEG/PNG/APNG/WebP/GIF/TIFF/BMP/TGA/ICO/PNM/QOI/DDS, SVG, JPEG XL, HEIC, AVIF를 엽니다.
- **압축 파일과 PDF** – ZIP/CBZ, 7z/CB7, RAR/CBR, PDF를 폴더처럼 탐색합니다.
- **RAW · HDR** – NEF/CR2/ARW 등 RAW와 EXR/HDR/PFM/JPEG XR을 열고, ACES 톤매핑으로 SDR 화면에 자연스럽게 표시합니다.
- **HEIC/AVIF 내장 디코더** – Windows 스토어 코덱 확장 없이도 HEIC와 AVIF가 열립니다. (순수 Rust 디코더)
- **HDR 출력** – HDR 모니터에서 자동/켜기/끄기를 설정 즉시 전환할 수 있고, 창을 다른 모니터로 옮기면 HDR 상태를 다시 계산합니다.
- **썸네일 · 북마크 · 슬라이드쇼** – 사이드바 썸네일, 페이지 북마크, 자동 넘김을 지원합니다.
- **폴더 이동** – `[` / `]`로 이전/다음 폴더를 자연 정렬 순서로 넘깁니다.
- **EXIF/파일 정보** – `I` 키로 카메라·렌즈·노출·ISO·촬영일과 파일 정보를 표시합니다.
- **메모리 관리** – 바이트 예산 캐시, 디스크 스필, 미리보기/썸네일 캐시로 대형 파일을 열어도 메모리를 예측 가능하게 유지합니다.
- **Windows 통합** – 탐색기 우클릭 메뉴, 고DPI, 사용자 단위 설치, 포터블 패키지를 지원합니다.
- **오프라인** – 인터넷에 아무것도 보내지 않습니다. 모든 디코드와 캐시는 로컬에서 처리됩니다.

## 지원 형식

| 구분 | 형식 |
|---|---|
| 이미지 | JPEG, PNG/APNG, WebP, GIF, TIFF(16/32-bit float), BMP, TGA, ICO/CUR, PNM, QOI, DDS, SVG, JPEG XL |
| 사진 | HEIC, AVIF, NEF/CR2/ARW 등 RAW |
| HDR | EXR, Radiance HDR, PFM, JPEG XR (`.jxr`, `.wdp`, `.hdp`) |
| 문서/묶음 | PDF, ZIP/CBZ, 7z/CB7, RAR/CBR |

- RAW는 `rawler`, PDF는 `pdfium`, HEIC는 `zune-heic`(+`heifer` 폴백), AVIF는 `avif-decode`+`rav1d`를 사용합니다.
- HEIC/AVIF는 Windows HEIF/AV1 코덱 확장이 없어도 동작합니다.
- JPEG XR은 Windows에 내장된 WIC JPEG XR 코덱을 사용하며, HDR(부동소수점) 파일은 하이라이트 범위를 유지해 톤매핑합니다.

## 설정

상단 톱니 버튼이나 `설정`에서 바로 바꿀 수 있습니다.

- 보기: 맞춤 방식, 확대 허용, 두 페이지/표지 단독, 읽기 방향(LTR/RTL), 연속 보기, 페이지 간격
- 화면: 테마(라이트/다크), 강조색, 배경(단색/체커보드), 썸네일 사이드바
- 조작: 클릭 넘김 사용/영역(10–45%), 슬라이드쇼 간격, 단축키
- 성능: 페이지 캐시(MB), 프리페치 수, mmap 캐시, 유휴 캐시 해제 시간
- HDR/RAW: 톤매핑 연산자, 노출, 감마, 채도, 대비, 자동 노출
- 기타: 탐색기 메뉴 등록/해제, 설정 초기화

설정은 `%APPDATA%\ComicFlow\settings.json`에 저장됩니다.

## 주요 단축키

| 키 | 동작 |
|---|---|
| `←` `→` / `Space` | 이전 / 다음 페이지 (RTL에서도 방향키는 그대로이며, 화면 클릭만 반전됩니다) |
| `[` `]` | 이전 / 다음 폴더 |
| `L` | 읽기 방향 전환 (LTR ↔ RTL) |
| `D` | 두 페이지 보기 |
| `V` / `C` | 연속 보기 |
| `T` | 썸네일 사이드바 |
| `B` | 북마크 |
| `G` | 페이지 이동 |
| `F` / `W` / `H` | 맞춤 / 너비 맞춤 / 높이 맞춤 |
| `1` | 원본 크기 |
| `F11` | 전체 화면 |
| `I` | 파일/EXIF 정보 |
| `Ctrl+H` | HDR/RAW 톤매핑 패널 |
| `S` | 슬라이드쇼 |
| `O` | 파일/폴더 열기 |
| `F1` / `?` | 단축키 목록 |

## 설치

1. [Releases](../../releases)에서 `ComicFlow-Setup-1.1.8.exe`를 받아 실행합니다.
2. **"Windows의 PC 보호"** 창이 뜨면 → **추가 정보** → **실행**. (코드 서명 인증서가 없는 개인 프로젝트라서 뜨는 경고입니다. 소스는 모두 이 저장소에 있습니다.)
3. 관리자 권한 없이 내 계정에만 설치됩니다(`%LOCALAPPDATA%\Programs\ComicFlow`).

- 설치 중 **탐색기 우클릭 메뉴**를 선택적으로 등록할 수 있습니다.
- 제거: **설정 → 앱 → 설치된 앱 → ComicFlow → 제거**
- 설치 없이 쓰려면 `ComicFlow-1.1.8-portable.7z`를 풀어 `comicflow.exe`를 실행하면 됩니다.

## 요구 사항

- Windows 11, x64 (Windows 10은 개발 환경에서 검증하지 않았습니다)
- DirectX 12 지원 GPU 권장 (GPU가 없는 환경의 소프트웨어 렌더링은 검증하지 않았습니다)
- PDF를 열려면 `pdfium.dll`이 exe 옆에 있어야 합니다(설치본/포터블에 포함).

## 알려진 한계

- **관리자 권한 실행** – ComicFlow는 관리자 권한이 필요 없습니다. 관리자 권한으로 실행하면 Windows의 세션 분리 때문에 탐색기에서 연결한 드라이브 문자가 보이지 않을 수 있습니다. 이때는 일반 권한으로 다시 실행하거나 UNC 경로(`\\server\share\...`)를 사용하세요.
- **HEIC 4:4:4** – 기본 디코더가 지원하지 않아 두 번째 디코더로 폴백합니다. 24MP 기준 약 1.4초 걸립니다(4:2:0은 0.16초).
- **AVIF HDR** – 10-bit SDR은 16-bit로 표시하지만, PQ/HLG HDR 톤매핑은 아직 지원하지 않습니다.
- **RDP 환경** – 원격 데스크톱에서는 GPU 표면 재생성 때문에 작업 관리자의 메모리 수치가 실제 사용량보다 크게 보일 수 있습니다.

## 개인정보

ComicFlow는 **인터넷에 아무것도 보내지 않습니다.** 이미지 디코드, 캐시, 설정 저장은 모두 로컬에서 처리됩니다. 시스템 변경은 탐색기 메뉴 등록(선택 사항)과 `%APPDATA%\ComicFlow`·`%LOCALAPPDATA%\ComicFlow`에 대한 설정·캐시 저장으로 한정됩니다.

## 직접 빌드

필요한 것:

- Rust stable 1.98+ (MSVC)
- Visual Studio 2022 Build Tools (C++ 데스크톱, Windows 10/11 SDK)
- **NASM** (`scoop install nasm`) – AVIF `rav1d` 어셈블리 빌드용
- 선택: 7-Zip(포터블), Inno Setup 6(설치 프로그램)
- 선택: `pdfium.dll` (`tools\prepare_runtime.ps1`이 pypdfium2에서 복사)

```powershell
./tools/build.ps1
```

`dist\ComicFlow\comicflow.exe`, 포터블 7z, 설치 프로그램이 만들어집니다.

```powershell
cargo fmt --all -- --check                            # 포맷 확인
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked                       # 단위 테스트
./tools/test_all.ps1 -SoakMinutes 10                  # 아카이브 + M8 안정성/소크 검사
```

## 라이선스

ComicFlow 자체 코드는 MIT 라이선스입니다 (`LICENSE`, `LICENSE-MIT`).
`vendor/egui-wgpu`는 MIT 또는 Apache-2.0으로 배포되며 `LICENSE-APACHE`를 함께 둡니다.

제3자 구성 요소와 각 라이선스 목록은 [`THIRD_PARTY_NOTICES.txt`](THIRD_PARTY_NOTICES.txt)에 있습니다.

- RAW 디코드(`rawler`, LGPL-2.1)는 수정 없이 정적 링크합니다. LGPL-2.1 전문
  (`licenses/LGPL-2.1.txt`), 3년 서면 제공 안내(`SOURCE-OFFER.txt`), 애플리케이션과
  rawler 원본 소스, 재링크 안내를 담은 `ComicFlow-<version>-source.zip`을 릴리스에
  함께 제공합니다.
- PDF(`pdfium`)는 BSD-3-Clause, HEIC/AVIF 디코더는 MIT/Apache-2.0/BSD 계열이며 AVIF 파서(`avif-parse`)는 MPL-2.0입니다.
