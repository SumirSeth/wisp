//! Debug builds can save a Settings page as a BMP without showing a window:
//! `--settings-native-preview --config PATH --page plugins --shot out.bmp
//! --steps "wait:1500,click:some-control,hover:other,scroll:200"`.
use super::*;
use std::time::{Duration, Instant};
use windows::Win32::Graphics::Direct2D::*;
use windows::core::Interface;

thread_local! {
    static PATH: RefCell<Option<PathBuf>> = const { RefCell::new(None) };
    static SAVE: Cell<bool> = const { Cell::new(false) };
    static TOUR_TIME: Cell<Option<u16>> = const { Cell::new(None) };
}

fn invalid(message: &str) -> windows::core::Error {
    windows::core::Error::new(E_INVALIDARG, message)
}

fn argument<'a>(args: &'a [String], name: &str) -> Option<&'a str> {
    args.iter()
        .position(|arg| arg == name)
        .and_then(|i| args.get(i + 1))
        .map(String::as_str)
}

pub(super) fn prepare(args: &[String]) {
    PATH.with(|path| *path.borrow_mut() = argument(args, "--shot").map(PathBuf::from));
}

pub(super) fn requested() -> bool {
    PATH.with(|path| path.borrow().is_some())
}

pub(super) fn tour_time() -> Option<u16> {
    TOUR_TIME.with(Cell::get)
}

pub(super) fn run(args: &[String]) -> Result<()> {
    pump(Duration::from_millis(100));
    for step in argument(args, "--steps").unwrap_or("wait:3000").split(',') {
        let (name, value) = step.split_once(':').unwrap_or((step, ""));
        let number = || value.parse::<u16>().map_err(|_| invalid(step));
        if name == "wait" {
            pump(Duration::from_millis(number()?.into()));
            continue;
        }
        WINDOW.with(|w| {
            let mut w = w.borrow_mut();
            let s = w.as_mut().ok_or_else(|| invalid("Settings closed"))?;
            if name == "width" {
                let pixels = (f32::from(number()?) * s.dpi() as f32 / 96.).round() as i32;
                let mut outer = RECT::default();
                let mut client = RECT::default();
                unsafe {
                    GetWindowRect(s.hwnd, &mut outer)?;
                    GetClientRect(s.hwnd, &mut client)?;
                    SetWindowPos(
                        s.hwnd,
                        None,
                        0,
                        0,
                        pixels + outer.right - outer.left - client.right,
                        outer.bottom - outer.top,
                        SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE,
                    )?;
                }
                return Ok(());
            }
            if name == "type" {
                s.active_editor().insert(value);
                s.text_changed();
                return Ok(());
            }
            if name == "key" {
                let key = match value {
                    "Escape" => VK_ESCAPE,
                    "Tab" => VK_TAB,
                    "Enter" => VK_RETURN,
                    _ => return Err(invalid(step)),
                };
                s.key(key.0);
                return Ok(());
            }
            if name == "scroll" {
                s.scroll = f32::from(number()?).min((s.extent - s.height).max(0.));
                return Ok(());
            }
            if name == "tour-time" {
                let ms = number()?;
                TOUR_TIME.with(|time| time.set(Some(ms)));
                return Ok(());
            }
            if name == "tour-upgrade" {
                let tour = s.tour.as_mut().ok_or_else(|| invalid("What's new is closed"))?;
                tour.select_focus_timer();
                s.rebuild();
                return Ok(());
            }
            let index = s.controls.iter().position(|c| c.id == value).ok_or_else(|| {
                let ids: Vec<_> = s.controls.iter().map(|c| c.id.as_str()).collect();
                invalid(&format!("No control {value}. Controls: {}", ids.join(" ")))
            })?;
            match name {
                "click" => s.activate(index, 1, false, None),
                "hover" => s.hover = Some(index),
                "press" => s.pressed = Some(index),
                "focus" => {
                    s.focus_visible = true;
                    s.focus_to(Some(index));
                }
                _ => return Err(invalid(step)),
            }
            Ok(())
        })?;
        pump(Duration::from_millis(100));
    }
    paint()?;
    SAVE.with(|save| save.set(true));
    paint()
}

fn paint() -> Result<()> {
    WINDOW.with(|w| w.borrow_mut().as_mut().map_or(Ok(()), Settings::paint))
}

/// Handles messages for `time`, painting as a visible window would, since
/// painting starts the icon downloads.
fn pump(time: Duration) {
    let end = Instant::now() + time;
    let mut msg = MSG::default();
    while Instant::now() < end {
        while unsafe { PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE) }.as_bool() {
            unsafe {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        let _ = paint();
        std::thread::sleep(Duration::from_millis(30));
    }
}

/// Copies the picture being drawn, before `EndDraw`.
pub(super) fn save(rt: &ID2D1HwndRenderTarget) -> Result<()> {
    if !SAVE.with(Cell::take) {
        return Ok(());
    }
    let Some(path) = PATH.with(|path| path.borrow().clone()) else {
        return Ok(());
    };
    let (width, height) = unsafe {
        let size = rt.GetPixelSize();
        (size.width as i32, size.height as i32)
    };
    let header = BITMAPINFOHEADER {
        biSize: size_of::<BITMAPINFOHEADER>() as u32,
        biWidth: width,
        biHeight: -height,
        biPlanes: 1,
        biBitCount: 32,
        ..Default::default()
    };
    let bytes = width as usize * height as usize * 4;
    let mut file = Vec::with_capacity(54 + bytes);
    file.extend(b"BM");
    for value in [
        54 + bytes as u32,
        0,
        54,
        40,
        width as u32,
        (-height) as u32,
        1 | 32 << 16,
    ] {
        file.extend(value.to_le_bytes());
    }
    file.resize(54, 0);
    unsafe {
        let gdi: ID2D1GdiInteropRenderTarget = rt.cast()?;
        let source = gdi.GetDC(D2D1_DC_INITIALIZE_MODE_COPY)?;
        let memory = CreateCompatibleDC(None);
        let mut bits = std::ptr::null_mut();
        let info = BITMAPINFO {
            bmiHeader: header,
            ..Default::default()
        };
        let bitmap = CreateDIBSection(None, &info, DIB_RGB_COLORS, &mut bits, None, 0)?;
        let old = SelectObject(memory, bitmap.into());
        let copied = BitBlt(memory, 0, 0, width, height, Some(source), 0, 0, SRCCOPY);
        let _ = GdiFlush();
        file.extend(std::slice::from_raw_parts(bits.cast::<u8>(), bytes));
        SelectObject(memory, old);
        let _ = DeleteObject(bitmap.into());
        let _ = DeleteDC(memory);
        gdi.ReleaseDC(None)?;
        copied?;
    }
    std::fs::write(path, file).map_err(|error| invalid(&error.to_string()))
}
