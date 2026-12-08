//! Background page/thumbnail/animation decoding and a byte-budget LRU cache.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use comicflow_core::decode::{self, Animation, DecodeStats, ImageData, Size};
use comicflow_core::source::Source;

use crate::thumb_cache::{CacheKind, THUMB_MAX_SIDE, ThumbCacheStats, ThumbDiskCache};

mod cache;

pub use cache::{PageCache, ThumbnailCache, page_cache_bytes};

/// One decoded page plus its timing information.
pub struct DecodedPage {
    pub image: ImageData,
    pub stats: DecodeStats,
}

/// What a worker should produce for a request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LoadKind {
    Page,
    Redecode,
    Animation,
    Thumbnail,
}

/// Payload returned by a worker.
pub enum Loaded {
    Page(DecodedPage),
    /// Cheap preview for a slow format; the full `Page` arrives later.
    Preview(DecodedPage),
    /// `None` when the page is a still image or the animation exceeded limits.
    Animation(Option<Animation>),
    Thumbnail(ImageData),
    /// The job went stale before decoding started; no pixels were allocated.
    Cancelled,
}

pub struct LoadResult {
    pub generation: u64,
    pub index: usize,
    pub kind: LoadKind,
    pub result: Result<Loaded, String>,
}

/// Higher-priority jobs are decoded first (the page you are looking at wins
/// over prefetching and thumbnail generation).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LoadPriority {
    Foreground,
    Redecode,
    Prefetch,
    Thumbnail,
}

impl LoadPriority {
    fn queue(self) -> u8 {
        match self {
            Self::Foreground => 0,
            // A zoomed page is already on screen; finish it before speculative
            // neighbours, but never ahead of a page turn.
            Self::Redecode => 1,
            // Speculative full-page work beats cosmetic sidebar thumbnails:
            // the next page turn should already be in the cache.
            Self::Prefetch => 2,
            Self::Thumbnail => 3,
        }
    }
}

struct Job {
    generation: u64,
    index: usize,
    kind: LoadKind,
    priority: LoadPriority,
    source: Arc<dyn Source>,
    max_pixels: u64,
    max_side: u32,
}

#[derive(Default)]
struct JobQueue {
    /// Four FIFO lanes so a foreground page never waits behind a backlog of
    /// redecode/prefetch/thumbnail work.
    lanes: [VecDeque<Job>; 4],
    closed: bool,
}

impl JobQueue {
    fn push(&mut self, job: Job) {
        self.lanes[job.priority.queue() as usize].push_back(job);
    }

    fn pop(&mut self) -> Option<Job> {
        self.lanes.iter_mut().find_map(VecDeque::pop_front)
    }
}

type SharedQueue = Arc<(Mutex<JobQueue>, Condvar)>;

/// Small decode pool shared by page, thumbnail and animation jobs.
pub struct Loader {
    queue: SharedQueue,
    rx: Receiver<LoadResult>,
    /// Jobs from an older source generation are skipped before decoding.
    generation: Arc<AtomicU64>,
    /// Page range the UI still cares about. Prefetch work outside this range is
    /// skipped so rapid navigation cannot build up a decoded-page backlog.
    wanted: Arc<Mutex<Option<(usize, usize)>>>,
    /// Current page; animation decodes for other pages are stale.
    focus: Arc<AtomicU64>,
    /// Optional persistent thumbnail cache used by thumbnail jobs.
    thumb_cache: Option<Arc<ThumbDiskCache>>,
    handles: Vec<JoinHandle<()>>,
}

impl Loader {
    /// Plain constructor kept for tests and embedders; the app enables the
    /// persistent thumbnail cache via [`Loader::with_thumb_cache`].
    #[allow(dead_code)]
    pub fn new(threads: usize) -> Self {
        Self::with_thumb_cache(threads, None)
    }

    pub fn with_thumb_cache(threads: usize, thumb_cache: Option<Arc<ThumbDiskCache>>) -> Self {
        Self::with_repaint(threads, thumb_cache, None)
    }

