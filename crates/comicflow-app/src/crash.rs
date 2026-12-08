//! Crash log writer.
//!
//! Any panic writes a backtrace to `%APPDATA%\ComicFlow\crash.log` before the
//! default hook runs. This mirrors the Python app's crash log location.

use std::cell::Cell;
use std::io::Write;
use std::path::PathBuf;

/// Keep repeated decode panics from growing `crash.log` without bound.
const MAX_CRASH_LOG_BYTES: u64 = 1024 * 1024;

thread_local! {
    /// Set while a decode worker is inside `catch_unwind`. A caught third-party
    /// decoder panic is a page error, not an application crash, and must not
    /// append a full backtrace to `crash.log` for every malformed page.
    static RECOVERABLE_PANIC: Cell<bool> = const { Cell::new(false) };
}

pub(crate) struct RecoverablePanicGuard;

pub(crate) fn recoverable_panic_scope() -> RecoverablePanicGuard {
    RECOVERABLE_PANIC.with(|flag| flag.set(true));
    RecoverablePanicGuard
}

impl Drop for RecoverablePanicGuard {
    fn drop(&mut self) {
        RECOVERABLE_PANIC.with(|flag| flag.set(false));
    }
}

pub fn install() {
    let previous = std::panic::take_hook();

    std::panic::set_hook(Box::new(move |info| {
        if RECOVERABLE_PANIC.with(Cell::get) {
            previous(info);
            return;
        }
        let backtrace = std::backtrace::Backtrace::force_capture();
        let thread = std::thread::current();
        let text = format!(
            "ComicFlow Rust crash\nthread: {}\nmessage: {info}\n\n{backtrace}\n",
            thread.name().unwrap_or("<unnamed>"),
        );

        if let Some(dir) = crash_dir() {
            let _ = std::fs::create_dir_all(&dir);
            let path = dir.join("crash.log");
            if std::fs::metadata(&path).is_ok_and(|meta| meta.len() > MAX_CRASH_LOG_BYTES) {
                let old = dir.join("crash.log.old");
                let _ = std::fs::remove_file(&old);
                let _ = std::fs::rename(&path, old);
            }
            if let Ok(mut file) = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(path)
            {
                let _ = file.write_all(text.as_bytes());
                let _ = file.flush();
            }
        }

        previous(info);
    }));
}

fn crash_dir() -> Option<PathBuf> {
    std::env::var_os("APPDATA").map(|appdata| PathBuf::from(appdata).join("ComicFlow"))
}
