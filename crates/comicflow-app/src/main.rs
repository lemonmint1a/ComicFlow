// Always use the GUI subsystem: a debug console window popping up on the
// primary monitor is distracting. When launched from an existing terminal the
// process still inherits its standard handles, so logs remain visible there.
#![windows_subsystem = "windows"]

//! ComicFlow Rust entry point.
//!
//! M3 scope: winit + wgpu + egui viewer over folders, archives, PDF and the
//! full raster/vector/HDR decoder set, with a `--smoke` switch for automated
//! launch/memory checks.

mod app;
mod crash;
mod file_icons;
mod fonts;
mod icons;
mod loader;
mod monitor;
mod theme;
mod thumb_cache;
mod ui;
mod win32;

#[cfg(feature = "dev-tools")]
use std::path::Path;
use std::path::PathBuf;
use std::time::Instant;

use comicflow_core::settings::Settings;
use mimalloc::MiMalloc;

#[global_allocator]
static GLOBAL: MiMalloc = MiMalloc;

/// Launch options parsed from the command line.
#[derive(Debug, Default)]
pub struct LaunchOptions {
    /// Close the window automatically after N seconds (used by tooling).
    pub smoke_seconds: Option<f64>,
    /// Capture one frame to this path, then close (used by tooling).
    pub screenshot: Option<PathBuf>,
    /// Delay before capturing the screenshot (default 900 ms).
    pub screenshot_delay_ms: Option<u64>,
    /// Paths to open at startup (folder, image, archive, PDF, or several files).
    pub paths: Vec<PathBuf>,
    /// Initial zoom in percent of source pixels (used by tooling/tests).
    pub zoom_percent: Option<f32>,
    /// Reload the opened page this many times (texture leak stress test).
    pub stress_reopen: Option<u32>,
    /// Write first-frame timing to this path.
    pub startup_log: Option<PathBuf>,
    /// 1-based page to show after opening (folder sources).
    pub page: Option<usize>,
    /// Advance N pages automatically (navigation stress test).
    pub stress_nav: Option<u32>,
    /// Open/close the startup source N times (stability test).
    pub stress_open: Option<u32>,
    /// Walk N sibling folders with the `]` path (network navigation test).
    pub stress_folder: Option<u32>,
    /// Run mixed UI actions for N minutes (long-run soak test).
    pub soak_minutes: Option<f64>,
    /// Close the current source after N seconds and stay on the home screen.
    pub home_after: Option<f64>,
    /// Switch to the next sibling folder after N seconds (folder-nav checks).
    pub next_folder_after: Option<f64>,
    /// Release page/thumbnail caches after N seconds without closing the source.
    pub trim_after: Option<f64>,
    /// Start in continuous (webtoon) mode.
    pub continuous: bool,
    /// Start with a two-page spread.
    pub spread: bool,
    /// Right-to-left reading direction.
    pub rtl: bool,
    /// Show the thumbnail panel at startup.
    pub thumbnails: bool,
    /// Disable the transparency checkerboard.
    pub solid_background: bool,
    /// 1-based monitor index (1 = primary, 2 = first secondary).
    pub monitor: Option<usize>,
    /// Initial window size in physical pixels (tooling, e.g. `3840x2160`).
    pub window_size: Option<(f32, f32)>,
    /// Append a one-line latency/cache summary to this CSV on exit.
    pub latency_report: Option<PathBuf>,
    /// Advance the continuous view N scroll steps (performance test).
    pub stress_scroll: Option<u32>,
    /// Write per-30-step soak cache/texture stats to this CSV (diagnostics).
    pub soak_stats: Option<PathBuf>,
    /// Write frame-time statistics after a stress-scroll run.
    pub perf_log: Option<PathBuf>,
    /// Alternate settings.json path (tools/tests avoid touching the real one).
    pub settings_path: Option<PathBuf>,
    /// Open the settings dialog on the first frame (screenshot tooling).
    pub show_settings: bool,
    /// Settings tab to select (`view`, `comic`, `hdr`, `misc`).
    pub settings_tab: Option<String>,
    /// Open the shortcut reference on the first frame.
    pub show_shortcuts: bool,
    /// Open the bookmark list on the first frame.
    pub show_bookmarks: bool,
    /// Open the page jump prompt on the first frame.
    pub show_jump: bool,
    /// Start in borderless fullscreen.
    pub fullscreen: bool,
    /// Start the slideshow.
    pub slideshow: bool,
    /// Force the welcome / home screen even when paths were passed.
    pub home: bool,
    /// Run the settings read/write round-trip check and exit.
    pub settings_test: Option<PathBuf>,
    /// Open the HDR/RAW tone-mapping panel on the first frame.
    pub show_hdr: bool,
    /// `--hdr auto|on|off` override (defaults to `settings.hdr_output`).
    pub hdr: Option<String>,
    /// Resolved HDR output mode for this launch (`auto`, `on`, or `off`).
    pub hdr_mode: String,
    /// True when the launch mode comes from a CLI flag, environment variable or
    /// screenshot run, so the settings dialog cannot change it at runtime.
    pub hdr_pinned: bool,
    /// Tone-mapping overrides used by automated screenshots.
    pub hdr_operator: Option<String>,
    pub hdr_exposure: Option<f64>,
    pub hdr_gamma: Option<f64>,
    pub hdr_saturation: Option<f64>,
    pub hdr_contrast: Option<f64>,
    pub hdr_auto: Option<bool>,
    /// Change the HDR panel after N ms (automated debounce/retone check).
    pub hdr_cycle_ms: Option<u64>,
    /// Write format/EXIF/HDR details of the first shown page to this path.
    pub info_log: Option<PathBuf>,
    /// Register the per-user Explorer context menu and exit.
    pub register_shell: bool,
    /// Refresh an already-installed Explorer menu and exit.
    pub refresh_shell: bool,
    /// Remove the per-user Explorer context menu and exit.
    pub unregister_shell: bool,
    /// Publish ComicFlow in Windows Default Apps and exit.
    pub register_defaults: bool,
    /// Remove the Windows Default Apps registration and exit.
    pub unregister_defaults: bool,
    /// Register and open the Windows Default Apps chooser, then exit.
    pub default_apps: bool,
    /// UI zoom factor override in percent (high-DPI layout tooling).
    pub ui_scale: Option<f32>,
}

