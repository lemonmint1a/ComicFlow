//! ComicFlow core library.
//!
//! This crate is deliberately UI independent so that formats, sources,
//! decoding and caches can be unit tested without a window.

pub mod decode;
pub mod formats;
pub mod settings;
pub mod source;

/// Application name shown in the window title, installers and logs.
pub const APP_NAME: &str = "ComicFlow";

/// Core library version.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
