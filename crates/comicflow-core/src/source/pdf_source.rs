//! PDF source rendered with pdfium.
//!
//! `pdfium.dll` must be next to the executable, or `COMICFLOW_PDFIUM_DLL`
//! must point at it. The build script copies the DLL from pypdfium2 for local
//! development.
//!
//! A `PdfDocument` is tied to the pdfium instance and is not safely usable
//! from several threads. Opening the file for every page also re-parsed the
//! whole document and made long PDFs extremely slow. One dedicated worker owns
//! the open document and renders requests from the decode pool.

use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Sender, SyncSender};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Instant;

use pdfium_render::prelude::*;

use super::{Source, SourceError};
use crate::decode::{DecodeStats, ImageData, PixelData, Size};

static PDFIUM: OnceLock<Result<Arc<Pdfium>, String>> = OnceLock::new();

/// A crafted PDF can declare millions of pages. `page_names` materializes one
/// `String` per page at open time, so cap the count before doing that.
const MAX_PDF_PAGES: usize = 100_000;

#[cfg(windows)]
fn is_elevated() -> bool {
    use windows::Win32::UI::Shell::IsUserAnAdmin;
    unsafe { IsUserAnAdmin().as_bool() }
}

#[cfg(not(windows))]
fn is_elevated() -> bool {
    false
}

struct PdfRenderRequest {
    index: usize,
    max_pixels: u64,
    max_side: u32,
    reply: SyncSender<Result<(ImageData, DecodeStats), SourceError>>,
}

pub struct PdfSource {
    uid: String,
    display: String,
    path: PathBuf,
    page_names: Vec<String>,
    tx: Mutex<Sender<PdfRenderRequest>>,
}

impl PdfSource {
    pub fn open(path: impl AsRef<Path>) -> Result<Self, SourceError> {
        let path = path.as_ref().to_path_buf();
        if !path.is_file() {
            return Err(SourceError::new(format!(
                "PDF 파일이 아닙니다: {}",
                path.display()
            )));
        }

        let pdfium = shared_pdfium()?;
        let (tx, rx) = mpsc::channel::<PdfRenderRequest>();
        let (init_tx, init_rx) = mpsc::sync_channel::<Result<usize, SourceError>>(1);
        let worker_path = path.clone();

        std::thread::Builder::new()
            .name("comicflow-pdf".to_owned())
            .spawn(move || {
                let document = match pdfium.load_pdf_from_file(&worker_path, None) {
                    Ok(document) => document,
                    Err(error) => {
                        let _ =
                            init_tx.send(Err(SourceError::new(format!("PDF 열기 실패: {error}"))));
                        return;
                    }
                };
                let page_count = document.pages().len().max(0) as usize;
                if page_count == 0 {
                    let _ = init_tx.send(Err(SourceError::new("PDF에 페이지가 없습니다")));
                    return;
                }
                if page_count > MAX_PDF_PAGES {
                    let _ = init_tx.send(Err(SourceError::resource_limit(format!(
                        "PDF 페이지가 너무 많습니다 ({page_count}, 최대 {MAX_PDF_PAGES})"
                    ))));
                    return;
                }
                let _ = init_tx.send(Ok(page_count));

                // Keep the parsed document open for the lifetime of the
                // worker. Sending a request is the only per-page work.
                while let Ok(request) = rx.recv() {
                    // pdfium is a C library reached through FFI. A malformed
                    // page can still trigger a Rust-side panic (index math or
                    // an assertion); keep it inside this page's result.
                    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        render_from_document(
                            &document,
                            request.index,
                            request.max_pixels,
                            request.max_side,
                        )
                    }))
                    .unwrap_or_else(|payload| {
                        Err(SourceError::new(format!(
                            "PDF 렌더 작업이 중단되었습니다: {}",
                            panic_text(&*payload)
                        )))
                    });
                    let _ = request.reply.send(result);
                }
            })
            .map_err(|error| SourceError::new(format!("PDF 워커 시작 실패: {error}")))?;

        let page_count = init_rx
            .recv()
            .map_err(|_| SourceError::new("PDF 초기화 워커가 예기치 않게 종료되었습니다"))??;
        let page_names = (1..=page_count)
            .map(|page| format!("PDF {page}페이지"))
            .collect();
        let display = path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| path.display().to_string());

        Ok(Self {
            uid: format!("pdf:{}", path.display()),
            display,
            path,
            page_names,
            tx: Mutex::new(tx),
        })
    }
}

impl Source for PdfSource {
    fn uid(&self) -> &str {
        &self.uid
    }

    fn display_name(&self) -> &str {
        &self.display
    }

    fn path(&self) -> Option<&Path> {
        Some(&self.path)
    }