/// Parse a finite `f32` in a bounded range. `f32::clamp` alone would let
/// `NaN` through, and `Infinity` through the upper bound check.
fn parse_finite_f32(value: Option<String>, min: f32, max: f32) -> Option<f32> {
    value
        .and_then(|value| value.parse::<f32>().ok())
        .filter(|value| value.is_finite())
        .map(|value| value.clamp(min, max))
}

/// Parse a finite `f64` duration and clamp it to a sane range.
///
/// `Duration::from_secs_f64` panics on `NaN`, `inf`, negative values and values
/// whose nanosecond part overflows. Keeping the parse bounded here means a
/// typo such as `--soak-minutes NaN` or `--home-after 1e308` can never abort
/// the process (release builds use `panic = "abort"`).
fn parse_finite_f64(value: Option<String>, min: f64, max: f64) -> Option<f64> {
    value
        .and_then(|value| value.parse::<f64>().ok())
        .filter(|value| value.is_finite())
        .map(|value| value.clamp(min, max))
}

/// Explorer substitutes `%1` inside quotes. For a drive root the resulting
/// `"C:\"` token is parsed by the C runtime as `C:"` because `\"` escapes the
/// closing quote. Both `--` handling and this repair are needed for root paths.
fn normalize_cli_path(path: PathBuf) -> PathBuf {
    #[cfg(windows)]
    {
        let text = path.to_string_lossy();
        let stripped = text.trim_end_matches('"');
        if stripped.len() != text.len() {
            // Windows file names cannot contain `"`, so trailing quotes can
            // only be the unescaped closing quote left by `"...\"`.
            let mut repaired = stripped.to_owned();
            if repaired.len() == 2 && repaired.ends_with(':') {
                // `"C:\"` reaches the process as `C:"`; the drive root needs
                // the backslash back.
                repaired.push('\\');
            }
            if !repaired.is_empty() {
                return PathBuf::from(repaired);
            }
        }
    }
    path
}

fn next_arg_text(args: &mut impl Iterator<Item = std::ffi::OsString>) -> Option<String> {
    args.next()
        .map(|value| value.to_string_lossy().into_owned())
}

