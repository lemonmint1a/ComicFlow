//! M4 application: spread/continuous reading, tiles, thumbnails and animation.

use std::collections::{HashMap, HashSet};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::time::{Duration, Instant};

use comicflow_core::decode::tonemap::{self, ToneMapInfo, ToneMapSettings};
use comicflow_core::decode::{self, Animation, DecodeStats, ImageData, ImageInfo, Size};
use comicflow_core::formats;
use comicflow_core::settings::Settings;
use comicflow_core::source::{self, SortMode, Source};
use eframe::egui;
use eframe::wgpu;

use raw_window_handle::{HasWindowHandle, RawWindowHandle};

use crate::LaunchOptions;
use crate::icons::Icons;
use crate::loader::{
    DecodedPage, LoadKind, LoadPriority, Loaded, Loader, PageCache, ThumbnailCache,
};
use crate::theme;
use crate::thumb_cache::THUMB_MAX_SIDE;
use crate::ui as chrome;
use crate::ui::{BookmarkAction, SettingsAction, WelcomeAction};
use crate::win32;

/// Pixel budget for the initial and prefetched page decode.
const FIT_MAX_PIXELS: u64 = 4_000_000;
/// Upper bound for interactive re-decodes while zoomed in.
const INTERACTIVE_MAX_PIXELS: u64 = 16_000_000;
/// Continuous mode may need a tall page; individual textures are split.
const CONTINUOUS_MAX_PIXELS: u64 = 24_000_000;
const CONTINUOUS_MAX_SIDE: u32 = 65_535;
/// Tile height for very tall webtoon pages.
const TILE_HEIGHT: u32 = 2048;
/// Thumbnail decode budget (enough for a 300 px panel row).
const THUMB_MAX_PIXELS: u64 = 120_000;
const THUMB_CACHE_ENTRIES: usize = 48;
const MAX_THUMB_INFLIGHT: usize = 4;
/// Wait this long after the last zoom change before re-decoding.
const REDECODE_DELAY: Duration = Duration::from_millis(300);
/// Do not shout "불러오는 중" during a normal, sub-200 ms page turn. The
/// previous page stays on screen and the new page simply appears; only a slow
/// decode escalates to the dimmed placeholder + label.
const LOADING_DIM_DELAY: Duration = Duration::from_millis(600);
const LOADING_DIM_DELAY_SAME_SOURCE: Duration = Duration::from_millis(450);
const LOADING_HINT_DELAY: Duration = Duration::from_millis(150);
const WHEEL_STEP: f32 = 40.0;
const CONTINUOUS_MARGIN: f32 = 32.0;
const SETTINGS_SAVE_DELAY: Duration = Duration::from_millis(700);
const OVERLAY_HIDE_DELAY: Duration = Duration::from_millis(2200);
/// One-time warning when the process was started elevated. The app never needs
/// administrator rights, and UAC hides Explorer's mapped drive letters from an
/// elevated logon session.
const ELEVATION_WARNING: &str = r"관리자 권한으로 실행 중입니다. 매핑된 네트워크 드라이브가 보이지 않으면 일반 권한으로 다시 실행하거나 UNC 경로(\\server\share\...)를 사용하세요.";
const ELEVATION_WARNING_DURATION: Duration = Duration::from_secs(8);
/// Matches egui's double-click window; a centre-click action waits this long.
const CENTER_CLICK_DELAY: Duration = Duration::from_millis(300);
/// While a folder's first page is still decoding, further `[`/`]` presses are
/// queued instead of cancelling it. Each folder should get a visible first
/// image; the dwell keeps a rapid queue from flashing past previews.
const FOLDER_NAV_DWELL: Duration = Duration::from_millis(140);
/// Do not let one slow page block queued folder navigation forever.
const FOLDER_NAV_WAIT: Duration = Duration::from_millis(1200);
const FOLDER_QUEUE_MAX: usize = 8;
/// A bracket hold longer than this is treated as key auto-repeat. Releasing it
/// clears the queued walk immediately, including a repeated in-flight open.
const FOLDER_KEY_REPEAT_DELAY: Duration = Duration::from_millis(350);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ViewMode {
    Page,
    Continuous,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ReadingDirection {
    Ltr,
    Rtl,
}

impl ReadingDirection {
    fn from_setting(value: &str) -> Self {
        if value == "rtl" { Self::Rtl } else { Self::Ltr }
    }

    fn as_setting(self) -> &'static str {
        match self {
            Self::Ltr => "ltr",
            Self::Rtl => "rtl",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FitMode {
    Fit,
    Width,
    Height,
    Original,
}

impl FitMode {
    fn from_setting(value: &str) -> Self {
        match value {
            "width" => Self::Width,
            "height" => Self::Height,
            "original" => Self::Original,
            _ => Self::Fit,
        }
    }

    fn as_setting(self) -> &'static str {
        match self {
            Self::Fit => "fit",
            Self::Width => "width",
            Self::Height => "height",
            Self::Original => "original",
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Fit => "화면 맞춤",
            Self::Width => "폭 맞춤",
            Self::Height => "높이 맞춤",
            Self::Original => "원본 크기",
        }
    }

    fn shortcut(self) -> &'static str {
        match self {
            Self::Fit => "F / 0",
            Self::Width => "W",
            Self::Height => "H",
            Self::Original => "1",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ContextAction {
    Prev,
    Next,
    Fit(FitMode),
    Spread,
    Continuous,
    Direction,
    ToggleBookmark,
    Bookmarks,
    Thumbs,
    Info,
    Slideshow,
    Jump,
    Fullscreen,
    Settings,
    Shortcuts,
    Home,
    Interpolation(&'static str),
    Checker,
    Hdr,
}

struct PageTile {
    texture: TileTexture,
    x: u32,
    y: u32,
    width: u32,
    height: u32,
}

impl PageTile {
    fn texture_id(&self) -> egui::TextureId {
        match &self.texture {
            TileTexture::Managed(texture) => texture.id(),
            TileTexture::Native(texture) => texture.id,
        }
    }
}

enum TileTexture {
    /// Normal 8-bit egui texture (SDR pages and fallback tone mapping).
    Managed(egui::TextureHandle),
    /// Linear `Rgba16Float` scRGB texture used by native HDR pages.
    Native(NativeTexture),
}

/// Keeps a user-registered egui texture alive and unregisters it on drop.
struct NativeTexture {
    id: egui::TextureId,
    _texture: wgpu::Texture,
    renderer: Arc<egui::epaint::mutex::RwLock<eframe::egui_wgpu::Renderer>>,
}

impl Drop for NativeTexture {
    fn drop(&mut self) {
        self.renderer.write().free_texture(&self.id);
    }
}

struct PageImage {
    index: usize,
    source_size: Size,
    tex_size: Size,
    tiles: Vec<PageTile>,
    stats: DecodeStats,
    format: String,
    bits: u8,
    tonemap: ToneMapInfo,
    is_float: bool,
    is_raw: bool,
    is_preview: bool,
    is_hdr: bool,
    full_size: Size,
    info: ImageInfo,
}

/// Native HDR presentation state. Present only when the swapchain is an HDR
/// color space *and* the display currently has headroom above SDR white.
struct HdrOutput {
    render_state: eframe::egui_wgpu::RenderState,
    headroom: f32,
    /// scRGB multiplier that maps the app's SDR white to the display's SDR white.
    sdr_white_scale: f32,
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct HdrTarget {
    headroom: f32,
    sdr_white_scale: f32,
}

/// Surface request for a saved/CLI HDR output mode.
///
/// `off` uses the normal SDR swapchain; `auto` and `on` request the linear
/// scRGB color space. egui-wgpu falls back to SDR when the adapter/display does
/// not advertise it, so this request is safe on SDR-only systems.
pub(crate) fn hdr_surface_request(
    mode: &str,
) -> Option<(wgpu::TextureFormat, wgpu::SurfaceColorSpace)> {
    (mode != "off").then_some((
        wgpu::TextureFormat::Rgba16Float,
        wgpu::SurfaceColorSpace::ExtendedSrgbLinear,
    ))
}

/// Decide whether a surface/display can show native HDR in the given mode.
/// Re-run whenever the monitor or Windows HDR state may have changed.
fn hdr_output_for(state: &eframe::egui_wgpu::RenderState, mode: &str) -> Option<HdrOutput> {
    let forced = std::env::var("COMICFLOW_HDR_FORCE_HEADROOM")
        .ok()
        .and_then(|value| value.parse::<f32>().ok())
        .filter(|value| value.is_finite())
        .map(|value| value.clamp(1.0, 100.0));
    let target = hdr_output_headroom(
        &state.display_hdr_info(),
        state.surface_color_space(),
        mode,
        forced,
    )?;
    let sdr_white_scale = std::env::var("COMICFLOW_HDR_FORCE_WHITE_SCALE")
        .ok()
        .and_then(|value| value.parse::<f32>().ok())
        .filter(|value| value.is_finite())
        .map(|value| value.clamp(0.5, 20.0))
        .unwrap_or(target.sdr_white_scale);
    Some(HdrOutput {
        render_state: state.clone(),
        headroom: target.headroom,
        sdr_white_scale,
    })
}

fn hdr_output_headroom(
    info: &wgpu::DisplayHdrInfo,
    color_space: wgpu::SurfaceColorSpace,
    mode: &str,
    forced: Option<f32>,
) -> Option<HdrTarget> {
    if mode == "off" || !color_space.is_hdr() {
        return None;
    }
    let detected = info.tone_map_headroom().unwrap_or_else(|| {
        // Some Windows setups omit SDR-white nits. Only assume headroom when
        // the OS explicitly says this is an HDR output.
        if info.coarse.and_then(|coarse| coarse.high_dynamic_range) == Some(true) {
            info.luminance
                .and_then(|luminance| luminance.max_nits)
                .map(|nits| (nits / 203.0).max(1.0))
                .unwrap_or(2.0)
        } else {
            1.0
        }
    });
    let headroom = forced.unwrap_or(detected);
    let headroom = if headroom.is_finite() {
        headroom.max(1.0)
    } else {
        1.0
    };
    let enabled = match mode {
        "on" => true,
        _ => headroom > 1.01,
    };
    // scRGB defines 1.0 as 80 nits, while Windows SDR white is usually around
    // 203 nits. Scale SDR content so the UI/pages do not look dim on an HDR
    // display. When the display is actually SDR, keep the historical scale.
    let sdr_white_nits = info
        .luminance
        .and_then(|luminance| luminance.sdr_white_nits)
        .or_else(|| {
            info.luminance
                .and_then(|luminance| luminance.max_nits)
                .map(|nits| nits / detected.max(1.0))
        })
        .unwrap_or(203.0);
    let sdr_white_scale = if detected.is_finite() && detected > 1.01 {
        let scale = sdr_white_nits / 80.0;
        if scale.is_finite() {
            scale.clamp(0.5, 20.0)
        } else {
            1.0
        }
    } else {
        1.0
    };
    // Forced "on" on an SDR/OS-HDR-off output still needs a sensible highlight
    // range; Windows clips whatever exceeds SDR white until HDR is enabled.
    enabled.then_some(HdrTarget {
        headroom: if headroom > 1.01 { headroom } else { 2.0 },
        sdr_white_scale,
    })
}

struct AnimationPlayback {
    index: usize,
    animation: Animation,
    frame_index: usize,
    loops_done: u32,
    /// A finite loop count was reached; keep the last frame on screen.
    finished: bool,
    next_at: Instant,
    texture: egui::TextureHandle,
}

struct Toast {
    message: String,
    until: Instant,
}

/// Horizontal band a click lands in. The outer bands turn pages (when click
/// navigation is on) and the middle band toggles the fullscreen toolbars.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ClickZone {
    Prev,
    Next,
    Center,
}

/// Classify a click x-position against the configurable edge-zone percentage.
fn click_zone(pointer_x: f32, rect: egui::Rect, zone_pct: i64) -> ClickZone {
    let zone = (zone_pct as f32 / 100.0).clamp(0.05, 0.49);
    if pointer_x < rect.left() + rect.width() * zone {
        ClickZone::Prev
    } else if pointer_x > rect.right() - rect.width() * zone {
        ClickZone::Next
    } else {
        ClickZone::Center
    }
}

impl ClickZone {
    /// Mirror the outer bands for right-to-left reading: the left edge advances
    /// and the right edge goes back, matching the reversed spread and page
    /// progress direction. The centre toggle is unchanged.
    fn for_direction(self, direction: ReadingDirection) -> Self {
        match (direction, self) {
            (ReadingDirection::Rtl, ClickZone::Prev) => ClickZone::Next,
            (ReadingDirection::Rtl, ClickZone::Next) => ClickZone::Prev,
            _ => self,
        }
    }
}

/// Result of a background source open.
type OpenJob = Result<(Box<dyn Source>, usize), String>;

/// A source open running on a worker thread. Folder enumeration and sibling
/// resolution can take hundreds of milliseconds on SMB; keeping them off the UI
/// thread means the current page stays visible and the window stays responsive.
struct PendingOpen {
    serial: u64,
    rx: Receiver<OpenJob>,
    explicit_page: Option<usize>,
    /// Apply the saved folder page. Explicitly opened image files disable this
    /// so the clicked page cannot be replaced by the folder's resume point.
    resume: bool,
    label: String,
    started: Instant,
}

/// Shared state for the native settings window. Deferred viewports require a
/// `'static + Send + Sync` callback, so the dialog and its results live behind
/// mutexes instead of borrowing the app.
#[derive(Clone)]
struct SettingsWindow {
    id: egui::ViewportId,
    dialog: Arc<Mutex<chrome::SettingsDialog>>,
    open: Arc<AtomicBool>,
    actions: Arc<Mutex<Vec<SettingsAction>>>,
    position: Option<[f32; 2]>,
    focus_sent: Arc<AtomicBool>,
    /// Set once the viewport asked to close; guards a single `Close` command.
    closing: Arc<AtomicBool>,
}

impl SettingsWindow {
    fn new(dialog: chrome::SettingsDialog, position: Option<[f32; 2]>) -> Self {
        Self {
            id: egui::ViewportId::from_hash_of("comicflow-settings"),
            dialog: Arc::new(Mutex::new(dialog)),
            open: Arc::new(AtomicBool::new(true)),
            actions: Arc::new(Mutex::new(Vec::new())),
            position,
            focus_sent: Arc::new(AtomicBool::new(false)),
            closing: Arc::new(AtomicBool::new(false)),
        }
    }
}

/// Shared state for the native shortcut reference window.
#[derive(Clone)]
struct ShortcutsWindow {
    id: egui::ViewportId,
    open: Arc<AtomicBool>,
    position: Option<[f32; 2]>,
    focus_sent: Arc<AtomicBool>,
    closing: Arc<AtomicBool>,
}

impl ShortcutsWindow {
    fn new(position: Option<[f32; 2]>) -> Self {
        Self {
            id: egui::ViewportId::from_hash_of("comicflow-shortcuts"),
            open: Arc::new(AtomicBool::new(true)),
            position,
            focus_sent: Arc::new(AtomicBool::new(false)),
            closing: Arc::new(AtomicBool::new(false)),
        }
    }
}

/// Place a child window near the main window instead of letting Windows pick
/// the primary monitor. Coordinates are logical points (egui viewport units).
fn child_window_position(ctx: &egui::Context) -> Option<[f32; 2]> {
    ctx.input(|input| {
        let outer = input.viewport().outer_rect?;
        Some([outer.left() + 72.0, outer.top() + 64.0])
    })
}

/// CLI view options for the first source opened at startup. They must be
/// applied after the asynchronous open completes instead of being overwritten
/// by the saved settings in `poll_pending_open`.
#[derive(Default, Clone, Copy)]
struct StartupOverrides {
    continuous: bool,
    spread: bool,
    rtl: bool,
    thumbnails: bool,
    solid: bool,
    slideshow: bool,
}

#[derive(Default)]
struct ContinuousState {
    /// Display aspect ratio (height / width) per page.
    slots: Vec<f32>,
    /// Natural source width once the page has been decoded, used to avoid
    /// upscaling narrow webtoon strips when `webtoon_upscale` is off.
    widths: Vec<Option<f32>>,
    pages: HashMap<usize, PageImage>,
    failed: HashSet<usize>,
    visible: Vec<usize>,
    content_width: f32,
    scroll_offset: f32,
    pending_scroll: Option<f32>,
    scroll_to_index: Option<usize>,
    entered: bool,
    loading: bool,
}

pub struct ComicFlowApp {
    smoke_deadline: Option<Instant>,
    started: Instant,
    font_path: Option<String>,
    renderer_info: String,
    icons: Icons,
    /// egui texture-manager limit (usually 2048), used for tile sizes.
    texture_limit: u32,

    source: Option<Arc<dyn Source>>,
    current: usize,
    page: Option<PageImage>,
    /// The retained previous page belongs to an older source while a new folder
    /// is loading; it may only be painted as a placeholder.
    page_stale: bool,
    secondary: Option<PageImage>,
    page_loading: bool,
    /// When the current loading state started. Painting is delayed briefly so a
    /// fast page turn does not flash a centered loading label.
    loading_since: Option<Instant>,
    /// The retained placeholder belongs to the same source (a page turn), so
    /// keeping it undimmed for a little longer is less misleading.
    placeholder_same_source: bool,
    /// Last fully decoded page metadata. The bottom bar keeps showing it while
    /// a preview or placeholder is up, so its text width (and the slider
    /// position) does not jump during a load.
    status_format: String,
    status_size: Size,
    status_zoom: f32,
    status_raw: bool,
    status_float: bool,
    status_valid: bool,
    /// Background source scan/open in flight.
    pending_open: Option<PendingOpen>,
    /// Serial for pending opens; an older worker result is ignored.
    open_serial: u64,
    /// Time spent scanning/opening a source (background thread work).
    open_samples: Vec<f32>,
    /// Page-turn latency: set when navigation targets a different page and
    /// recorded once the first page is displayed (cached or decoded).
    nav_started_at: Option<Instant>,
    nav_recorded: bool,
    nav_samples: Vec<f32>,
    /// Time to the first (cheap) preview for slow formats.
    preview_samples: Vec<f32>,
    /// A startup preview is already on screen; drop the duplicate preview the
    /// foreground worker would otherwise upload.
    skip_preview: Option<usize>,
    /// Whether the window's first page came from the cheap preview path.
    startup_previewed: bool,
    /// Decode time of the first page installed at startup (preview or full).
    startup_decode_ms: f64,
    load_error: Option<String>,

    view_mode: ViewMode,
    spread: bool,
    cover_single: bool,
    direction: ReadingDirection,
    checkerboard: bool,
    show_thumbnails: bool,
    show_info: bool,
    continuous: ContinuousState,

    zoom: f32,
    pan: egui::Vec2,
    wheel_accum: f32,
    /// Pending debounce for one page: `(page index, target pixels, deadline)`.
    redecode_target: Option<(usize, u64, Instant)>,
    /// A background high-resolution redecode for this page/target pixel budget.
    redecode_inflight: Option<(usize, u64)>,
    /// A decoder that could not increase the texture area for a target (JPEG
    /// DCT scaling is coarse), per page. Kept separately for both spread pages
    /// so one page's plateau cannot erase the other's.
    redecode_plateau: HashMap<usize, (u64, u64)>,
    last_redecode_ms: Option<f64>,
    initial_zoom_percent: Option<f32>,

    cache: PageCache,
    thumbnails: ThumbnailCache,
    loader: Loader,
    generation: u64,
    page_inflight: HashSet<usize>,
    thumb_inflight: HashSet<usize>,
    thumb_failed: HashSet<usize>,
    /// Indices whose decoded bytes carry an animation track (GIF/WebP/APNG).
    anim_pages: HashSet<usize>,
    animation: Option<AnimationPlayback>,
    anim_inflight: Option<usize>,

    toast: Option<Toast>,
    /// The elevated-run warning is shown once, after the first frame is laid
    /// out, so it is anchored to the real canvas rect.
    elevation_warning_pending: bool,

    // M5 chrome / state
    settings: Settings,
    settings_path: PathBuf,
    settings_dirty_at: Option<Instant>,
    settings_window: Option<SettingsWindow>,
    shortcuts_open: bool,
    shortcuts_window: Option<ShortcutsWindow>,
    bookmarks_open: bool,
    jump_dialog: chrome::JumpDialog,
    fullscreen: bool,
    pending_fullscreen: bool,
    pending_fullscreen_at: Instant,
    ui_visible: bool,
    /// A centre click in fullscreen pinned the toolbars hidden. Only another
    /// centre click (or leaving fullscreen) brings them back; page turns and
    /// pointer movement must not.
    ui_pinned_hidden: bool,
    ui_hide_at: Option<Instant>,
    cursor_hidden: bool,
    slideshow: bool,
    slideshow_next_at: Instant,
    fit_mode: FitMode,
    view_scale: f32,
    context_menu: Option<egui::Pos2>,
    /// A centre click is delayed briefly so the first half of a double-click
    /// does not pin/hide the toolbars before the double-click exits fullscreen.
    /// The bool remembers whether the bars were hidden when clicked, because
    /// the click itself reveals them before the delayed action runs.
    overlay_click_at: Option<(Instant, bool)>,
    /// A native file dialog runs on its own thread; the UI polls this channel
    /// instead of blocking the render loop inside `rfd`.
    dialog_rx: Option<Receiver<Vec<PathBuf>>>,
    /// Pending `[`/`]` steps. Presses that arrive while a folder scan or its
    /// first page is still finishing are kept in order instead of replacing the
    /// in-flight open (which made folders appear to be skipped).
    folder_queue: std::collections::VecDeque<isize>,
    folder_queue_since: Option<Instant>,
    /// Earliest time the next queued folder switch may start, so the current
    /// folder's first image is actually painted.
    folder_dwell_until: Option<Instant>,
    /// Bracket key hold tracking: a held key drives the queue, and releasing it
    /// stops the walk instead of draining what was buffered.
    folder_key_held_since: Option<Instant>,
    folder_key_repeated: bool,
    /// The in-flight open came from a repeat, so releasing the key cancels it.
    folder_open_from_repeat: bool,
    /// Canvas area (central panel) rect, used to anchor the toast like Python.
    body_rect: egui::Rect,
    /// Effective UI scale, used to size page decodes to the actual viewport.
    pixels_per_point: f32,

    // M6 HDR / RAW tone mapping
    hdr_open: bool,
    hdr_working: ToneMapSettings,
    hdr_pending_at: Option<Instant>,
    hdr_cycle_at: Option<Instant>,
    /// Native scRGB output for HDR displays; `None` keeps the SDR tone-map path.
    hdr: Option<HdrOutput>,
    /// Effective `auto`/`on`/`off` output mode; changes at runtime unless
    /// pinned by the launch options.
    hdr_mode: String,
    /// True when `--hdr`, `COMICFLOW_HDR` or a screenshot run fixes the mode;
    /// the settings dialog then only saves it for the next launch.
    hdr_pinned: bool,
    /// Kept so the HDR capability can be re-checked when the window moves.
    render_state: Option<eframe::egui_wgpu::RenderState>,
    info_log: Option<PathBuf>,
    info_logged: bool,
    ui_scale: Option<f32>,
    dark_title_attempted: bool,
    dark_title: bool,
    /// Main window handle, captured on the first frame for theme changes.
    hwnd: isize,
    /// Last title-bar mode we asked DWM for.
    title_bar_dark: Option<bool>,

    stress_total: u32,
    stress_remaining: u32,
    stress_next_at: Instant,
    stress_nav_total: u32,
    stress_nav_remaining: u32,
    stress_nav_next_at: Instant,
    stress_open_total: u32,
    stress_open_remaining: u32,
    stress_open_next_at: Instant,
    stress_folder_total: u32,
    stress_folder_remaining: u32,
    stress_folder_next_at: Instant,
    startup_paths: Vec<PathBuf>,
    startup_overrides: StartupOverrides,
    soak_deadline: Option<Instant>,
    home_after_at: Option<Instant>,
    next_folder_at: Option<Instant>,
    trim_after_at: Option<Instant>,
    last_input_at: Instant,
    idle_trimmed: bool,
    soak_next_at: Instant,
    soak_step: u64,
    stress_scroll_total: u32,
    stress_scroll_remaining: u32,
    stress_scroll_next_at: Instant,
    perf_log: Option<PathBuf>,
    perf_samples: Vec<f32>,
    perf_written: bool,
    /// Per-30-step soak texture/cache CSV (`--soak-stats`).
    soak_stats: Option<PathBuf>,
    soak_stats_seeded: bool,
    /// Append a one-line latency/cache summary here on exit.
    latency_report: Option<PathBuf>,

    process_started: Instant,
    startup_log: Option<PathBuf>,
    first_frame_logged: bool,
    screenshot_path: Option<PathBuf>,
    screenshot_delay: Duration,
    screenshot_requested: bool,
    screenshot_done: Arc<AtomicBool>,
    last_title: Option<String>,
    /// `--monitor N` starts the native window hidden so the initial default
    /// position never flashes on the primary monitor. Shown after this time.
    window_show_at: Option<Instant>,
}

mod cache;
mod canvas;
mod commands;
mod diag;
mod eframe_app;
mod hdr;
mod init;
mod input;
mod nav;
mod open;
mod panels;

/// Trim a single-line label to `max_width` and append an ellipsis.
fn dialog_panel(ui: &mut egui::Ui, add: impl FnOnce(&mut egui::Ui)) {
    egui::CentralPanel::default()
        .frame(
            egui::Frame::new()
                .fill(theme::panel_2())
                .inner_margin(egui::Margin::symmetric(16, 14)),
        )
        .show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            add(ui);
        });
}

fn text_width(ui: &egui::Ui, text: &str, size: f32) -> f32 {
    ui.painter()
        .layout_no_wrap(
            text.to_owned(),
            egui::FontId::proportional(size),
            theme::muted(),
        )
        .size()
        .x
}

fn ellipsize(ui: &egui::Ui, text: &str, size: f32, max_width: f32) -> String {
    let font = egui::FontId::proportional(size);
    let width = |value: &str| {
        ui.painter()
            .layout_no_wrap(value.to_owned(), font.clone(), theme::muted())
            .size()
            .x
    };
    if max_width <= 0.0 || width(text) <= max_width {
        return text.to_owned();
    }
    let ellipsis = '…';
    let mut out = String::new();
    for character in text.chars() {
        let mut candidate = out.clone();
        candidate.push(character);
        candidate.push(ellipsis);
        if width(&candidate) > max_width {
            break;
        }
        out.push(character);
    }
    out.push(ellipsis);
    out
}

/// Quote a CSV field when it contains separators or quotes, and neutralize
/// spreadsheet formulas (`=`, `+`, `-`, `@`, tab, CR) so a crafted file name
/// cannot execute when the diagnostics CSV is opened in Excel.
fn csv_field(value: &str) -> String {
    let neutralized = if value.starts_with(['=', '+', '-', '@', '\t', '\r']) {
        format!("'{value}")
    } else {
        value.to_owned()
    };
    if neutralized
        .chars()
        .any(|character| matches!(character, ',' | '"' | '\n' | '\r'))
    {
        format!("\"{}\"", neutralized.replace('"', "\"\""))
    } else {
        neutralized
    }
}

// The arguments mirror the decode request one-for-one; a struct would be
// rebuilt at each of the two call sites with no simplification.
#[allow(clippy::too_many_arguments)]
fn load_page_from_source(
    ctx: &egui::Context,
    source: &dyn Source,
    index: usize,
    max_pixels: u64,
    max_texture_dim: u32,
    texture_limit: u32,
    tone: ToneMapSettings,
    hdr: Option<&HdrOutput>,
    smooth: bool,
) -> Result<(PageImage, DecodedPage), String> {
    let (image, stats) = decode::load_source_page(source, index, max_pixels, max_texture_dim)?;
    let page = upload_page(ctx, index, &image, stats, texture_limit, tone, hdr, smooth)?;
    Ok((page, DecodedPage { image, stats }))
}

#[allow(clippy::too_many_arguments)]
fn upload_page(
    ctx: &egui::Context,
    index: usize,
    image: &ImageData,
    stats: DecodeStats,
    texture_limit: u32,
    tone: ToneMapSettings,
    hdr: Option<&HdrOutput>,
    smooth: bool,
) -> Result<PageImage, String> {
    let texture_options = if smooth {
        egui::TextureOptions::LINEAR
    } else {
        egui::TextureOptions::NEAREST
    };
    let width = image.size.w as usize;
    let height = image.size.h as usize;
    let direct = matches!(
        image.pixels,
        comicflow_core::decode::PixelData::Rgb8(_) | comicflow_core::decode::PixelData::Rgba8(_)
    );
    // Previews are cheap 8-bit thumbnails; keep them on the SDR path. Native
    // HDR only applies to scene-referred float buffers on a display that
    // currently reports headroom above SDR white.
    let hdr = hdr.filter(|_| image.pixels.is_float() && !image.is_preview);
    let hdr_view = hdr.and_then(|_| tonemap::hdr_view(&image.pixels, tone));
    let use_hdr = hdr.is_some() && hdr_view.is_some();
    let (rgba, tonemap) = if use_hdr {
        (None, hdr_view.map(|view| view.info).unwrap_or_default())
    } else if direct {
        (None, ToneMapInfo::default())
    } else {
        let (rgba, tonemap) = decode::tonemap::display_image_with(image, tone);
        let expected = width * height * 4;
        if rgba.len() < expected {
            return Err("표시할 픽셀 버퍼가 잘렸습니다".to_owned());
        }
        (Some(rgba), tonemap)
    };

    let limit = (texture_limit.max(1) as usize).min(TILE_HEIGHT as usize);
    let tile_width = width.min(limit);
    let tile_height = height.min(limit);
    let mut tiles = Vec::new();

    let mut y = 0usize;
    while y < height {
        let rows = (height - y).min(tile_height);
        let mut x = 0usize;
        while x < width {
            let columns = (width - x).min(tile_width);
            let texture = if let (Some(hdr), Some(view)) = (hdr, hdr_view) {
                let linear = tonemap::hdr_linear_tile(
                    &image.pixels,
                    width,
                    x,
                    y,
                    columns,
                    rows,
                    view.factor,
                    hdr.headroom,
                )
                .ok_or_else(|| "HDR 픽셀 타일을 준비하지 못했습니다".to_owned())?;
                TileTexture::Native(upload_hdr_tile(
                    hdr, index, image, &linear, x, y, columns, rows, smooth,
                )?)
            } else {
                let pixels = if direct {
                    tile_color_pixels(&image.pixels, x, y, columns, rows, width)
                        .ok_or_else(|| "표시할 픽셀 형식이 아닙니다".to_owned())?
                } else {
                    let rgba = rgba.as_deref().unwrap_or_default();
                    let mut pixels = Vec::with_capacity(columns * rows);
                    for row in y..y + rows {
                        let start = (row * width + x) * 4;
                        for pixel in rgba[start..start + columns * 4].as_chunks::<4>().0 {
                            pixels.push(egui::Color32::from_rgba_unmultiplied(
                                pixel[0], pixel[1], pixel[2], pixel[3],
                            ));
                        }
                    }
                    pixels
                };
                TileTexture::Managed(ctx.load_texture(
                    format!(
                        "page:{index}:{}x{}:tile:{x}:{y}",
                        image.size.w, image.size.h
                    ),
                    egui::ColorImage::new([columns, rows], pixels),
                    texture_options,
                ))
            };
            tiles.push(PageTile {
                texture,
                x: x as u32,
                y: y as u32,
                width: columns as u32,
                height: rows as u32,
            });
            x += columns;
        }
        y += rows;
    }

    Ok(PageImage {
        index,
        source_size: stats.source,
        tex_size: image.size,
        tiles,
        stats,
        format: image.format.clone(),
        bits: image.pixels.bits(),
        tonemap,
        is_float: image.pixels.is_float(),
        is_raw: image.is_raw,
        is_preview: image.is_preview,
        is_hdr: use_hdr,
        full_size: image.full_size,
        info: image.info.clone(),
    })
}

/// Upload one linear RGBA float tile as an egui-registered `Rgba16Float`
/// texture. The surface is linear scRGB, so the values stay linear here.
#[allow(clippy::too_many_arguments)]
fn upload_hdr_tile(
    hdr: &HdrOutput,
    index: usize,
    image: &ImageData,
    linear: &[f32],
    x: usize,
    y: usize,
    columns: usize,
    rows: usize,
    smooth: bool,
) -> Result<NativeTexture, String> {
    // `linear` is premultiplied RGBA. The alpha channel is already linear in
    // [0, 1] and must not go through the extended-sRGB transfer curve; doing
    // so made semi-transparent HDR pages too transparent and tinted.
    let mut pixels = Vec::with_capacity(linear.len());
    for pixel in linear.as_chunks::<4>().0 {
        pixels.push(half::f16::from_f32(tonemap::encode_extended_srgb(pixel[0])).to_bits());
        pixels.push(half::f16::from_f32(tonemap::encode_extended_srgb(pixel[1])).to_bits());
        pixels.push(half::f16::from_f32(tonemap::encode_extended_srgb(pixel[2])).to_bits());
        pixels.push(half::f16::from_f32(pixel[3].clamp(0.0, 1.0)).to_bits());
    }
    let size = wgpu::Extent3d {
        width: columns as u32,
        height: rows as u32,
        depth_or_array_layers: 1,
    };
    let texture = hdr
        .render_state
        .device
        .create_texture(&wgpu::TextureDescriptor {
            label: Some(&format!(
                "page:{index}:{}x{}:hdr:{x}:{y}",
                image.size.w, image.size.h
            )),
            size,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba16Float,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
    hdr.render_state.queue.write_texture(
        texture.as_image_copy(),
        bytemuck::cast_slice(&pixels),
        wgpu::TexelCopyBufferLayout {
            offset: 0,
            bytes_per_row: Some((columns * 8) as u32),
            rows_per_image: Some(rows as u32),
        },
        size,
    );
    let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
    let filter = if smooth {
        wgpu::FilterMode::Linear
    } else {
        wgpu::FilterMode::Nearest
    };
    let id = hdr.render_state.renderer.write().register_native_texture(
        &hdr.render_state.device,
        &view,
        filter,
    );
    Ok(NativeTexture {
        id,
        _texture: texture,
        renderer: hdr.render_state.renderer.clone(),
    })
}

fn tile_color_pixels(
    pixels: &comicflow_core::decode::PixelData,
    x: usize,
    y: usize,
    width: usize,
    height: usize,
    source_width: usize,
) -> Option<Vec<egui::Color32>> {
    match pixels {
        comicflow_core::decode::PixelData::Rgb8(data) => {
            let mut out = Vec::with_capacity(width * height);
            for row in y..y + height {
                let start = (row * source_width + x) * 3;
                for pixel in data[start..start + width * 3].as_chunks::<3>().0 {
                    out.push(egui::Color32::from_rgb(pixel[0], pixel[1], pixel[2]));
                }
            }
            Some(out)
        }
        comicflow_core::decode::PixelData::Rgba8(data) => {
            let mut out = Vec::with_capacity(width * height);
            for row in y..y + height {
                let start = (row * source_width + x) * 4;
                for pixel in data[start..start + width * 4].as_chunks::<4>().0 {
                    out.push(egui::Color32::from_rgba_unmultiplied(
                        pixel[0], pixel[1], pixel[2], pixel[3],
                    ));
                }
            }
            Some(out)
        }
        _ => None,
    }
}

fn upload_thumbnail(
    ctx: &egui::Context,
    index: usize,
    image: &ImageData,
) -> Result<egui::TextureHandle, String> {
    let width = image.size.w as usize;
    let height = image.size.h as usize;
    let (rgba, _) = decode::tonemap::display_image(image);
    if rgba.len() < width * height * 4 {
        return Err("썸네일 버퍼가 잘렸습니다".to_owned());
    }
    let pixels: Vec<egui::Color32> = rgba.as_chunks::<4>().0[..width * height]
        .iter()
        .map(|pixel| egui::Color32::from_rgba_unmultiplied(pixel[0], pixel[1], pixel[2], pixel[3]))
        .collect();
    Ok(ctx.load_texture(
        format!("thumb:{index}:{width}x{height}"),
        egui::ColorImage::new([width, height], pixels),
        egui::TextureOptions::LINEAR,
    ))
}

fn paint_page_tiles(
    painter: &egui::Painter,
    page: &PageImage,
    rect: egui::Rect,
    tint: egui::Color32,
) {
    if page.tex_size.w == 0 || page.tex_size.h == 0 {
        return;
    }
    let scale_x = rect.width() / page.tex_size.w as f32;
    let scale_y = rect.height() / page.tex_size.h as f32;
    for tile in &page.tiles {
        // Derive each edge from the absolute tile coordinate. Computing the
        // far edge as `min + size` can round differently from the next tile's
        // `min` and leave a hairline seam at 2048px boundaries.
        let tile_rect = egui::Rect::from_min_max(
            egui::pos2(
                rect.left() + tile.x as f32 * scale_x,
                rect.top() + tile.y as f32 * scale_y,
            ),
            egui::pos2(
                rect.left() + (tile.x + tile.width) as f32 * scale_x,
                rect.top() + (tile.y + tile.height) as f32 * scale_y,
            ),
        );
        painter.image(
            tile.texture_id(),
            tile_rect,
            egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
            tint,
        );
    }
}

fn paint_checkerboard(
    painter: &egui::Painter,
    rect: egui::Rect,
    clip: egui::Rect,
    size: f32,
    base: egui::Color32,
) {
    let visible = rect.intersect(clip);
    if !visible.is_positive() {
        return;
    }
    painter.rect_filled(visible, egui::CornerRadius::ZERO, base);
    let size = size.clamp(8.0, 64.0);
    let start_x = ((visible.left() - rect.left()) / size).floor() * size;
    let start_y = ((visible.top() - rect.top()) / size).floor() * size;
    let mut y = start_y;
    while y < visible.bottom() - rect.top() {
        let mut x = start_x;
        while x < visible.right() - rect.left() {
            let square = egui::Rect::from_min_size(
                egui::pos2(rect.left() + x, rect.top() + y),
                egui::vec2(size, size),
            )
            .intersect(visible);
            if square.is_positive() {
                let checker = ((x / size) as i64 + (y / size) as i64) & 1 == 0;
                if checker {
                    // Derive the alternate square from the user's colour so the
                    // pattern stays visible for both light and dark canvases.
                    let other = if theme::contrast(base, egui::Color32::WHITE) < 2.0 {
                        theme::shade(base, -0.06)
                    } else {
                        theme::shade(base, 0.10)
                    };
                    painter.rect_filled(square, egui::CornerRadius::ZERO, other);
                }
            }
            x += size;
        }
        y += size;
    }
}

fn color_image_from_rgba(rgba: &[u8], width: usize, height: usize) -> Option<egui::ColorImage> {
    let expected = width.checked_mul(height)?;
    let slice = rgba.as_chunks::<4>().0.get(..expected)?;
    let pixels: Vec<egui::Color32> = slice
        .iter()
        .map(|pixel| egui::Color32::from_rgba_unmultiplied(pixel[0], pixel[1], pixel[2], pixel[3]))
        .collect();
    Some(egui::ColorImage::new([width, height], pixels))
}

fn interpolation_label(key: &str) -> &'static str {
    match key {
        "nearest" => "Nearest",
        "bicubic" => "Bicubic",
        "lanczos" => "Lanczos",
        _ => "Bilinear",
    }
}

fn file_filter_extensions() -> Vec<&'static str> {
    formats::SUPPORTED_EXTS
        .iter()
        .map(|ext| ext.trim_start_matches('.'))
        .collect()
}

/// Python maps `cache_mb` to a page budget; cap the Rust cache at 256 MB.
/// 95th percentile for the status bar; debug-only (called when `--perf-log` is on).
fn p95_ms(samples: &[f32]) -> f32 {
    if samples.is_empty() {
        return 0.0;
    }
    let mut sorted = samples.to_vec();
    sorted.sort_by(|a, b| a.total_cmp(b));
    let index = ((sorted.len() - 1) as f32 * 0.95).round() as usize;
    sorted[index]
}

fn page_cache_bytes(cache_mb: i64) -> usize {
    let available = available_physical_bytes();
    let bytes = crate::loader::page_cache_bytes(cache_mb, available);
    tracing::info!(
        cache_mb,
        available_mb = available.map(|value| value / (1024 * 1024)),
        effective_mb = bytes / (1024 * 1024),
        "page cache budget"
    );
    bytes
}

/// Cache budget plus the optional in-RAM ceiling for the mmap spill experiment.
/// `COMICFLOW_MMAP_CACHE=1` moves least-recently-used pages to delete-on-close
/// temporary files at a quarter of the budget, keeping private commit lower.
fn page_cache_config(cache_mb: i64, mmap_cache: bool) -> (usize, Option<usize>) {
    let budget = page_cache_bytes(cache_mb);
    let enabled = mmap_cache || std::env::var_os("COMICFLOW_MMAP_CACHE").is_some();
    let spill_ram = enabled.then(|| (budget / 4).max(64 * 1024 * 1024));
    tracing::info!(
        spill_mb = spill_ram.map(|bytes| bytes / (1024 * 1024)),
        mmap_cache = enabled,
        "page cache spill mode"
    );
    (budget, spill_ram)
}

#[cfg(windows)]
fn available_physical_bytes() -> Option<usize> {
    use windows::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    let mut status = MEMORYSTATUSEX {
        dwLength: std::mem::size_of::<MEMORYSTATUSEX>() as u32,
        ..Default::default()
    };
    unsafe { GlobalMemoryStatusEx(&mut status).ok()? };
    usize::try_from(status.ullAvailPhys).ok()
}

#[cfg(not(windows))]
fn available_physical_bytes() -> Option<usize> {
    None
}

/// Remove the Windows verbatim prefix so recent entries match the Python app.
fn clean_path(path: &Path) -> PathBuf {
    let text = path.to_string_lossy();
    if let Some(rest) = text.strip_prefix(r"\\?\UNC\") {
        PathBuf::from(format!(r"\\{rest}"))
    } else if let Some(rest) = text.strip_prefix(r"\\?\") {
        PathBuf::from(rest)
    } else {
        path.to_path_buf()
    }
}

const MENU_WIDTH: f32 = 230.0;
const MENU_ROW_HEIGHT: f32 = 28.0;

/// Shared menu surface: Qt's QMenu uses #202024 with a 1 px light border,
/// 14 px corners and 7 px padding.
fn menu_frame() -> egui::Frame {
    egui::Frame::new()
        .fill(theme::panel_3())
        .stroke(egui::Stroke::new(1.0, theme::border_light()))
        .corner_radius(14.0)
        .inner_margin(egui::Margin::symmetric(7, 7))
        .shadow(egui::epaint::Shadow {
            offset: [0, 6],
            blur: 18,
            spread: 0,
            color: theme::shadow(),
        })
}

fn menu_item(ui: &mut egui::Ui, label: &str, shortcut: &str) -> bool {
    // Left-aligned label with the shortcut pushed to the right edge, matching
    // Qt's QMenu layout (the old version centered the label in a 170 px box).
    let mut button = egui::Button::new(egui::RichText::new(label).size(12.0))
        .min_size(egui::vec2(MENU_WIDTH, MENU_ROW_HEIGHT))
        .corner_radius(8.0);
    if !shortcut.is_empty() {
        button = button.shortcut_text(egui::RichText::new(shortcut).size(11.0));
    }
    ui.add(button).clicked()
}

/// Selectable fit-mode row with its keyboard shortcut on the right.
fn fit_menu_item(ui: &mut egui::Ui, mode: FitMode, selected: bool, width: f32) -> bool {
    ui.add(
        egui::Button::selectable(selected, egui::RichText::new(mode.label()).size(12.0))
            .min_size(egui::vec2(width, MENU_ROW_HEIGHT))
            .corner_radius(8.0)
            .shortcut_text(egui::RichText::new(mode.shortcut()).size(11.0)),
    )
    .clicked()
}

fn menu_submenu(ui: &mut egui::Ui, label: &str, add_contents: impl FnOnce(&mut egui::Ui)) {
    use egui::containers::menu::SubMenuButton;

    let button = egui::Button::new(egui::RichText::new(label).size(12.0))
        .min_size(egui::vec2(MENU_WIDTH, MENU_ROW_HEIGHT))
        .corner_radius(8.0)
        .right_text(SubMenuButton::arrow_atom(None));
    SubMenuButton::from_button(button).ui(ui, add_contents);
}

fn continuous_layout(
    aspects: &[f32],
    widths: &[Option<f32>],
    width: f32,
    gap: f32,
    upscale: bool,
    zoom: f32,
) -> (Vec<(f32, f32, f32)>, f32) {
    let mut layout = Vec::with_capacity(aspects.len());
    let mut y = gap.max(8.0);
    for (index, aspect) in aspects.iter().enumerate() {
        let draw_width = if upscale {
            width
        } else {
            widths
                .get(index)
                .copied()
                .flatten()
                // Zoom is a user request to enlarge the page even when the
                // natural-width cap is enabled; without this factor zooming
                // past the natural width did nothing.
                .map(|natural| width.min(natural * zoom))
                .unwrap_or(width)
        };
        let height = (draw_width * aspect.max(0.05)).max(40.0);
        // Keep the width used for this slot. Deriving it later from
        // `height / aspect` blew an ultra-wide page up to the minimum 40 px
        // height's implied width.
        layout.push((y, draw_width, height));
        y += height + gap;
    }
    let total = (y - gap + gap.max(8.0)).max(1.0);
    (layout, total)
}

fn visible_indices(
    layout: &[(f32, f32, f32)],
    scroll_top: f32,
    viewport_height: f32,
    margin: f32,
) -> Vec<usize> {
    let top = scroll_top - margin;
    let bottom = scroll_top + viewport_height + margin;
    layout
        .iter()
        .enumerate()
        .filter(|(_, (_, _, height))| *height > 0.0)
        .filter(|(_, (y, _, height))| *y + *height >= top && *y <= bottom)
        .map(|(index, _)| index)
        .collect()
}

fn index_at(layout: &[(f32, f32, f32)], y: f32) -> Option<usize> {
    layout
        .iter()
        .position(|(top, _, height)| y >= *top && y < *top + *height)
        .or_else(|| layout.iter().position(|(top, _, _)| y < *top))
        .or_else(|| (!layout.is_empty()).then_some(layout.len() - 1))
}

fn save_png(path: &Path, frame: &egui::ColorImage) {
    let [width, height] = frame.size;
    let mut rgba = Vec::with_capacity(width * height * 4);
    for pixel in &frame.pixels {
        rgba.extend_from_slice(&pixel.to_array());
    }

    let Some(buffer) = image::RgbaImage::from_raw(width as u32, height as u32, rgba) else {
        return;
    };

    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let _ = buffer.save(path);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn elevation_warning_mentions_the_unc_fallback() {
        assert!(ELEVATION_WARNING.contains("관리자 권한"));
        assert!(ELEVATION_WARNING.contains(r"\\server\share\..."));
    }

    #[test]
    fn continuous_layout_respects_natural_width_and_upscale_setting() {
        let aspects = [2.0, 1.0];
        let widths = [Some(800.0), Some(1600.0)];
        let (normal, _) = continuous_layout(&aspects, &widths, 1200.0, 0.0, false, 1.0);
        assert_eq!(normal[0].2, 1600.0);
        assert_eq!(normal[1].2, 1200.0);

        let (upscaled, _) = continuous_layout(&aspects, &widths, 1200.0, 0.0, true, 1.0);
        assert_eq!(upscaled[0].2, 2400.0);
        assert_eq!(upscaled[1].2, 1200.0);
    }

    #[test]
    fn continuous_layout_does_not_inflate_ultrawide_width() {
        // A very wide page hits the 40 px minimum height. The slot must keep
        // its natural 400 px width instead of `40 / aspect` (about 3000 px).
        let (layout, _) = continuous_layout(&[0.01], &[Some(400.0)], 1200.0, 0.0, false, 1.0);
        assert_eq!(layout[0].1, 400.0);
        assert_eq!(layout[0].2, 40.0);
    }

    #[test]
    fn csv_fields_are_neutralized_against_formula_injection() {
        assert_eq!(csv_field("=cmd|' /C calc'!A0"), "'=cmd|' /C calc'!A0");
        assert_eq!(csv_field("+1"), "'+1");
        assert_eq!(csv_field("-1"), "'-1");
        assert_eq!(csv_field("@SUM(A1)"), "'@SUM(A1)");
        assert_eq!(csv_field("a,b"), "\"a,b\"");
        assert_eq!(csv_field("plain"), "plain");
        assert_eq!(csv_field("say \"hi\""), "\"say \"\"hi\"\"\"");
    }

    #[test]
    fn click_zones_follow_the_configured_width() {
        let rect = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(1000.0, 600.0));
        // Default 25 % edge bands.
        assert_eq!(click_zone(200.0, rect, 25), ClickZone::Prev);
        assert_eq!(click_zone(500.0, rect, 25), ClickZone::Center);
        assert_eq!(click_zone(800.0, rect, 25), ClickZone::Next);
        // Narrower bands turn the old edge zone into the centre toggle.
        assert_eq!(click_zone(200.0, rect, 10), ClickZone::Center);
        assert_eq!(click_zone(90.0, rect, 10), ClickZone::Prev);
        // Wider bands leave only a 10 % centre.
        assert_eq!(click_zone(420.0, rect, 40), ClickZone::Center);
        assert_eq!(click_zone(390.0, rect, 40), ClickZone::Prev);
        assert_eq!(click_zone(610.0, rect, 40), ClickZone::Next);
        // Out-of-range values are clamped to 5-49 %.
        assert_eq!(click_zone(100.0, rect, 99), ClickZone::Prev);
        assert_eq!(click_zone(500.0, rect, 99), ClickZone::Center);
    }

    #[test]
    fn rtl_reading_mirrors_the_click_edges() {
        let rect = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(1000.0, 600.0));
        // LTR: left edge goes back, right edge advances.
        assert_eq!(
            click_zone(200.0, rect, 25).for_direction(ReadingDirection::Ltr),
            ClickZone::Prev
        );
        assert_eq!(
            click_zone(800.0, rect, 25).for_direction(ReadingDirection::Ltr),
            ClickZone::Next
        );
        // RTL: the left edge advances and the right edge goes back.
        assert_eq!(
            click_zone(200.0, rect, 25).for_direction(ReadingDirection::Rtl),
            ClickZone::Next
        );
        assert_eq!(
            click_zone(800.0, rect, 25).for_direction(ReadingDirection::Rtl),
            ClickZone::Prev
        );
        // The middle is the fullscreen toolbar toggle in both directions.
        assert_eq!(
            click_zone(500.0, rect, 25).for_direction(ReadingDirection::Rtl),
            ClickZone::Center
        );
    }

    fn hdr_info(hdr: bool, max_nits: f32, sdr_white_nits: f32) -> wgpu::DisplayHdrInfo {
        wgpu::DisplayHdrInfo {
            luminance: Some(wgpu::DisplayLuminance {
                max_nits: Some(max_nits),
                sdr_white_nits: Some(sdr_white_nits),
                ..Default::default()
            }),
            coarse: Some(wgpu::DisplayCoarseRange {
                high_dynamic_range: Some(hdr),
                ..Default::default()
            }),
            ..Default::default()
        }
    }

    const HDR_SURFACE: wgpu::SurfaceColorSpace = wgpu::SurfaceColorSpace::ExtendedSrgbLinear;
    const SDR_SURFACE: wgpu::SurfaceColorSpace = wgpu::SurfaceColorSpace::Auto;

    fn target(headroom: f32, sdr_white_scale: f32) -> Option<HdrTarget> {
        Some(HdrTarget {
            headroom,
            sdr_white_scale,
        })
    }

    #[test]
    fn hdr_surface_request_follows_the_output_mode() {
        assert_eq!(hdr_surface_request("off"), None);
        assert_eq!(
            hdr_surface_request("auto"),
            Some((
                wgpu::TextureFormat::Rgba16Float,
                wgpu::SurfaceColorSpace::ExtendedSrgbLinear
            ))
        );
        // An unknown value is sanitized to "auto" when loaded, but requesting
        // the HDR surface is the safe interpretation here as well.
        assert_eq!(hdr_surface_request("on"), hdr_surface_request("auto"));
        assert_eq!(
            hdr_surface_request("sometimes"),
            hdr_surface_request("auto")
        );
    }

    #[test]
    fn hdr_mode_follows_the_current_monitor() {
        let sdr_display = hdr_info(false, 1000.0, 200.0);
        let hdr_display = hdr_info(true, 1000.0, 200.0);

        // Auto follows the display the window is currently on.
        assert_eq!(
            hdr_output_headroom(&sdr_display, HDR_SURFACE, "auto", None),
            None
        );
        assert_eq!(
            hdr_output_headroom(&hdr_display, HDR_SURFACE, "auto", None),
            target(5.0, 2.5)
        );
        // Off never uses native HDR.
        assert_eq!(
            hdr_output_headroom(&hdr_display, HDR_SURFACE, "off", None),
            None
        );
        // On forces native HDR; an SDR output keeps the normal SDR-white scale
        // so the UI is not blown out, while an HDR output is lifted to SDR white.
        assert_eq!(
            hdr_output_headroom(&sdr_display, HDR_SURFACE, "on", None),
            target(2.0, 1.0)
        );
        assert_eq!(
            hdr_output_headroom(&hdr_display, HDR_SURFACE, "on", None),
            target(5.0, 2.5)
        );
        // Without an HDR swapchain native output is impossible.
        assert_eq!(
            hdr_output_headroom(&hdr_display, SDR_SURFACE, "on", None),
            None
        );
        // Diagnostic headroom override.
        assert_eq!(
            hdr_output_headroom(&sdr_display, HDR_SURFACE, "auto", Some(4.0)),
            target(4.0, 1.0)
        );
    }
}