    fn kind(&self) -> &'static str {
        "pdf"
    }

    fn len(&self) -> usize {
        self.page_names.len()
    }

    fn page_name(&self, index: usize) -> Option<&str> {
        self.page_names.get(index).map(String::as_str)
    }

    fn read_page(&self, _index: usize) -> Result<Vec<u8>, SourceError> {
        Err(SourceError::new("PDF는 render_page를 사용합니다"))
    }

    fn render_page(
        &self,
        index: usize,
        max_pixels: u64,
        max_side: u32,
    ) -> Result<Option<(ImageData, DecodeStats)>, SourceError> {
        let (reply, result) = mpsc::sync_channel(1);
        let sender = self
            .tx
            .lock()
            .map_err(|_| SourceError::new("PDF 워커 채널이 손상되었습니다"))?;
        sender
            .send(PdfRenderRequest {
                index,
                max_pixels,
                max_side,
                reply,
            })
            .map_err(|_| SourceError::new("PDF 워커가 종료되었습니다"))?;
        drop(sender);
        result
            .recv()
            .map_err(|_| SourceError::new("PDF 렌더 결과를 받지 못했습니다"))?
            .map(Some)
    }
}

fn panic_text(payload: &(dyn std::any::Any + Send)) -> String {
    if let Some(message) = payload.downcast_ref::<&'static str>() {
        (*message).to_owned()
    } else if let Some(message) = payload.downcast_ref::<String>() {
        message.clone()
    } else {
        "알 수 없는 패닉".to_owned()
    }
}

fn render_from_document(
    document: &PdfDocument<'_>,
    index: usize,
    max_pixels: u64,
    max_side: u32,
) -> Result<(ImageData, DecodeStats), SourceError> {
    let started = Instant::now();
    let pages = document.pages();
    if index >= pages.len() as usize {
        return Err(SourceError::new("PDF 페이지 범위를 벗어났습니다"));
    }
    let page = pages
        .get(index as i32)
        .map_err(|error| SourceError::new(format!("PDF 페이지를 읽지 못했습니다: {error}")))?;

    // Record a 300-DPI equivalent as the source size so the normal
    // `maybe_redecode` path can request a sharper render when the user zooms.
    let point_width = page.width().value.max(1.0);
    let point_height = page.height().value.max(1.0);
    let source = Size::new(
        ((point_width * (300.0 / 72.0)).round() as u32).max(1),
        ((point_height * (300.0 / 72.0)).round() as u32).max(1),
    );
    let (target, resampled) = source.fit_budget(max_pixels.clamp(1, 16_000_000), max_side.max(1));

    let config = PdfRenderConfig::new()
        .set_target_width(target.w as i32)
        .set_maximum_height(target.h as i32);
    let bitmap = page
        .render_with_config(&config)
        .map_err(|error| SourceError::new(format!("PDF 렌더 실패: {error}")))?;

    let width = bitmap.width().max(1) as u32;
    let height = bitmap.height().max(1) as u32;
    let mut rgba = bitmap.as_rgba_bytes();
    let expected = (width as usize)
        .checked_mul(height as usize)
        .and_then(|pixels| pixels.checked_mul(4))
        .ok_or_else(|| SourceError::new("PDF 픽셀 크기가 너무 큽니다"))?;
    if rgba.len() < expected {
        return Err(SourceError::new(format!(
            "PDF 픽셀 크기가 올바르지 않습니다 ({} < {expected})",
            rgba.len()
        )));
    }
    rgba.truncate(expected);

    let stats = DecodeStats {
        source,
        output: Size::new(width, height),
        divisor: 1,
        resampled,
        decode_ms: started.elapsed().as_secs_f64() * 1000.0,
    };

    Ok((
        ImageData::new(Size::new(width, height), PixelData::Rgba8(rgba), "PDF"),
        stats,
    ))
}

fn shared_pdfium() -> Result<Arc<Pdfium>, SourceError> {
    match PDFIUM.get_or_init(|| {
        let dll = find_pdfium_dll().ok_or_else(|| {
            "pdfium.dll을 찾지 못했습니다 (COMICFLOW_PDFIUM_DLL 설정 필요)".to_owned()
        })?;
        let bindings = Pdfium::bind_to_library(&dll)
            .map_err(|error| format!("pdfium.dll 로드 실패: {error}"))?;
        Ok(Arc::new(Pdfium::new(bindings)))
    }) {
        Ok(pdfium) => Ok(Arc::clone(pdfium)),
        Err(message) => Err(SourceError::new(message.clone())),
    }
}

/// Locate `pdfium.dll` without searching the current directory. A bare
/// relative name would let a `pdfium.dll` in the folder being browsed (or the
/// working directory) take over, so only an explicit absolute override and the
/// executable's own directory are used. `tools/prepare_runtime.ps1` copies the
/// DLL next to the executable for development builds.
fn find_pdfium_dll() -> Option<PathBuf> {
    // Environment variables are inherited from the (usually unelevated)
    // parent shell. When this process is elevated, honouring them would let
    // an ordinary user point an administrator process at their own DLL.
    if !is_elevated() {
        for variable in ["COMICFLOW_PDFIUM_DLL", "PDFIUM_DYNAMIC_LIB_PATH"] {
            if let Some(value) = std::env::var_os(variable) {
                let path = PathBuf::from(value);
                let path = if path.is_dir() {
                    path.join("pdfium.dll")
                } else {
                    path
                };
                if path.is_absolute() && path.is_file() {
                    return Some(path);
                }
            }
        }
    }

    if let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent()
    {
        let candidate = dir.join("pdfium.dll");
        if candidate.is_file() {
            return Some(candidate);
        }
    }

    None
}