fn parse_args() -> LaunchOptions {
    let mut options = LaunchOptions::default();
    if let Some(monitor) = std::env::var("COMICFLOW_MONITOR")
        .ok()
        .and_then(|value| value.parse().ok())
    {
        options.monitor = Some(monitor);
    }
    // `std::env::args()` panics when an argument contains an unpaired UTF-16
    // surrogate, which NTFS permits in file names. Parse the OS strings and
    // only use lossy text for option names; paths keep their original bytes.
    let mut args = std::env::args_os().skip(1).peekable();

    while let Some(arg_os) = args.next() {
        let arg = arg_os.to_string_lossy().into_owned();
        match arg.as_str() {
            // Everything after `--` is a path, even if it starts with `-`.
            "--" => {
                for rest in args.by_ref() {
                    options.paths.push(normalize_cli_path(PathBuf::from(rest)));
                }
                break;
            }
            "--continuous" => options.continuous = true,
            "--spread" => options.spread = true,
            "--rtl" => options.rtl = true,
            "--thumbs" => options.thumbnails = true,
            "--solid" => options.solid_background = true,
            "--show-settings" => options.show_settings = true,
            "--settings-tab" => {
                options.settings_tab = next_arg_text(&mut args);
            }
            "--show-shortcuts" => options.show_shortcuts = true,
            "--show-bookmarks" => options.show_bookmarks = true,
            "--show-jump" => options.show_jump = true,
            "--show-hdr" => options.show_hdr = true,
            "--hdr" => options.hdr = next_arg_text(&mut args),
            "--hdr-operator" => {
                options.hdr_operator = next_arg_text(&mut args);
            }
            "--hdr-exposure" => {
                options.hdr_exposure =
                    next_arg_text(&mut args).and_then(|value| value.parse().ok());
            }
            "--hdr-gamma" => {
                options.hdr_gamma = next_arg_text(&mut args).and_then(|value| value.parse().ok());
            }
            "--hdr-saturation" => {
                options.hdr_saturation =
                    next_arg_text(&mut args).and_then(|value| value.parse().ok());
            }
            "--hdr-contrast" => {
                options.hdr_contrast =
                    next_arg_text(&mut args).and_then(|value| value.parse().ok());
            }
            "--hdr-auto" => options.hdr_auto = Some(true),
            "--hdr-no-auto" => options.hdr_auto = Some(false),
            #[cfg(feature = "dev-tools")]
            "--hdr-cycle" => {
                // This becomes `Instant + Duration`; keep an absurd value from
                // overflowing the clock in a diagnostic build.
                options.hdr_cycle_ms = next_arg_text(&mut args)
                    .and_then(|value| value.parse::<u64>().ok())
                    .map(|ms| ms.min(3_600_000));
            }
            #[cfg(feature = "dev-tools")]
            "--info-log" => {
                options.info_log = args.next().map(PathBuf::from);
            }
            #[cfg(not(feature = "dev-tools"))]
            "--hdr-cycle"
            | "--info-log"
            | "--settings-test"
            | "--latency-report"
            | "--stress-scroll"
            | "--perf-log"
            | "--screenshot"
            | "--screenshot-delay"
            | "--stress-reopen"
            | "--startup-log"
            | "--stress-nav"
            | "--stress-open"
            | "--stress-folder"
            | "--soak-minutes"
            | "--soak-stats"
            | "--home-after"
            | "--next-folder-after"
            | "--trim-after" => {
                // These flags create files, run stress loops or produce
                // diagnostic reports; shipping builds must not expose them.
                let _ = args.next();
                eprintln!("[args] {arg} requires a build with the dev-tools feature");
                std::process::exit(2);
            }
            "--register-shell" => options.register_shell = true,
            "--refresh-shell" => options.refresh_shell = true,
            "--unregister-shell" => options.unregister_shell = true,
            "--register-defaults" => options.register_defaults = true,
            "--unregister-defaults" => options.unregister_defaults = true,
            "--default-apps" => options.default_apps = true,
            "--ui-scale" => {
                options.ui_scale = parse_finite_f32(next_arg_text(&mut args), 50.0, 300.0);
            }
            "--fullscreen" => options.fullscreen = true,
            "--slideshow" => options.slideshow = true,
            "--home" => options.home = true,
            "--settings" => {
                options.settings_path = args.next().map(PathBuf::from);
            }
            #[cfg(feature = "dev-tools")]
            "--settings-test" => {
                options.settings_test = Some(
                    args.next()
                        .map(PathBuf::from)
                        .unwrap_or_else(Settings::default_path),
                );
            }
            "--monitor" => {
                options.monitor = next_arg_text(&mut args).and_then(|value| value.parse().ok());
            }
            "--window-size" => {
                options.window_size =
                    next_arg_text(&mut args).and_then(|value| parse_window_size(&value));
            }
            #[cfg(feature = "dev-tools")]
            "--latency-report" => {
                options.latency_report = args.next().map(PathBuf::from);
            }
            #[cfg(feature = "dev-tools")]
            "--stress-scroll" => {
                options.stress_scroll =
                    next_arg_text(&mut args).and_then(|value| value.parse().ok());
            }
            #[cfg(feature = "dev-tools")]
            "--perf-log" => {
                options.perf_log = args.next().map(PathBuf::from);
            }
            "--smoke" => {
                // Only consume the next token when it is really a duration.
                // A path like `--smoke comic.cbz` must not be swallowed and
                // silently turn into a 3-second smoke run. A numeric but
                // non-finite value (`inf`/`NaN`) is consumed as an invalid
                // duration instead of becoming a bogus path.
                let peeked = args
                    .peek()
                    .map(|value| value.to_string_lossy().into_owned());
                let seconds = peeked
                    .as_ref()
                    .and_then(|value| parse_finite_f64(Some(value.clone()), 0.01, 86_400.0));
                if let Some(seconds) = seconds {
                    let _ = args.next();
                    options.smoke_seconds = Some(seconds);
                } else {
                    if peeked
                        .as_ref()
                        .is_some_and(|value| value.parse::<f64>().is_ok())
                    {
                        let _ = args.next();
                    } else if args
                        .peek()
                        .is_some_and(|value| !value.to_string_lossy().starts_with('-'))
                    {
                        let value = args.next().expect("peeked argument");
                        options.paths.push(normalize_cli_path(PathBuf::from(value)));
                    }
                    options.smoke_seconds = Some(3.0);
                }
            }
            #[cfg(feature = "dev-tools")]
            "--screenshot" => {
                options.screenshot = args.next().map(PathBuf::from);
            }
            #[cfg(feature = "dev-tools")]
            "--screenshot-delay" => {
                options.screenshot_delay_ms =
                    next_arg_text(&mut args).and_then(|value| value.parse().ok());
            }
            "--open" => {
                if let Some(path) = args.next() {
                    options.paths.push(normalize_cli_path(PathBuf::from(path)));
                }
            }
            "--zoom" => {
                options.zoom_percent = parse_finite_f32(next_arg_text(&mut args), 1.0, 6400.0);
            }
            #[cfg(feature = "dev-tools")]
            "--stress-reopen" => {
                options.stress_reopen =
                    next_arg_text(&mut args).and_then(|value| value.parse::<u32>().ok());
            }
            #[cfg(feature = "dev-tools")]
            "--startup-log" => {
                options.startup_log = args.next().map(PathBuf::from);
            }
            "--page" => {
                options.page =
                    next_arg_text(&mut args).and_then(|value| value.parse::<usize>().ok());
            }
            #[cfg(feature = "dev-tools")]
            "--stress-nav" => {
                options.stress_nav =
                    next_arg_text(&mut args).and_then(|value| value.parse::<u32>().ok());
            }
            #[cfg(feature = "dev-tools")]
            "--stress-open" => {
                options.stress_open =
                    next_arg_text(&mut args).and_then(|value| value.parse::<u32>().ok());
            }
            #[cfg(feature = "dev-tools")]
            "--stress-folder" => {
                options.stress_folder =
                    next_arg_text(&mut args).and_then(|value| value.parse::<u32>().ok());
            }
            #[cfg(feature = "dev-tools")]
            "--soak-minutes" => {
                options.soak_minutes = parse_finite_f64(next_arg_text(&mut args), 0.01, 1440.0);
            }
            #[cfg(feature = "dev-tools")]
            "--soak-stats" => options.soak_stats = args.next().map(PathBuf::from),
            #[cfg(feature = "dev-tools")]
            "--home-after" => {
                options.home_after = parse_finite_f64(next_arg_text(&mut args), 0.01, 86_400.0);
            }
            #[cfg(feature = "dev-tools")]
            "--next-folder-after" => {
                options.next_folder_after =
                    parse_finite_f64(next_arg_text(&mut args), 0.01, 86_400.0);
            }
            #[cfg(feature = "dev-tools")]
            "--trim-after" => {
                options.trim_after = parse_finite_f64(next_arg_text(&mut args), 0.01, 86_400.0);
            }
            "--version" | "-V" => {
                println!("{} {}", comicflow_core::APP_NAME, comicflow_core::VERSION);
                std::process::exit(0);
            }
            "--help" | "-h" => {
                print_help();
                std::process::exit(0);
            }
            other if !other.starts_with('-') => {
                options
                    .paths
                    .push(normalize_cli_path(PathBuf::from(arg_os)));
            }
            other => {
                eprintln!("[args] ignoring unknown argument: {other}");
            }
        }
    }

    options
}

