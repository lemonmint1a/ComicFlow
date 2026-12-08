//! Headless diagnostics.
//!
//! M3 decodes every raster/vector/HDR format plus archives and PDFs so the
//! self-test can be used as the format regression gate.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Instant;

use comicflow_core::decode;
use comicflow_core::formats::{self, Kind};
use comicflow_core::source::{self, Source};

/// Self-test decode budget: large enough to exercise scaling, small enough to
/// stay far below the app's memory targets.
const MAX_PIXELS: u64 = 16_000_000;
const MAX_SIDE: u32 = 8192;

fn main() {
    // `args()` panics on an unpaired UTF-16 surrogate in a path; keep OS
    // strings and only compare the ASCII option names lossily.
    let args: Vec<std::ffi::OsString> = std::env::args_os().skip(1).collect();
    let option = |value: &std::ffi::OsString| value.to_string_lossy().into_owned();

    if args
        .iter()
        .any(|arg| matches!(option(arg).as_str(), "--version" | "-V"))
    {
        println!(
            "{} {} (cli)",
            comicflow_core::APP_NAME,
            comicflow_core::VERSION
        );
        return;
    }

    if let Some(position) = args.iter().position(|arg| option(arg) == "--decode") {
        let Some(path) = args
            .get(position + 1)
            .map(|value| PathBuf::from(value.clone()))
        else {
            eprintln!("--decode에는 파일 경로가 필요합니다");
            std::process::exit(2);
        };
        match decode_path(&path) {
            Ok(()) => {}
            Err(message) => {
                eprintln!("decode 실패: {message}");
                std::process::exit(1);
            }
        }
        return;
    }

    if let Some(position) = args.iter().position(|arg| option(arg) == "--list") {
        let path = args
            .get(position + 1)
            .map(|value| PathBuf::from(value.clone()))
            .unwrap_or_else(|| PathBuf::from("."));
        if let Err(message) = list_folder(&path) {
            eprintln!("list 실패: {message}");
            std::process::exit(1);
        }
        return;
    }

    if let Some(position) = args.iter().position(|arg| option(arg) == "--self-test") {
        let path = args
            .get(position + 1)
            .map(|value| PathBuf::from(value.clone()))
            .unwrap_or_else(|| PathBuf::from("."));
        if let Err(message) = self_test(&path) {
            eprintln!("self-test 실패: {message}");
            std::process::exit(1);
        }
        return;
    }

    print_help();
}

fn print_help() {
    println!(
        "{} {} (cli)\n\nUSAGE:\n    comicflow-cli [OPTIONS]\n\nOPTIONS:\n    --list <PATH>       List pages of a folder, archive or PDF\n    --self-test [PATH]  Scan PATH and decode every supported page format\n    --decode <PATH>     Decode one image and print stats\n    -V, --version       Print the version\n    -h, --help          Print this help",
        comicflow_core::APP_NAME,
        comicflow_core::VERSION
    );
}

fn list_folder(path: &Path) -> Result<(), String> {
    let (source, _) =
        source::open_paths(&[path.to_path_buf()]).map_err(|error| error.to_string())?;
    println!("source: {} ({} pages)", source.display_name(), source.len());
    for index in 0..source.len() {
        println!(
            "{:>4}  {}",
            index + 1,
            source.page_name(index).unwrap_or("?")
        );
    }
    Ok(())
}

fn self_test(path: &Path) -> Result<(), String> {
    println!("ComicFlow self-test (M6)");
    println!("path: {}", path.display());
    println!(
        "budget: {} MP, max side {} px",
        MAX_PIXELS / 1_000_000,
        MAX_SIDE
    );

    if path.is_file() {
        inspect_file(path)?;
        return Ok(());
    }
    if !path.is_dir() {
        return Err(format!("경로를 찾을 수 없습니다: {}", path.display()));
    }

    let mut counts: BTreeMap<&'static str, usize> = BTreeMap::new();
    let mut unsupported = 0usize;
    let mut decoded_total = 0usize;
    let mut decoded_ok = 0usize;
    let mut decoded_skipped = 0usize;
    let mut failures: Vec<String> = Vec::new();

    let entries =
        std::fs::read_dir(path).map_err(|error| format!("{}: {error}", path.display()))?;

    for entry in entries {
        let entry = entry.map_err(|error| error.to_string())?;
        let entry_path = entry.path();
        if !entry_path.is_file() {
            continue;
        }

        let kind = formats::classify(&entry_path);
        if kind == Kind::Unknown {
            unsupported += 1;
            continue;
        }
        *counts.entry(kind_name(kind)).or_default() += 1;

        if is_decodable(&entry_path) {
            decoded_total += 1;
            match decode_path(&entry_path) {
                Ok(()) => decoded_ok += 1,
                Err(message) if message.contains("아직 지원하지 않는 형식") => {
                    decoded_skipped += 1;
                    println!("  skip {:<28} {message}", file_label(&entry_path));
                }
                Err(message) => {
                    println!("  FAIL {:<28} {message}", file_label(&entry_path));
                    failures.push(format!("{}: {message}", entry_path.display()));
                }
            }
        } else if matches!(kind, Kind::Zip | Kind::Rar | Kind::SevenZip | Kind::Pdf) {
            decoded_total += 1;
            let tested = source::open_paths(std::slice::from_ref(&entry_path))
                .map_err(|error| error.to_string())
                .and_then(|(source, _)| test_source_pages(&*source));
            match tested {
                Ok(()) => decoded_ok += 1,
                Err(message) => {
                    println!("  FAIL {:<28} {message}", file_label(&entry_path));
                    failures.push(format!("{}: {message}", entry_path.display()));
                }
            }
        }
    }

    println!("\nfiles by kind:");
    if counts.is_empty() {
        println!("  (지원 파일 없음)");
    } else {
        for (kind, count) in counts {
            println!("  {kind:<8} {count}");
        }
    }
    if unsupported > 0 {
        println!("  unsupported {unsupported}");
    }

    println!("\ndecoded: {decoded_ok}/{decoded_total} ({decoded_skipped} skipped)");
    if failures.is_empty() {
        println!("OK");
        Ok(())
    } else {
        Err(format!("{} failure(s)", failures.len()))
    }
}