    /// Same as [`Loader::with_thumb_cache`], but workers wake the UI as soon as
    /// a result is ready instead of waiting for the 50 ms poll fallback. This
    /// is what makes a fast page turn feel like a single frame swap.
    pub fn with_repaint(
        threads: usize,
        thumb_cache: Option<Arc<ThumbDiskCache>>,
        repaint: Option<Arc<dyn Fn() + Send + Sync>>,
    ) -> Self {
        let (result_tx, result_rx) = mpsc::channel::<LoadResult>();
        let queue: SharedQueue = Arc::new((Mutex::new(JobQueue::default()), Condvar::new()));
        let generation = Arc::new(AtomicU64::new(0));
        let wanted: Arc<Mutex<Option<(usize, usize)>>> = Arc::new(Mutex::new(None));
        let focus = Arc::new(AtomicU64::new(0));
        let mut handles = Vec::new();

        for index in 0..threads.max(1) {
            let shared = Arc::clone(&queue);
            let results = result_tx.clone();
            let generation = Arc::clone(&generation);
            let wanted = Arc::clone(&wanted);
            let focus = Arc::clone(&focus);
            let worker_cache = thumb_cache.clone();
            let repaint = repaint.clone();
            let handle = thread::Builder::new()
                .name(format!("comicflow-decode-{index}"))
                .spawn(move || {
                    loop {
                        let job = {
                            let (lock, condvar) = &*shared;
                            let mut queue = match lock.lock() {
                                Ok(queue) => queue,
                                Err(_) => break,
                            };
                            loop {
                                if queue.closed {
                                    return;
                                }
                                if let Some(job) = queue.pop() {
                                    break job;
                                }
                                queue = match condvar.wait(queue) {
                                    Ok(queue) => queue,
                                    Err(_) => return,
                                };
                            }
                        };

                        // A newer source/navigation was requested while this job
                        // was queued. Skip the expensive decode instead of
                        // allocating pixels that will be discarded immediately.
                        let wanted_range = wanted.lock().ok().and_then(|range| *range);
                        let outside_range = job.kind != LoadKind::Thumbnail
                            && wanted_range
                                .is_some_and(|(min, max)| job.index < min || job.index > max);
                        let stale_animation = job.kind == LoadKind::Animation
                            && job.index as u64 != focus.load(Ordering::Relaxed);
                        let stale = job.generation < generation.load(Ordering::Relaxed)
                            || outside_range
                            || stale_animation;
                        // Third-party decoders are fed untrusted files. A panic
                        // must fail this one job (and free its in-flight
                        // marker) instead of aborting the process in release
                        // builds or silently killing a worker thread forever.
                        let result = {
                            let _recoverable = crate::crash::recoverable_panic_scope();
                            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                                if stale {
                                    Ok(Loaded::Cancelled)
                                } else {
                                    match job.kind {
                                        LoadKind::Page => {
                                            if job.priority == LoadPriority::Foreground {
                                                let preview = load_preview_cached(
                                                    worker_cache.as_deref(),
                                                    &*job.source,
                                                    job.index,
                                                );
                                                if let Some((image, stats)) = preview {
                                                    if results
                                                        .send(LoadResult {
                                                            generation: job.generation,
                                                            index: job.index,
                                                            kind: job.kind,
                                                            result: Ok(Loaded::Preview(
                                                                DecodedPage { image, stats },
                                                            )),
                                                        })
                                                        .is_err()
                                                    {
                                                        // The receiver is gone; skip the
                                                        // expensive decode and let the
                                                        // failed full send below stop
                                                        // this worker.
                                                        return Ok(Loaded::Cancelled);
                                                    }
                                                    if let Some(repaint) = &repaint {
                                                        repaint();
                                                    }
                                                }
                                            }
                                            decode::load_source_page(
                                                &*job.source,
                                                job.index,
                                                job.max_pixels,
                                                job.max_side,
                                            )
                                            .map(|(image, stats)| {
                                                // Cache a small preview for the next
                                                // visit/startup. `store_if_absent` makes
                                                // repeat decodes pay only a stat call.
                                                if let Some(cache) = worker_cache.as_ref() {
                                                    cache.store_if_absent(
                                                        &*job.source,
                                                        job.index,
                                                        CacheKind::Preview,
                                                        decode::PREVIEW_MAX_SIDE,
                                                        &image,
                                                    );
                                                }
                                                Loaded::Page(DecodedPage { image, stats })
                                            })
                                            .map_err(|error| error.to_string())
                                        }
                                        LoadKind::Redecode => decode::load_source_page(
                                            &*job.source,
                                            job.index,
                                            job.max_pixels,
                                            job.max_side,
                                        )
                                        .map(|(image, stats)| {
                                            Loaded::Page(DecodedPage { image, stats })
                                        })
                                        .map_err(|error| error.to_string()),
                                        LoadKind::Animation => decode::load_source_animation(
                                            &*job.source,
                                            job.index,
                                            job.max_pixels,
                                            job.max_side,
                                        )
                                        .map(Loaded::Animation),
                                        LoadKind::Thumbnail => {
                                            if let Some(cache) = worker_cache.as_ref() {
                                                if let Some(image) = cache.load(
                                                    &*job.source,
                                                    job.index,
                                                    CacheKind::Thumbnail,
                                                    job.max_side,
                                                ) {
                                                    Ok(Loaded::Thumbnail(image))
                                                } else {
                                                    decode::load_source_page(
                                                        &*job.source,
                                                        job.index,
                                                        job.max_pixels,
                                                        job.max_side,
                                                    )
                                                    .map(|(image, _)| {
                                                        cache.store(
                                                            &*job.source,
                                                            job.index,
                                                            CacheKind::Thumbnail,
                                                            job.max_side,
                                                            &image,
                                                        );
                                                        Loaded::Thumbnail(image)
                                                    })
                                                    .map_err(|error| error.to_string())
                                                }
                                            } else {
                                                decode::load_source_page(
                                                    &*job.source,
                                                    job.index,
                                                    job.max_pixels,
                                                    job.max_side,
                                                )
                                                .map(|(image, _)| Loaded::Thumbnail(image))
                                                .map_err(|error| error.to_string())
                                            }
                                        }
                                    }
                                }
                            }))
                        };
                        let result = match result {
                            Ok(result) => result,
                            Err(payload) => Err(format!(
                                "디코드 작업이 중단되었습니다: {}",
                                panic_message(&*payload)
                            )),
                        };

                        if results
                            .send(LoadResult {
                                generation: job.generation,
                                index: job.index,
                                kind: job.kind,
                                result,
                            })
                            .is_err()
                        {
                            break;
                        }
                        if let Some(repaint) = &repaint {
                            repaint();
                        }
                    }
                });
            if let Ok(handle) = handle {
                handles.push(handle);
            }
        }

        Self {
            queue,
            rx: result_rx,
            generation,
            wanted,
            focus,
            thumb_cache,
            handles,
        }
    }

    /// Persistent thumbnail cache counters, when the cache is enabled.
    pub fn thumb_cache_stats(&self) -> Option<ThumbCacheStats> {
        self.thumb_cache.as_ref().map(|cache| cache.stats())
    }

    /// Cheap first-page preview using the same lookup order and disk cache as
    /// foreground jobs (memory marker → disk → WIC/RAW/PDF). Used during
    /// startup so the window can show something before the full decode lands.
    pub fn preview(&self, source: &dyn Source, index: usize) -> Option<(ImageData, DecodeStats)> {
        load_preview_cached(self.thumb_cache.as_deref(), source, index)
    }

    /// Store a preview for a page that was decoded outside the worker pool
    /// (the blocking startup path). `store_if_absent` keeps this cheap on later
    /// starts.
    pub fn store_preview(&self, source: &dyn Source, index: usize, image: &ImageData) {
        if let Some(cache) = self.thumb_cache.as_deref() {
            cache.store_if_absent(
                source,
                index,
                CacheKind::Preview,
                decode::PREVIEW_MAX_SIDE,
                image,
            );
        }
    }

    /// Preview lookup that never reads or decodes source bytes. It only touches
    /// the local thumbnail/preview cache, so it is safe to call on the UI thread
    /// right after a folder scan.
    pub fn cached_preview(
        &self,
        source: &dyn Source,
        index: usize,
    ) -> Option<(ImageData, DecodeStats)> {
        let cache = self.thumb_cache.as_deref()?;
        if let Some(image) = cache.load(source, index, CacheKind::Preview, decode::PREVIEW_MAX_SIDE)
        {
            return cached_preview_result(image);
        }
        // The sidebar thumb is smaller, but it is local and already decoded for
        // this folder. Scale-up is harmless for a momentary placeholder.
        if let Some(image) = cache.load(source, index, CacheKind::Thumbnail, THUMB_MAX_SIDE) {
            return cached_preview_result(image);
        }
        None
    }

    /// Tell queued jobs which source generation is current.
    pub fn set_generation(&self, generation: u64) {
        self.generation.store(generation, Ordering::Relaxed);
    }

    /// Restrict page decoding to the range the viewer still wants. Jobs outside
    /// the window are dropped before they allocate pixels.
    pub fn set_wanted_range(&self, min: usize, max: usize) {
        if let Ok(mut range) = self.wanted.lock() {
            *range = Some((min, max));
        }
    }

    /// Current page, used to drop animation decodes after navigating away.
    pub fn set_focus(&self, index: usize) {
        self.focus.store(index as u64, Ordering::Relaxed);
    }

    /// Stop the worker pool and join threads (called on application exit).
    ///
    /// A worker can be inside a 7z/tar extraction or a slow SMB decode for
    /// minutes. Waiting for it makes the window look hung after the user asked
    /// to quit, so join for a short grace period and detach whatever is left;
    /// process exit terminates the remaining threads.
    pub fn shutdown(&mut self) {
        {
            let (lock, condvar) = &*self.queue;
            if let Ok(mut queue) = lock.lock() {
                queue.closed = true;
            }
            condvar.notify_all();
        }
        let deadline = Instant::now() + Duration::from_millis(750);
        for handle in self.handles.drain(..) {
            while !handle.is_finished() && Instant::now() < deadline {
                thread::sleep(Duration::from_millis(10));
            }
            if handle.is_finished() {
                let _ = handle.join();
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn request(
        &self,
        kind: LoadKind,
        generation: u64,
        priority: LoadPriority,
        index: usize,
        source: Arc<dyn Source>,
        max_pixels: u64,
        max_side: u32,
    ) {
        let (lock, condvar) = &*self.queue;
        let Ok(mut queue) = lock.lock() else {
            return;
        };
        if queue.closed {
            return;
        }
        queue.push(Job {
            kind,
            generation,
            priority,
            index,
            source,
            max_pixels,
            max_side,
        });
        condvar.notify_one();
    }

    pub fn try_recv(&self) -> Option<LoadResult> {
        self.rx.try_recv().ok()
    }
}

impl Drop for Loader {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn panic_message(payload: &(dyn std::any::Any + Send)) -> String {
    if let Some(message) = payload.downcast_ref::<&'static str>() {
        (*message).to_owned()
    } else if let Some(message) = payload.downcast_ref::<String>() {
        message.clone()
    } else {
        "알 수 없는 패닉".to_owned()
    }
}

/// Preview lookup order: disk preview → local thumbnail → negative marker →
/// cheap embedded/rendered preview → store. A page without an embedded
/// thumbnail is remembered so revisits skip the WIC decoder setup entirely.
fn load_preview_cached(
    cache: Option<&ThumbDiskCache>,
    source: &dyn Source,
    index: usize,
) -> Option<(ImageData, DecodeStats)> {
    let max_side = decode::PREVIEW_MAX_SIDE;
    let Some(cache) = cache else {
        return decode::load_source_preview(source, index).ok().flatten();
    };
    if let Some(image) = cache.load(source, index, CacheKind::Preview, max_side) {
        return cached_preview_result(image);
    }
    if let Some(image) = cache.load(source, index, CacheKind::Thumbnail, THUMB_MAX_SIDE) {
        return cached_preview_result(image);
    }
    if cache.is_known_missing(source, index, CacheKind::Preview, max_side)
        || !decode::preview_capable(source, index)
    {
        return None;
    }
    match decode::load_source_preview(source, index) {
        Ok(Some((image, stats))) => {
            cache.store(source, index, CacheKind::Preview, max_side, &image);
            Some((image, stats))
        }
        Ok(None) => {
            cache.mark_missing(source, index, CacheKind::Preview, max_side);
            None
        }
        Err(_) => None,
    }
}

fn cached_preview_result(mut image: ImageData) -> Option<(ImageData, DecodeStats)> {
    image.is_preview = true;
    let size = image.size;
    Some((image, cached_preview_stats(size)))
}

fn cached_preview_stats(size: Size) -> DecodeStats {
    DecodeStats {
        source: size,
        output: size,
        divisor: 1,
        resampled: false,
        decode_ms: 0.0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use comicflow_core::decode::{DecodeStats, ImageData, PixelData, Size};
    use comicflow_core::source::SourceError;
    use std::sync::atomic::AtomicUsize;
    use std::time::{Duration, Instant};

    struct CountingSource {
        reads: Arc<AtomicUsize>,
        path: std::path::PathBuf,
    }

    impl Source for CountingSource {
        fn uid(&self) -> &str {
            "counting"
        }

        fn display_name(&self) -> &str {
            "counting"
        }

        fn len(&self) -> usize {
            1
        }

        fn path(&self) -> Option<&std::path::Path> {
            Some(&self.path)
        }

        fn page_name(&self, _index: usize) -> Option<&str> {
            Some("page.jpg")
        }

        fn page_path(&self, _index: usize) -> Option<&std::path::Path> {
            Some(&self.path)
        }

        fn read_page(&self, _index: usize) -> Result<Vec<u8>, SourceError> {
            self.reads.fetch_add(1, Ordering::SeqCst);
            Ok(Vec::new())
        }
    }

    fn counting_source(label: &str) -> (Arc<CountingSource>, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!(
            "comicflow-loader-{label}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("page.jpg");
        std::fs::write(&path, b"source").unwrap();
        (
            Arc::new(CountingSource {
                reads: Arc::new(AtomicUsize::new(0)),
                path,
            }),
            dir,
        )
    }

    struct PanicSource {
        path: std::path::PathBuf,
    }

    impl Source for PanicSource {
        fn uid(&self) -> &str {
            "panic"
        }

        fn display_name(&self) -> &str {
            "panic"
        }

        fn len(&self) -> usize {
            1
        }

        fn path(&self) -> Option<&std::path::Path> {
            Some(&self.path)
        }

        fn page_name(&self, _index: usize) -> Option<&str> {
            Some("page.jpg")
        }

        fn page_path(&self, _index: usize) -> Option<&std::path::Path> {
            Some(&self.path)
        }

        fn read_page(&self, _index: usize) -> Result<Vec<u8>, SourceError> {
            panic!("decoder exploded");
        }
    }

    #[test]
    fn a_panicking_decode_does_not_kill_the_worker() {
        let (source, dir) = counting_source("panic-recovery");
        let panic_path = dir.join("panic.jpg");
        std::fs::write(&panic_path, b"source").unwrap();
        let loader = Loader::new(1);
        loader.set_generation(0);
        loader.set_wanted_range(0, 0);
        loader.set_focus(0);
        loader.request(
            LoadKind::Page,
            0,
            LoadPriority::Foreground,
            0,
            Arc::new(PanicSource { path: panic_path }) as Arc<dyn Source>,
            1024,
            1024,
        );

        let deadline = Instant::now() + Duration::from_secs(2);
        let mut panic_result = None;
        while Instant::now() < deadline {
            if let Some(next) = loader.try_recv() {
                panic_result = Some(next);
                break;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        let panic_result = panic_result.expect("panic result");
        let message = panic_result.result.err().expect("panic must be an error");
        assert!(message.contains("중단"), "{message}");

        // The same worker must still be alive for the next page.
        loader.set_generation(1);
        loader.request(
            LoadKind::Page,
            1,
            LoadPriority::Foreground,
            0,
            Arc::clone(&source) as Arc<dyn Source>,
            1024,
            1024,
        );
        let deadline = Instant::now() + Duration::from_secs(2);
        let mut next_result = None;
        while Instant::now() < deadline {
            if let Some(next) = loader.try_recv() {
                next_result = Some(next);
                break;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        assert!(next_result.expect("second result").result.is_err());
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn stale_prefetch_is_cancelled_before_decoding() {
        let (source, dir) = counting_source("stale");
        let reads = Arc::clone(&source.reads);
        let loader = Loader::new(1);
        loader.set_generation(0);
        loader.set_wanted_range(0, 0);
        loader.set_focus(0);
        loader.request(
            LoadKind::Page,
            0,
            LoadPriority::Prefetch,
            9,
            Arc::clone(&source) as Arc<dyn Source>,
            1024,
            1024,
        );

        let deadline = Instant::now() + Duration::from_secs(2);
        let mut result = None;
        while Instant::now() < deadline {
            if let Some(next) = loader.try_recv() {
                result = Some(next);
                break;
            }
            std::thread::sleep(Duration::from_millis(2));
        }

        let result = result.expect("cancelled result");
        assert!(matches!(result.result, Ok(Loaded::Cancelled)));
        assert_eq!(reads.load(Ordering::SeqCst), 0);
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn redecode_requests_use_the_redecode_lane() {
        let (source, dir) = counting_source("redecode");
        let reads = Arc::clone(&source.reads);
        let loader = Loader::new(1);
        loader.set_generation(0);
        loader.set_wanted_range(0, 0);
        loader.set_focus(0);
        loader.request(
            LoadKind::Redecode,
            0,
            LoadPriority::Redecode,
            0,
            Arc::clone(&source) as Arc<dyn Source>,
            1024,
            1024,
        );

        let deadline = Instant::now() + Duration::from_secs(2);
        let mut result = None;
        while Instant::now() < deadline {
            if let Some(next) = loader.try_recv() {
                result = Some(next);
                break;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        let result = result.expect("redecode result");
        assert_eq!(result.kind, LoadKind::Redecode);
        assert_eq!(result.index, 0);
        assert_eq!(reads.load(Ordering::SeqCst), 1);
        assert!(result.result.is_err(), "empty source should fail decode");
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn cached_preview_falls_back_to_the_thumbnail() {
        let (source, dir) = counting_source("thumb-fallback");
        let cache = Arc::new(ThumbDiskCache::with_root(dir.join("cache")));
        let image = ImageData::new(
            Size::new(16, 16),
            PixelData::Rgba8(vec![200; 16 * 16 * 4]),
            "test",
        );
        cache.store(&*source, 0, CacheKind::Thumbnail, THUMB_MAX_SIDE, &image);
        let loader = Loader::with_thumb_cache(1, Some(Arc::clone(&cache)));

        let (preview, stats) = loader
            .cached_preview(&*source, 0)
            .expect("thumbnail fallback");
        assert!(preview.is_preview);
        assert_eq!(preview.size, Size::new(16, 16));
        assert_eq!(stats.decode_ms, 0.0);
        assert_eq!(source.reads.load(Ordering::SeqCst), 0);
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn fast_formats_do_not_read_a_page_twice_for_preview() {
        let (source, dir) = counting_source("single-read");
        let cache = Arc::new(ThumbDiskCache::with_root(dir.join("cache")));
        let loader = Loader::with_thumb_cache(1, Some(cache));
        loader.set_generation(0);
        loader.set_wanted_range(0, 0);
        loader.request(
            LoadKind::Page,
            0,
            LoadPriority::Foreground,
            0,
            Arc::clone(&source) as Arc<dyn Source>,
            1024,
            1024,
        );

        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline {
            if loader.try_recv().is_some() {
                break;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        // The preview lookup found nothing and JPEG is not preview-capable, so
        // only the full decode touched the source.
        assert_eq!(source.reads.load(Ordering::SeqCst), 1);
        std::fs::remove_dir_all(dir).ok();
    }

    fn page(bytes: usize) -> DecodedPage {
        DecodedPage {
            image: ImageData::new(Size::new(1, 1), PixelData::Rgb8(vec![0; bytes]), "test"),
            stats: DecodeStats {
                source: Size::new(1, 1),
                output: Size::new(1, 1),
                divisor: 1,
                resampled: false,
                decode_ms: 0.0,
            },
        }
    }

    #[test]
    fn evicts_oldest_but_keeps_current() {
        let mut cache = PageCache::new(10);
        cache.insert(0, page(4), &[0]);
        cache.insert(1, page(4), &[0]);
        cache.insert(2, page(4), &[2]);

        assert!(cache.contains(2));
        assert!(!cache.contains(0));
        assert_eq!(cache.len(), 2);
        assert_eq!(cache.stats().evictions, 1);
    }

    #[test]
    fn byte_budget_allows_more_than_six_pages() {
        let mut cache = PageCache::new(1024);
        for index in 0..20 {
            cache.insert(index, page(64), &[0]);
        }

        // 1024 / 64 = 16 entries, with page 0 protected.
        assert_eq!(cache.len(), 16);
        assert!(cache.contains(0));
        assert!(cache.contains(19));
        assert!(!cache.contains(1));
    }

    #[test]
    fn prefetch_window_is_protected() {
        let mut cache = PageCache::new(12);
        for index in 0..3 {
            cache.insert(index, page(4), &[1, 2]);
        }
        // 3 pages x 4 bytes = 12 bytes fits; then one more forces eviction.
        cache.insert(3, page(4), &[1, 2, 3]);

        assert!(cache.contains(1));
        assert!(cache.contains(2));
        assert!(cache.contains(3));
        assert!(!cache.contains(0));
    }

    #[test]
    fn counts_hits_and_misses() {
        let mut cache = PageCache::new(1024);
        cache.insert(0, page(4), &[0]);
        assert!(cache.take(0).is_some());
        assert!(cache.take(1).is_none());
        assert_eq!(cache.stats().hits, 1);
        assert_eq!(cache.stats().misses, 1);
    }

    #[test]
    fn cache_budget_uses_available_memory() {
        const MB: usize = 1024 * 1024;
        assert_eq!(page_cache_bytes(768, None), 768 * MB);
        assert_eq!(page_cache_bytes(768, Some(1024 * MB)), 256 * MB);
        assert_eq!(page_cache_bytes(768, Some(200 * MB)), 64 * MB);
        assert_eq!(page_cache_bytes(96, Some(64 * 1024 * MB)), 96 * MB);
        assert_eq!(page_cache_bytes(8192, Some(64 * 1024 * MB)), 1024 * MB);
        assert_eq!(page_cache_bytes(1, None), 64 * MB);
    }

    #[test]
    fn spills_old_pages_and_restores_them() {
        let mut cache = PageCache::new_with_spill(1024, Some(8));
        cache.insert(0, page(4), &[2]);
        cache.insert(1, page(4), &[2]);
        cache.insert(2, page(4), &[2]);

        assert_eq!(cache.stats().spills, 1);
        assert_eq!(cache.ram_bytes(), 8);
        let restored = cache.take(0).expect("restored page");
        assert_eq!(restored.image.nbytes(), 4);
        assert_eq!(cache.stats().restores, 1);
    }

    #[test]
    fn float_pixels_roundtrip_through_spill() {
        let values = vec![0.25, -1.5, 3.0, 1.0, 0.5, 0.0, -0.0, 1.0];
        let mut cache = PageCache::new_with_spill(4096, Some(0));
        cache.insert(
            0,
            DecodedPage {
                image: ImageData::new(Size::new(2, 1), PixelData::RgbaF32(values), "test"),
                stats: DecodeStats {
                    source: Size::new(2, 1),
                    output: Size::new(2, 1),
                    divisor: 1,
                    resampled: false,
                    decode_ms: 0.0,
                },
            },
            &[],
        );
        assert_eq!(cache.stats().spills, 1);
        let page = cache.take(0).expect("restored float page");
        match page.image.pixels {
            PixelData::RgbaF32(restored) => {
                assert_eq!(restored[1], -1.5);
                assert_eq!(restored[2], 3.0);
            }
            _ => panic!("expected RgbaF32"),
        }
    }

    #[test]
    fn spill_failure_keeps_pages_in_ram() {
        let dir = std::env::temp_dir().join(format!(
            "comicflow-spill-fail-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        // A file where a directory is expected makes every spill file open fail,
        // standing in for a full or read-only spill volume.
        let blocker = dir.join("not-a-dir");
        std::fs::write(&blocker, b"x").unwrap();

        let mut cache = PageCache::new_with_spill_in(1024, Some(0), Some(blocker));
        cache.insert(0, page(4), &[]);
        assert_eq!(cache.stats().spills, 0);
        assert_eq!(cache.stats().spill_errors, 1);
        assert_eq!(cache.ram_bytes(), 4);
        assert!(cache.take(0).is_some());

        // The tier stays disabled instead of retrying the failing I/O.
        cache.insert(1, page(4), &[]);
        assert_eq!(cache.stats().spill_errors, 1);
        assert!(cache.take(1).is_some());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