/// Parse `WIDTHxHEIGHT` in physical pixels for `--window-size`.
fn parse_window_size(value: &str) -> Option<(f32, f32)> {
    let (width, height) = value.split_once('x').or_else(|| value.split_once('X'))?;
    let width: f32 = width.trim().parse().ok()?;
    let height: f32 = height.trim().parse().ok()?;
    (width.is_finite()
        && height.is_finite()
        && (320.0..=16384.0).contains(&width)
        && (240.0..=16384.0).contains(&height))
    .then_some((width, height))
}

fn normalize_hdr_mode(value: &str) -> &'static str {
    match value.trim().to_ascii_lowercase().as_str() {
        "on" | "1" | "true" | "force" | "hdr" => "on",
        "off" | "0" | "false" | "sdr" => "off",
        _ => "auto",
    }
}

/// Resolve the HDR output mode for this launch. CLI overrides the environment,
/// which overrides the persisted setting. Screenshot runs stay on the SDR path
/// because egui's capture helper reads 8-bit surfaces.
fn resolve_hdr_mode(options: &LaunchOptions, settings: &Settings) -> &'static str {
    if options.screenshot.is_some() {
        return "off";
    }
    if let Some(value) = &options.hdr {
        return normalize_hdr_mode(value);
    }
    if let Ok(value) = std::env::var("COMICFLOW_HDR") {
        return normalize_hdr_mode(&value);
    }
    normalize_hdr_mode(&settings.hdr_output)
}