fn inspect_file(path: &Path) -> Result<(), String> {
    let kind = formats::classify(path);
    println!(
        "file kind: {} ({})",
        kind_name(kind),
        formats::kind_label(path)
    );

    match kind {
        Kind::Image | Kind::Hdr | Kind::Raw if is_decodable(path) => decode_path(path),
        Kind::Zip | Kind::Rar | Kind::SevenZip | Kind::Pdf => {
            let (source, _) =
                source::open_paths(&[path.to_path_buf()]).map_err(|error| error.to_string())?;
            test_source_pages(&*source)
        }
        _ => Err("지원하지 않는 파일입니다".to_owned()),
    }
}

fn test_source_pages(source: &dyn Source) -> Result<(), String> {
    let mut ok = 0usize;
    let mut skipped = 0usize;
    let mut failures = 0usize;

    for index in 0..source.len() {
        let name = source.page_name(index).unwrap_or("?");
        match decode::load_source_page(source, index, MAX_PIXELS, MAX_SIDE) {
            Ok((image, stats)) => {
                ok += 1;
                println!(
                    "  ok  {:>3} {:<24} {}x{} (디코드 {:.1} ms)",
                    index + 1,
                    name,
                    image.size.w,
                    image.size.h,
                    stats.decode_ms
                );
            }
            Err(message) if message.contains("아직 지원하지 않는 형식") => {
                skipped += 1;
                println!("  skip {:>2} {:<24} {message}", index + 1, name);
            }
            Err(message) => {
                failures += 1;
                println!("  FAIL {:>2} {:<24} {message}", index + 1, name);
            }
        }
    }

    println!("\npages: {ok} ok, {skipped} skipped, {failures} failed");
    if failures == 0 {
        println!("OK");
        Ok(())
    } else {
        Err(format!("{failures} page failure(s)"))
    }
}

fn is_decodable(path: &Path) -> bool {
    matches!(formats::classify(path), Kind::Image | Kind::Hdr | Kind::Raw)
}

fn decode_path(path: &Path) -> Result<(), String> {
    let started = Instant::now();
    let (image, stats) =
        decode::decode_file(path, MAX_PIXELS, MAX_SIDE).map_err(|error| error.to_string())?;
    let elapsed = started.elapsed().as_secs_f64() * 1000.0;
    let megabytes = image.nbytes() as f64 / (1024.0 * 1024.0);

    println!(
        "  ok  {:<24} {:<12} {}x{} -> {}x{} ({}bit, 1/{}, {:.1} ms, {:.1} MB)",
        file_label(path),
        image.format,
        stats.source.w,
        stats.source.h,
        stats.output.w,
        stats.output.h,
        image.pixels.bits(),
        stats.divisor,
        elapsed,
        megabytes
    );
    if image.is_raw {
        println!(
            "      RAW: sensor {}x{} · preview={} · {}",
            image.full_size.w,
            image.full_size.h,
            image.is_preview,
            image.info.summary()
        );
        if !image.info.note.is_empty() {
            println!("      note: {}", image.info.note);
        }
    } else {
        let summary = image.info.summary();
        if !summary.is_empty() {
            println!("      exif: {summary}");
        }
    }
    if image.pixels.is_float() {
        let (_, tone) = decode::tonemap::display_image(&image);
        println!(
            "      tone: {} · auto {:.2} EV · total {:.2} EV · DR {:.1} EV · peak {:.2}",
            tone.operator, tone.auto_ev, tone.total_ev, tone.dynamic_range, tone.peak
        );
    }
    Ok(())
}

fn file_label(path: &Path) -> String {
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.display().to_string());
    if name.chars().count() > 28 {
        let mut truncated: String = name.chars().take(25).collect();
        truncated.push_str("...");
        truncated
    } else {
        name
    }
}

fn kind_name(kind: Kind) -> &'static str {
    match kind {
        Kind::Dir => "dir",
        Kind::Image => "image",
        Kind::Hdr => "hdr",
        Kind::Raw => "raw",
        Kind::Zip => "zip",
        Kind::Rar => "rar",
        Kind::SevenZip => "7z",
        Kind::Pdf => "pdf",
        Kind::Unknown => "unknown",
    }
}
