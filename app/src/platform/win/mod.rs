//! The Windows side of the program: the screen, input, sound, the icon
//! beside the clock, the strip on the screen and the service.
pub mod audio;
pub mod desktop;
pub mod input;
pub mod misc;
pub mod screen;
pub mod service;
pub mod sign;
pub mod tray;

use std::io;

pub(crate) fn win_err(e: windows::core::Error) -> io::Error {
    io::Error::other(format!("{e}"))
}

/// Text the way Windows takes it: UTF-16 with a closing zero.
pub(crate) fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

/// Text that Windows wrote into a buffer, up to the closing zero.
pub(crate) fn from_wide(buf: &[u16]) -> String {
    let end = buf.iter().position(|c| *c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..end])
}