/// Print the command-line reference. Diagnostic/automation flags only appear
/// in `dev-tools` builds, matching what the parser actually accepts.
fn print_help() {
    println!("{} {}\n", comicflow_core::APP_NAME, comicflow_core::VERSION);
    let base = r#"USAGE:
    comicflow [OPTIONS] [PATH...]

OPTIONS:
    --open <PATH>          Open a folder, image, archive, PDF (repeatable)
    --zoom <PERCENT>       Initial zoom in percent of source pixels
    --continuous           Start in continuous webtoon mode
    --spread               Start with two-page spreads
    --rtl                  Right-to-left reading direction
    --thumbs               Show the thumbnail panel
    --solid                Disable the transparency checkerboard
    --monitor <N>          1-based monitor (1 = primary, 2 = secondary)
    --window-size <WxH>    Initial window size in physical pixels (e.g. 3840x2160)
    --settings <PATH>      Use an alternate settings.json
    --home                 Force the welcome screen
    --show-settings        Open the settings dialog
    --settings-tab <NAME>  view | comic | hdr | misc
    --show-shortcuts       Open the shortcut reference
    --show-bookmarks       Open the bookmark list
    --show-jump            Open the page jump prompt
    --show-hdr             Open the HDR/RAW tone-mapping panel
    --hdr <MODE>           auto | on | off (pins this launch; overrides saved setting)
    --hdr-operator <NAME>  aces | hable | reinhard | linear
    --hdr-exposure <EV>    Manual exposure override
    --hdr-gamma <G>        Manual gamma override
    --hdr-saturation <S>   Manual saturation override
    --hdr-contrast <C>     Manual contrast override
    --hdr-auto             Enable auto exposure
    --hdr-no-auto          Disable auto exposure
    --ui-scale <PERCENT>   Override UI zoom (150/200% layout checks)
    --register-shell       Register the Explorer context menu and exit
    --refresh-shell        Refresh an installed Explorer menu and exit
    --unregister-shell     Remove the Explorer context menu and exit
    --register-defaults    Publish ComicFlow in Windows Default Apps and exit
    --unregister-defaults  Remove the Default Apps registration and exit
    --default-apps         Register and open the Windows Default Apps chooser
    --fullscreen           Start in borderless fullscreen
    --slideshow            Start the slideshow
    --page <N>             1-based page to show after opening
    --smoke <SECONDS>      Start the window and close it automatically
    -V, --version          Print the version
    -h, --help             Print this help"#;
    println!("{base}");
    #[cfg(feature = "dev-tools")]
    {
        let dev = r#"    --settings-test <PATH>   Check settings read/write and exit
    --screenshot <PATH>      Save one frame as PNG, then close
    --screenshot-delay <MS>  Wait before capturing (default 900)
    --startup-log <PATH>     Write first-frame timing
    --info-log <PATH>        Write format/EXIF/HDR details of the first page
    --perf-log <PATH>        Write frame-time stats after a stress run
    --latency-report <PATH>  Append a session latency/cache CSV row on exit
    --soak-stats <PATH>      Write soak texture/cache stats CSV
    --hdr-cycle <MS>         Change the HDR panel after MS
    --stress-scroll <N>      Advance N scroll steps in continuous mode
    --stress-reopen <N>      Reload the page N times, then stay open
    --stress-nav <N>         Advance N pages automatically
    --stress-open <N>        Open/close the startup source N times
    --stress-folder <N>      Walk N sibling folders with the `]` path
    --home-after <SEC>       Close the source after SEC seconds
    --next-folder-after <SEC> Switch to the next folder after SEC seconds
    --trim-after <SEC>       Release page/thumbnail caches after SEC seconds
    --soak-minutes <MIN>     Run mixed UI actions for a long-run soak test"#;
        println!("\nDEV TOOLS:\n{dev}");
    }
}

