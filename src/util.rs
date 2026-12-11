#[path = "perf.rs"]
pub mod perf;

use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::UI::WindowsAndMessaging::{MB_ICONERROR, MB_OK, MessageBoxW, PostMessageW};
use windows::core::{HSTRING, PWSTR, w};

/// `%APPDATA%\wisp`, whether or not it exists yet. For reads that may miss.
pub fn data_path() -> PathBuf {
    std::env::var_os("APPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
        .join(crate::channel::DATA_DIR)
}

/// `%APPDATA%\wisp`, created if it is missing.
pub fn data_dir() -> PathBuf {
    let dir = data_path();
    let _ = std::fs::create_dir_all(&dir);
    dir
}

pub fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

pub fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().collect()
}

/// Hands `text` to `f` as UTF-16, for text that is drawn and forgotten.
/// Glyphs, labels and most titles are short, so they are converted on the
/// stack; only long text allocates.
pub fn with_utf16<R>(text: &str, f: impl FnOnce(&[u16]) -> R) -> R {
    let mut short = [0u16; 64];
    // UTF-16 never takes more units than UTF-8 takes bytes.
    if text.len() > short.len() {
        return f(&wide(text));
    }
    let mut len = 0;
    for unit in text.encode_utf16() {
        short[len] = unit;
        len += 1;
    }
    f(&short[..len])
}

/// DirectWrite needs UTF-16 offsets; the text editor uses byte offsets.
pub fn utf16_offset(s: &str, byte: usize) -> u32 {
    s[..byte].encode_utf16().count() as u32
}

/// Reserves one UTF-16 unit for the NUL terminator and truncates text to fit.
pub fn copy_wide(dst: &mut [u16], s: &str) {
    let max = dst.len() - 1;
    let mut n = 0;
    for (d, c) in dst.iter_mut().take(max).zip(s.encode_utf16()) {
        *d = c;
        n += 1;
    }
    dst[n] = 0;
}

/// Copies a string that Windows allocated for the caller, then frees it.
/// `None` if it is null or not valid UTF-16.
///
/// # Safety
/// `text` must be null, or a NUL-terminated string from `CoTaskMemAlloc`
/// that nothing else frees or reads afterwards.
pub unsafe fn take_co_string(text: PWSTR) -> Option<String> {
    if text.is_null() {
        return None;
    }
    unsafe {
        let copy = text.to_string().ok();
        CoTaskMemFree(Some(text.0.cast()));
        copy
    }
}

/// Lets a worker thread tell a window that results wait for it, by posting
/// the window a message. The handle is kept as a number, since a window
/// handle is a pointer and can't move to another thread.
#[derive(Clone, Copy)]
pub struct Wake {
    hwnd: isize,
    message: u32,
}

impl Wake {
    pub fn new(hwnd: HWND, message: u32) -> Self {
        Self {
            hwnd: hwnd.0 as isize,
            message,
        }
    }

    /// Posts the message. Does nothing if the window is gone.
    pub fn post(self) {
        unsafe {
            let _ = PostMessageW(Some(HWND(self.hwnd as _)), self.message, WPARAM(0), LPARAM(0));
        }
    }
}

pub fn error_box(message: &str) {
    unsafe {
        MessageBoxW(None, &HSTRING::from(message), w!("Wisp"), MB_OK | MB_ICONERROR);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_reaches_its_reader_whole_at_any_length() {
        // Short text, text that just fits the stack buffer, text past it, and
        // characters that take two UTF-16 units or three UTF-8 bytes.
        let (fits, spills, glyphs) = ("a".repeat(64), "a".repeat(65), "\u{E721}".repeat(40));
        for text in ["", "Open", &fits, &spills, "\u{E721}\u{1F600}", &glyphs] {
            assert_eq!(with_utf16(text, <[u16]>::to_vec), wide(text));
        }
    }
}
