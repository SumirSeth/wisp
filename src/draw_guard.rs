//! Keeps one plugin's section from spoiling a whole picture.
//!
//! Direct2D reports what went wrong only as a picture ends, and drops all of
//! it. Each plugin's section is drawn under its own tag, which that report
//! names: the section is left out until the plugin sends something else.
use std::cell::{Cell, RefCell};

use windows::Win32::Graphics::Direct2D::ID2D1RenderTarget;
use windows::core::{Error, Result};

use crate::plugins::{Revision, SectionKey};

struct Section {
    key: SectionKey,
    /// What the plugin had sent when it was last drawn.
    revision: Revision,
    failed: Option<Revision>,
    logged: bool,
}

thread_local! {
    /// A section's tag is its place here, from 1.
    static SECTIONS: RefCell<Vec<Section>> = const { RefCell::new(Vec::new()) };
    /// Other failures already in the log.
    static LOGGED: RefCell<Vec<i32>> = const { RefCell::new(Vec::new()) };
    static RETRY: Cell<bool> = const { Cell::new(false) };
}

/// Draws a plugin's section with `draw`, unless what it sent has failed.
pub fn section(rt: &ID2D1RenderTarget, key: SectionKey, revision: Revision, draw: impl FnOnce() -> Result<()>) {
    let tag = SECTIONS.with_borrow_mut(|sections| {
        let at = sections
            .iter()
            .position(|section| section.key == key)
            .unwrap_or_else(|| {
                sections.push(Section {
                    key,
                    revision,
                    failed: None,
                    logged: false,
                });
                sections.len() - 1
            });
        sections[at].revision = revision;
        (sections[at].failed != Some(revision)).then_some(at as u64 + 1)
    });
    let Some(tag) = tag else { return };
    let mut place = windows_numerics::Matrix3x2::identity();
    unsafe {
        rt.GetTransform(&mut place);
        rt.SetTags(tag, 0);
    }
    if let Err(error) = draw() {
        failed(tag, &error);
        // It may have stopped anywhere. The rest is drawn as if it had not.
        unsafe { rt.SetTransform(&place) };
    }
    unsafe { rt.SetTags(0, 0) };
}

/// Whether a picture was spoiled by a section that the next one leaves out,
/// and so is worth drawing again. Asked once.
pub fn retry() -> bool {
    RETRY.take()
}

/// Takes in what spoiled a picture, by the tag Direct2D gave.
pub fn failed(tag: u64, error: &Error) {
    let named = SECTIONS.with_borrow_mut(|sections| {
        let section = sections.get_mut((tag as usize).checked_sub(1)?)?;
        section.failed = Some(section.revision);
        let first = !std::mem::replace(&mut section.logged, true);
        Some((first, section.key))
    });
    match named {
        Some((first, key)) => {
            if first {
                crate::panic_log::note(&format!(
                    "{} was left out: it could not be drawn: {error}",
                    key.as_str()
                ));
            }
            RETRY.set(true);
        }
        None => {
            let code = error.code().0;
            let first = LOGGED.with_borrow_mut(|logged| {
                let first = !logged.contains(&code);
                if first {
                    logged.push(code);
                }
                first
            });
            if first {
                crate::panic_log::note(&format!("could not draw: {error}"));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Graphics::Direct2D::Common::*;
    use windows::Win32::Graphics::Direct2D::*;
    use windows::Win32::UI::WindowsAndMessaging::*;
    use windows::core::w;

    #[test]
    fn a_section_that_cannot_be_drawn_is_left_out_until_it_changes() -> Result<()> {
        unsafe {
            // Never shown.
            let hwnd = CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("Static"),
                None,
                WS_POPUP,
                0,
                0,
                64,
                64,
                None,
                None,
                None,
                None,
            )?;
            let factory: ID2D1Factory = D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?;
            let rt = factory.CreateHwndRenderTarget(
                &D2D1_RENDER_TARGET_PROPERTIES {
                    r#type: D2D1_RENDER_TARGET_TYPE_SOFTWARE,
                    ..Default::default()
                },
                &D2D1_HWND_RENDER_TARGET_PROPERTIES {
                    hwnd,
                    pixelSize: D2D_SIZE_U { width: 64, height: 64 },
                    presentOptions: D2D1_PRESENT_OPTIONS_IMMEDIATELY,
                },
            )?;
            let brush = rt.CreateSolidColorBrush(&D2D1_COLOR_F::default(), None)?;
            // Direct2D refuses a shape from another factory.
            let other: ID2D1Factory = D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?;
            let foreign = other.CreateRectangleGeometry(&D2D_RECT_F {
                left: 0.0,
                top: 0.0,
                right: 9.0,
                bottom: 9.0,
            })?;

            let key = SectionKey::parse("plugin:draw-guard@test/main").expect("a section key");
            let sent = |generation| Revision {
                generation,
                section: wisp_plugin_api::Section::FIRST,
                number: wisp_plugin_api::Number::MIN,
            };
            // Whether the section was drawn, and how the picture ended.
            let picture = |generation| {
                let mut drawn = false;
                rt.BeginDraw();
                section(&rt, key, sent(generation), || {
                    drawn = true;
                    rt.FillGeometry(&foreign, &brush, None);
                    Ok(())
                });
                let mut tag = 0;
                let ended = rt.EndDraw(Some(&mut tag), None);
                if let Err(error) = &ended {
                    failed(tag, error);
                }
                (drawn, ended.is_ok())
            };
            assert_eq!(picture(0), (true, false));
            assert!(retry(), "the next picture is worth drawing");
            assert!(!retry());
            assert_eq!(picture(0), (false, true));
            assert_eq!(picture(1), (true, false), "it gets another chance once it changes");

            let _ = DestroyWindow(hwnd);
        }
        Ok(())
    }
}