fn main() -> eframe::Result {
    let process_started = Instant::now();
    // Must run before any optional DLL (pdfium, WIC codecs) can be loaded.
    win32::harden_dll_search_order();
    crash::install();

    let _ = tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .with_target(false)
        .try_init();

    let mut options = parse_args();
    win32::enable_high_dpi();
    win32::set_app_user_model_id();

    if options.register_shell {
        match win32::install_shell_menu() {
            Ok(count) => println!("shell-test: OK registered={count}"),
            Err(error) => {
                println!("shell-test: FAIL {error}");
                std::process::exit(1);
            }
        }
        std::process::exit(0);
    }
    if options.unregister_shell {
        match win32::uninstall_shell_menu() {
            Ok(count) => println!("shell-test: OK unregistered={count}"),
            Err(error) => {
                println!("shell-test: FAIL {error}");
                std::process::exit(1);
            }
        }
        std::process::exit(0);
    }
    if options.refresh_shell {
        match win32::refresh_shell_menu_if_needed() {
            Some(Ok(count)) => println!("shell-test: OK refreshed={count}"),
            Some(Err(error)) => {
                println!("shell-test: FAIL {error}");
                std::process::exit(1);
            }
            None => println!("shell-test: OK current"),
        }
        std::process::exit(0);
    }
    if options.register_defaults {
        match win32::register_default_program() {
            Ok(count) => println!("defaults-test: OK registered={count}"),
            Err(error) => {
                println!("defaults-test: FAIL {error}");
                std::process::exit(1);
            }
        }
        std::process::exit(0);
    }
    if options.unregister_defaults {
        match win32::unregister_default_program() {
            Ok(count) => println!("defaults-test: OK unregistered={count}"),
            Err(error) => {
                println!("defaults-test: FAIL {error}");
                std::process::exit(1);
            }
        }
        std::process::exit(0);
    }
    if options.default_apps {
        match win32::register_default_program() {
            Ok(_) => match win32::open_default_apps_ui() {
                Ok(()) => println!("defaults-test: OK opened"),
                Err(error) => {
                    println!("defaults-test: FAIL {error}");
                    std::process::exit(1);
                }
            },
            Err(error) => {
                println!("defaults-test: FAIL {error}");
                std::process::exit(1);
            }
        }
        std::process::exit(0);
    }
    if let Some(result) = win32::refresh_shell_menu_if_needed() {
        match result {
            Ok(count) => tracing::info!(count, "Explorer menu refreshed"),
            Err(error) => tracing::warn!(%error, "Explorer menu refresh failed"),
        }
    }
    if let Some(result) = win32::refresh_default_program_if_needed() {
        match result {
            Ok(count) => tracing::info!(count, "Default app registration refreshed"),
            Err(error) => tracing::warn!(%error, "Default app registration refresh failed"),
        }
    }
    #[cfg(feature = "dev-tools")]
    if let Some(path) = &options.settings_test {
        let ok = run_settings_test(path);
        std::process::exit(if ok { 0 } else { 1 });
    }

    // Do not reconnect `HKCU\Network` shares automatically. An elevated start
    // would send NTLM to whatever remote path is stored there, and an offline
    // NAS blocks startup for tens of seconds. The settings dialog exposes an
    // explicit "restore now" action instead.

    let startup_settings = Settings::load_from(
        options
            .settings_path
            .clone()
            .unwrap_or_else(Settings::default_path),
    );
    options.hdr_mode = resolve_hdr_mode(&options, &startup_settings).to_owned();
    options.hdr_pinned = options.screenshot.is_some()
        || options.hdr.is_some()
        || std::env::var_os("COMICFLOW_HDR").is_some();

    // DX12 is ~35% lighter than Vulkan on Windows (private working set).
    // `WGPU_BACKEND` still overrides this for diagnostics. On an RDP session,
    // however, the DX12 swapchain in this environment grows the process working
    // set every presented frame; let wgpu pick its default backend there.
    let mut wgpu_options = eframe::egui_wgpu::WgpuConfiguration::default();
    let remote_session =
        std::env::var("SESSIONNAME").is_ok_and(|name| name.to_ascii_uppercase().starts_with("RDP"));
    if !remote_session
        && std::env::var_os("WGPU_BACKEND").is_none()
        && let eframe::egui_wgpu::WgpuSetup::CreateNew(setup) = &mut wgpu_options.wgpu_setup
    {
        setup.instance_descriptor.backends = eframe::wgpu::Backends::DX12;
    }
    // Ask for a linear scRGB surface (Rgba16Float) unless the user disabled
    // HDR output. In auto mode the app still tone-maps unless the display
    // reports live headroom; `--hdr on` forces native HDR. The patched
    // egui-wgpu falls back to SDR when the backend cannot present it. The app
    // re-applies this request when the output mode changes at runtime.
    if let Some((format, color_space)) = app::hdr_surface_request(&options.hdr_mode) {
        wgpu_options.surface.format = Some(format);
        wgpu_options.surface.color_space = color_space;
    }

    let mut viewport = eframe::egui::ViewportBuilder::default()
        .with_title("ComicFlow")
        .with_inner_size([1100.0, 720.0])
        .with_min_inner_size([760.0, 520.0]);
    if let Ok(icon) = eframe::icon_data::from_png_bytes(include_bytes!("../assets/icon.png")) {
        viewport = viewport.with_icon(icon);
    }
    if let Some(index) = options.monitor {
        let count = monitor::monitor_count();
        if index > count {
            tracing::warn!(index, count, "requested monitor is not available");
        }
        if let Some(position) = monitor::position_for_monitor(index) {
            viewport = viewport.with_position([position.0, position.1]);
        }
        // The native window exists at its default (primary-monitor) position
        // for a few milliseconds before the requested position is applied.
        // Start hidden and show it from the first app frame so moving to a
        // secondary monitor never flashes on the primary one.
        viewport = viewport.with_visible(false);
    }
    if let Some((width, height)) = options.window_size {
        // `--window-size` is physical pixels; egui sizes are logical points.
        let scale = options
            .monitor
            .and_then(monitor::scale_for_monitor)
            .or_else(|| monitor::scale_for_monitor(1))
            .unwrap_or(1.0);
        viewport = viewport.with_inner_size([width / scale, height / scale]);
    }

    let native_options = eframe::NativeOptions {
        renderer: eframe::Renderer::Wgpu,
        wgpu_options,
        viewport,
        persist_window: false,
        ..Default::default()
    };

    eframe::run_native(
        "ComicFlow",
        native_options,
        Box::new(move |cc| {
            Ok(Box::new(app::ComicFlowApp::new(
                cc,
                options,
                process_started,
            )))
        }),
    )
}

