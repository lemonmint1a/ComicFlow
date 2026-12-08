# Legacy milestone tests (M4–M7)

These scripts are kept for reference and are **not** part of the 1.0 gate.
Use [`../test_all.ps1`](../test_all.ps1) for the current suite (archive name
regression + M8 stability/soak).

| 파일 | 용도 |
|---|---|
| `test_m4.ps1` | M4 읽기 UX, 100페이지 이동, 타일/썸네일/애니메이션 |
| `test_m5.ps1` | M5 테마/단축키/북마크/전체화면 |
| `test_m6.ps1` | M6 RAW/HDR/EXIF |
| `test_m7.ps1` | M7 Windows 통합/패키징 |
| `make_m4_corpus.py` | M4/M5 코퍼스 생성 |
| `make_m6_corpus.py` | M6/M7 코퍼스 생성 |

The scripts were moved one directory down, so their defaults now point at
`..\..\target\release`, `..\..\dist` and `..\build.ps1`. The corpus generators
are next to the tests, so the `-Corpus` defaults (under `%TEMP%`) still work.
