//! Shell artwork stays on one COM worker; both successes and failures are cached by size.
use crate::indexer::IconPixels;
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize};
use windows::Win32::UI::WindowsAndMessaging::PostMessageW;

type Key = (Option<String>, i32);
type Reply = (Key, Option<Arc<IconPixels>>);
type Worker = (mpsc::Sender<(Key, Source)>, mpsc::Receiver<Reply>);

#[derive(Clone)]
pub enum Source {
    ShellPath(String),
    Shield,
}

/// Keyed by where the icon comes from, not the app: a window can show as its
/// program before the app list knows its app, such as a new web app.
fn cache_key(source: &Source, size: i32) -> Key {
    match source {
        Source::ShellPath(path) => (Some(path.to_lowercase()), size),
        Source::Shield => (None, size),
    }
}

#[derive(Default)]
pub struct Artwork {
    cache: HashMap<Key, Option<Arc<IconPixels>>>,
    pending: HashSet<Key>,
    worker: Option<Worker>,
    /// Set while a WM_ARTWORK is on its way, so a batch of icons costs one relayout.
    posted: Arc<AtomicBool>,
}
impl Artwork {
    pub fn request(&mut self, hwnd: HWND, source: Source, size: i32) -> Option<Arc<IconPixels>> {
        let key = cache_key(&source, size);
        if let Some(pixels) = self.cache.get(&key) {
            return pixels.clone();
        }
        if self.pending.contains(&key) {
            return None;
        }
        if self.worker.is_none() {
            let (send, requests) = mpsc::channel::<(Key, Source)>();
            let (replies, receive) = mpsc::channel();
            let window = hwnd.0 as usize;
            let posted = self.posted.clone();
            if std::thread::Builder::new()
                .name("dock icons".into())
                .spawn(move || {
                    let initialized = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) }.is_ok();
                    for (key, source) in requests {
                        let pixels = match source {
                            Source::ShellPath(path) => {
                                initialized.then(|| super::tray::app_pixels(&path, key.1)).flatten()
                            }
                            Source::Shield => super::tray::shield_pixels(key.1),
                        }
                        .map(Arc::new);
                        if replies.send((key, pixels)).is_err() {
                            break;
                        }
                        if !posted.swap(true, Ordering::AcqRel) {
                            unsafe {
                                let _ = PostMessageW(Some(HWND(window as _)), super::WM_ARTWORK, WPARAM(0), LPARAM(0));
                            }
                        }
                    }
                    if initialized {
                        unsafe {
                            CoUninitialize();
                        }
                    }
                })
                .is_err()
            {
                self.cache.insert(key, None);
                return None;
            }
            self.worker = Some((send, receive));
        }
        let send = &self.worker.as_ref().unwrap().0;
        if send.send((key.clone(), source)).is_ok() {
            self.pending.insert(key);
        } else {
            self.cache.insert(key, None);
        }
        None
    }
    pub fn drain(&mut self) {
        if let Some((_, replies)) = &self.worker {
            // Clear first: a reply landing after the loop posts a new message.
            self.posted.store(false, Ordering::Release);
            while let Ok((key, pixels)) = replies.try_recv() {
                self.pending.remove(&key);
                // Keep a bounded set of sizes when repeatedly switching monitors.
                if self.cache.len() >= 4096 {
                    self.cache.clear();
                }
                self.cache.insert(key, pixels);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_follow_the_icon_source() {
        let shell = |path: &str| Source::ShellPath(path.into());
        assert_ne!(cache_key(&shell(""), 32), cache_key(&Source::Shield, 32));
        // A window first shown as its program, then matched to its app, loads the app's icon.
        let program = cache_key(&shell(r"C:\Helium\chrome.exe"), 32);
        let app = cache_key(&shell(r"shell:AppsFolder\Helium._crx_abc"), 32);
        assert_ne!(program, app);
        assert_eq!(program, cache_key(&shell(r"c:\helium\CHROME.EXE"), 32));
        assert_ne!(program, cache_key(&shell(r"C:\Helium\chrome.exe"), 48));
    }
}