/// Restore the target of `--settings-test` on every return path, using bytes
/// rather than UTF-8 text so a binary file is never deleted or corrupted.
#[cfg(feature = "dev-tools")]
struct SettingsFileGuard {
    path: PathBuf,
    original: Option<Vec<u8>>,
    restored: bool,
}

#[cfg(feature = "dev-tools")]
impl SettingsFileGuard {
    fn restore(&mut self) -> std::io::Result<()> {
        if self.restored {
            return Ok(());
        }
        self.restored = true;
        match &self.original {
            Some(bytes) => std::fs::write(&self.path, bytes),
            None => match std::fs::remove_file(&self.path) {
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
                result => result,
            },
        }
    }
}

#[cfg(feature = "dev-tools")]
impl Drop for SettingsFileGuard {
    fn drop(&mut self) {
        if let Err(error) = self.restore() {
            eprintln!(
                "settings-test: FAIL restore {} ({error})",
                self.path.display()
            );
        }
    }
}

/// Verify the shared settings v4 contract: unknown keys survive a rewrite,
/// values round-trip, and the original file is left untouched.
#[cfg(feature = "dev-tools")]
fn run_settings_test(path: &Path) -> bool {
    use std::fs;

    println!("settings-test path={}", path.display());
    // Distinguish "file does not exist" from "could not read it": the latter
    // must not be treated as missing, because the guard would then delete it.
    let original = match fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_file() => {
            if meta.len() > 16 * 1024 * 1024 {
                println!("settings-test: FAIL target is too large to back up safely");
                return false;
            }
            match fs::read(path) {
                Ok(bytes) => Some(bytes),
                Err(error) => {
                    println!("settings-test: FAIL read original ({error})");
                    return false;
                }
            }
        }
        Ok(_) => {
            println!("settings-test: FAIL target is not a regular file");
            return false;
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => {
            println!("settings-test: FAIL inspect target ({error})");
            return false;
        }
    };
    let mut _restore = SettingsFileGuard {
        path: path.to_path_buf(),
        original,
        restored: false,
    };

    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    // Start from a v3 document that contains a key this build does not know.
    let probe = r##"{"version":3,"accent":"green","cache_mb":256,"__m5_probe":true,"recent":[]}"##;
    if let Err(error) = fs::write(path, probe) {
        println!("settings-test: FAIL write probe ({error})");
        return false;
    }

    let mut settings = Settings::load_from(path);
    settings.accent = "violet".to_owned();
    settings.spread = true;
    settings.direction = "rtl".to_owned();
    settings.slideshow_sec = 7;
    settings.hdr_operator = "hable".to_owned();
    settings.hdr_exposure = 1.5;
    settings.hdr_gamma = 1.2;
    settings.hdr_saturation = 1.3;
    settings.hdr_contrast = 0.9;
    settings.hdr_auto_exposure = false;
    settings.add_recent(r"C:\comicflow\m5_probe.cbz", "zip", 2, 9);
    settings.set_last_page(r"C:\comicflow\m5_probe.cbz", 2);
    settings.toggle_bookmark(r"C:\comicflow\m5_probe.cbz", 4);

    if let Err(error) = settings.save_to(path) {
        println!("settings-test: FAIL save ({error})");
        return false;
    }
    let text = fs::read_to_string(path).unwrap_or_default();
    if !text.contains("__m5_probe") {
        println!("settings-test: FAIL unknown key was dropped");
        return false;
    }

    let reloaded = Settings::load_from(path);
    let ok = reloaded.version == 4
        && reloaded.cache_mb == 256
        && reloaded.accent == "violet"
        && reloaded.spread
        && reloaded.direction == "rtl"
        && reloaded.slideshow_sec == 7
        && reloaded.hdr_operator == "hable"
        && (reloaded.hdr_exposure - 1.5).abs() < 1e-9
        && (reloaded.hdr_gamma - 1.2).abs() < 1e-9
        && (reloaded.hdr_saturation - 1.3).abs() < 1e-9
        && (reloaded.hdr_contrast - 0.9).abs() < 1e-9
        && !reloaded.hdr_auto_exposure
        && reloaded.recent.len() == 1
        && reloaded.get_last_page(r"C:\comicflow\m5_probe.cbz") == Some(2)
        && reloaded.bookmarks_for(r"C:\comicflow\m5_probe.cbz") == vec![4];
    if !ok {
        println!(
            "settings-test: FAIL reload (accent={} spread={} direction={} slideshow={} hdr={}/{:.1}/{:.1} recent={} last={:?} bookmarks={:?})",
            reloaded.accent,
            reloaded.spread,
            reloaded.direction,
            reloaded.slideshow_sec,
            reloaded.hdr_operator,
            reloaded.hdr_exposure,
            reloaded.hdr_gamma,
            reloaded.recent.len(),
            reloaded.get_last_page(r"C:\comicflow\m5_probe.cbz"),
            reloaded.bookmarks_for(r"C:\comicflow\m5_probe.cbz"),
        );
        return false;
    }

    if let Err(error) = _restore.restore() {
        println!(
            "settings-test: FAIL restore {} ({error})",
            _restore.path.display()
        );
        return false;
    }

    println!("settings-test: OK version=4 unknown=kept recent=1 bookmark=1 hdr=hable/1.5/1.2");
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(windows)]
    #[test]
    fn normalize_cli_path_repairs_trailing_quotes() {
        assert_eq!(
            normalize_cli_path(PathBuf::from("C:\\Comics\\Vol 1\"")),
            PathBuf::from(r"C:\Comics\Vol 1")
        );
        assert_eq!(
            normalize_cli_path(PathBuf::from("C:\"")),
            PathBuf::from(r"C:\")
        );
        assert_eq!(
            normalize_cli_path(PathBuf::from(r"D:\Comics\Vol 1")),
            PathBuf::from(r"D:\Comics\Vol 1")
        );
    }

    #[test]
    fn duration_parsing_never_panics_or_wraps() {
        assert_eq!(
            parse_finite_f64(Some("NaN".to_owned()), 0.01, 86_400.0),
            None
        );
        assert_eq!(
            parse_finite_f64(Some("inf".to_owned()), 0.01, 86_400.0),
            None
        );
        assert_eq!(
            parse_finite_f64(Some("1e308".to_owned()), 0.01, 86_400.0),
            Some(86_400.0)
        );
        assert_eq!(
            parse_finite_f64(Some("-5".to_owned()), 0.01, 86_400.0),
            Some(0.01)
        );
        assert_eq!(
            parse_finite_f64(Some("0.5".to_owned()), 0.01, 86_400.0),
            Some(0.5)
        );
    }
}
