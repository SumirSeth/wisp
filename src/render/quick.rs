//! Drawing for the fixed quick-settings grid. Text layouts live with the target.
use super::*;
use crate::surface::quick::Slot;

/// The grid's text layouts, by font and box size and then by text, so that
/// finding one borrows the text it is for.
#[derive(Default)]
pub(super) struct TextCache {
    layouts: HashMap<(Font, u32, u32), HashMap<String, IDWriteTextLayout>>,
    len: usize,
}

impl TextCache {
    /// The most layouts kept. The clock and the sliders' levels add up.
    const MAX: usize = 256;

    fn trim(&mut self) {
        if self.len > Self::MAX {
            self.layouts.clear();
            self.len = 0;
        }
    }
}

/// The text formats the grid draws with.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub(super) enum Font {
    Title,
    Subtitle,
    Glyph,
    Value,
    Hint,
    Tag,
}

// Measurements and drawing share the target's layout cache.
unsafe fn text_layout(
    dw: &IDWriteFactory,
    fm: &Formats,
    cache: &mut TextCache,
    value: &str,
    font: Font,
    width: f32,
    height: f32,
) -> Result<IDWriteTextLayout> {
    let sized = cache
        .layouts
        .entry((font, width.to_bits(), height.to_bits()))
        .or_default();
    if let Some(kept) = sized.get(value) {
        return Ok(kept.clone());
    }
    let format = match font {
        Font::Title => &fm.title,
        Font::Subtitle => &fm.subtitle,
        Font::Glyph => &fm.glyph,
        Font::Value => &fm.value,
        Font::Hint => &fm.hint,
        Font::Tag => &fm.tag,
    };
    let layout = unsafe { dw.CreateTextLayout(&wide(value), format, width, height)? };
    sized.insert(value.to_string(), layout.clone());
    cache.len += 1;
    Ok(layout)
}

#[allow(clippy::too_many_arguments)]
pub(super) unsafe fn draw(
    dw: &IDWriteFactory,
    fm: &Formats,
    rt: &ID2D1RenderTarget,
    brush: &ID2D1SolidColorBrush,
    accent: &ID2D1SolidColorBrush,
    cache: &mut TextCache,
    bitmaps: &mut HashMap<String, ID2D1Bitmap>,
    f: &Frame,
    s: &SurfaceFrame,
    index: usize,
    widget: &Widget,
    r: &Rect,
    origin: (f32, f32),
    stops: &mut Vec<(usize, usize, Rect)>,
) -> Result<()> {
    unsafe {
        let slot = widget.quick.unwrap();
        let p = f.palette;
        let tile = d2d(r, origin.0, origin.1);
        let (l, top, right, bottom) = (tile.left, tile.top, tile.right, tile.bottom);
        let focused = index == s.focus;
        let header = matches!(slot, Slot::Clock | Slot::Battery | Slot::Hint);
        // Each split control has one background; its hit rectangles still abut.
        let segment = matches!(slot, Slot::RadioList(_) | Slot::Output);
        let shared = match slot {
            Slot::Radio(_) => rect(l, top, right + 36.0, bottom),
            Slot::Volume | Slot::Brightness => rect(l, top, right + 178.0, bottom),
            _ => tile,
        };
        if !header && !segment {
            brush.SetColor(if focused { &p.row_selected } else { &p.tile });
            rt.FillRoundedRectangle(&rounded(shared, 8.0), brush);
        }
        if segment {
            brush.SetColor(&p.scrollbar);
            rt.DrawLine(
                Vector2 { X: l, Y: top + 14.0 },
                Vector2 { X: l, Y: bottom - 14.0 },
                brush,
                1.0,
                None,
            );
        }
        if focused && segment {
            brush.SetColor(&p.row_selected);
            rt.FillRoundedRectangle(
                &rounded(rect(l + 4.0, top + 4.0, right - 4.0, bottom - 4.0), 6.0),
                brush,
            );
        } else if focused && !header {
            // A filled tile and an accent bar beside the text, as for a selected result.
            let mid = (top + bottom) / 2.0;
            rt.FillRoundedRectangle(
                &rounded(rect(shared.left + 3.0, mid - 8.0, shared.left + 6.0, mid + 8.0), 1.5),
                accent,
            );
        }
        cache.trim();
        let (mut time_width, mut date_offset, mut battery_width) = (0.0, 0.0, 0.0);
        if let Input::Info { value } = &widget.input {
            if slot == Slot::Clock {
                let time = text_layout(dw, fm, cache, value, Font::Value, r.w, r.h)?;
                let date = text_layout(dw, fm, cache, &widget.detail, Font::Subtitle, r.w, r.h)?;
                let mut metrics = DWRITE_TEXT_METRICS::default();
                time.GetMetrics(&mut metrics)?;
                time_width = metrics.width;
                let mut time_line = [DWRITE_LINE_METRICS::default()];
                let mut date_line = [DWRITE_LINE_METRICS::default()];
                let mut count = 0;
                time.GetLineMetrics(Some(&mut time_line), &mut count)?;
                date.GetLineMetrics(Some(&mut date_line), &mut count)?;
                date_offset =
                    (date_line[0].height - time_line[0].height) / 2.0 + time_line[0].baseline - date_line[0].baseline;
            } else if slot == Slot::Battery {
                let label = text_layout(dw, fm, cache, value, Font::Hint, r.w, r.h)?;
                let mut metrics = DWRITE_TEXT_METRICS::default();
                label.GetMetrics(&mut metrics)?;
                battery_width = metrics.width;
            }
        }
        // A radio's version after its title: "Wi-Fi 6E", "Bluetooth 5.4".
        let (mut label_width, mut tag_width) = (0.0, 0.0);
        if matches!(slot, Slot::Radio(_)) && !widget.tag.is_empty() {
            let mut metrics = DWRITE_TEXT_METRICS::default();
            text_layout(dw, fm, cache, &widget.label, Font::Title, r.w, r.h)?.GetMetrics(&mut metrics)?;
            label_width = metrics.width;
            text_layout(dw, fm, cache, &widget.tag, Font::Tag, r.w, r.h)?.GetMetrics(&mut metrics)?;
            tag_width = metrics.width;
        }
        let mut text = |value: &str, font: Font, bounds: D2D_RECT_F, color: &D2D1_COLOR_F| -> Result<()> {
            let layout = text_layout(
                dw,
                fm,
                cache,
                value,
                font,
                bounds.right - bounds.left,
                bounds.bottom - bounds.top,
            )?;
            brush.SetColor(color);
            rt.DrawTextLayout(
                Vector2 {
                    X: bounds.left,
                    Y: bounds.top,
                },
                &layout,
                brush,
                D2D1_DRAW_TEXT_OPTIONS_CLIP,
            );
            Ok(())
        };
        match slot {
            Slot::Hint => {
                text(&widget.label, Font::Subtitle, tile, &p.subtext)?;
            }
            Slot::Clock => {
                if let Input::Info { value } = &widget.input {
                    // A ten-pixel gap and a shared baseline, independent of font fallback.
                    text(value, Font::Value, rect(l + 4.0, top, right, bottom), &p.text)?;
                    text(
                        &widget.detail,
                        Font::Subtitle,
                        rect(
                            l + 4.0 + time_width + 10.0,
                            top + date_offset,
                            right,
                            bottom + date_offset,
                        ),
                        &p.subtext,
                    )?;
                }
            }
            Slot::Battery => {
                if let Input::Info { value } = &widget.input {
                    text(
                        widget.glyph,
                        Font::Glyph,
                        rect(right - battery_width - 32.0, top, right - battery_width - 10.0, bottom),
                        &p.subtext,
                    )?;
                    // Inset as far as the time, so the header lines up on both sides.
                    text(value, Font::Hint, rect(l, top, right - 4.0, bottom), &p.subtext)?;
                }
            }
            Slot::RadioList(_) | Slot::Footer(_) => {
                text(
                    widget.glyph,
                    Font::Glyph,
                    rect(l + 8.0, top, right - 8.0, bottom),
                    &p.subtext,
                )?;
            }
            Slot::Output => {
                text(
                    &widget.label,
                    Font::Subtitle,
                    rect(l + 10.0, top, right - 28.0, bottom),
                    &p.subtext,
                )?;
                text(
                    widget.glyph,
                    Font::Glyph,
                    rect(right - 24.0, top, right - 8.0, bottom),
                    &p.subtext,
                )?;
            }
            Slot::Volume | Slot::Brightness => {
                text(
                    widget.glyph,
                    Font::Glyph,
                    rect(l + 12.0, top, l + 36.0, bottom),
                    &p.icon,
                )?;
                if let Input::Slider { value, .. } = widget.input {
                    text(
                        &format!("{value}%"),
                        Font::Subtitle,
                        rect(right - 48.0, top, right - 8.0, bottom),
                        &p.text,
                    )?;
                    let (x0, x1) = nav::slider_track(r, true);
                    let (x0, x1) = (x0 + origin.0, x1 + origin.0);
                    let mid = (top + bottom) / 2.0;
                    let drawn = s.slider_positions[usize::from(slot == Slot::Brightness)].unwrap_or(value as f32);
                    let pos = x0 + (x1 - x0) * drawn / 100.0;
                    brush.SetColor(&p.scrollbar);
                    rt.FillRoundedRectangle(&rounded(rect(x0, mid - 2.0, x1, mid + 2.0), 2.0), brush);
                    rt.FillRoundedRectangle(&rounded(rect(x0, mid - 2.0, pos, mid + 2.0), 2.0), accent);
                    knob(rt, brush, p, &p.accent, Vector2 { X: pos, Y: mid }, 8.0);
                }
            }
            Slot::Media => {
                // The art, title and artist sit where the Wi-Fi tile beside it has
                // its icon, title and network, so the two rows read as one.
                let art = rect(l + 10.0, top + 10.0, l + 46.0, top + 46.0);
                let art_brush = widget
                    .icon
                    .as_ref()
                    .and_then(|key| f.icons.get(key).and_then(|px| bitmap(bitmaps, rt, key, px)))
                    .and_then(|icon| {
                        let size = icon.GetPixelSize();
                        let brush = rt.CreateBitmapBrush(&icon, None, None).ok()?;
                        brush.SetInterpolationMode(D2D1_BITMAP_INTERPOLATION_MODE_LINEAR);
                        brush.SetTransform(
                            &(Matrix3x2::scale(
                                (art.right - art.left) / size.width.max(1) as f32,
                                (art.bottom - art.top) / size.height.max(1) as f32,
                            ) * Matrix3x2::translation(art.left, art.top)),
                        );
                        Some(brush)
                    });
                if let Some(art_brush) = art_brush {
                    rt.FillRoundedRectangle(&rounded(art, 8.0), &art_brush);
                } else {
                    brush.SetColor(&p.scrollbar);
                    rt.FillRoundedRectangle(&rounded(art, 8.0), brush);
                    text(
                        "\u{E8D6}",
                        Font::Glyph,
                        rect(l + 16.0, top + 16.0, l + 40.0, top + 40.0),
                        &p.subtext,
                    )?;
                }
                text(
                    &widget.label,
                    Font::Title,
                    rect(l + 54.0, top + 6.0, right - 12.0, top + 26.0),
                    &p.text,
                )?;
                text(
                    &widget.detail,
                    Font::Subtitle,
                    rect(l + 54.0, top + 26.0, right - 12.0, top + 43.0),
                    &p.subtext,
                )?;
                if let Input::Buttons { buttons } = &widget.input {
                    for (stop, (glyph, _)) in buttons.iter().enumerate() {
                        let x = l + (r.w - 120.0) / 2.0 + stop as f32 * 40.0;
                        let y = bottom - 36.0;
                        if focused && stop == s.stop {
                            brush.SetColor(&p.row_selected);
                            rt.FillRoundedRectangle(&rounded(rect(x, y, x + 32.0, y + 30.0), 6.0), brush);
                            rt.DrawRoundedRectangle(&rounded(rect(x, y, x + 32.0, y + 30.0), 6.0), accent, 1.0, None);
                        }
                        text(glyph, Font::Glyph, rect(x + 8.0, y, x + 24.0, y + 30.0), &p.text)?;
                        stops.push((index, stop, Rect { x, y, w: 32.0, h: 30.0 }));
                    }
                }
            }
            Slot::Radio(_) | Slot::Small(_) | Slot::Plugin(_) => {
                // One row layout for radios and toggles: icon tile, then label and detail.
                let disabled = matches!(widget.input, Input::Disabled);
                // Disabled dims both lines alike, so the detail stays the quieter
                // subtitle under its title, as in a search row.
                let (mut muted, mut muted_text) = (p.subtext, p.text);
                muted.a *= 0.55;
                muted_text.a *= 0.55;
                let label_color = if disabled { &muted_text } else { &p.text };
                let detail_color = if disabled { &muted } else { &p.subtext };
                let on = matches!(widget.input, Input::Toggle { on: true, .. });
                let (cx, cy) = (l + 28.0, top + r.h / 2.0);
                // The same rounded square as every other icon tile; on fills it with the accent.
                brush.SetColor(&p.scrollbar);
                rt.FillRoundedRectangle(
                    &rounded(rect(cx - 17.0, cy - 17.0, cx + 17.0, cy + 17.0), 8.0),
                    if on { accent } else { brush },
                );
                text(
                    widget.glyph,
                    Font::Glyph,
                    rect(cx - 12.0, cy - 12.0, cx + 12.0, cy + 12.0),
                    if disabled {
                        &muted
                    } else if on {
                        &p.background_solid
                    } else {
                        &p.icon
                    },
                )?;
                // The same boxes as a search row's title and subtitle.
                let (y0, y1) = if widget.detail.is_empty() {
                    (cy - 11.0, cy + 11.0)
                } else {
                    (cy - 19.0, cy + 1.0)
                };
                if widget.tag.is_empty() {
                    text(
                        &widget.label,
                        Font::Title,
                        rect(l + 54.0, y0, right - 6.0, y1),
                        label_color,
                    )?;
                } else {
                    // The version never gives way; a long title is cut short instead.
                    let end = (l + 54.0 + label_width.ceil()).min(right - 10.0 - tag_width);
                    text(&widget.label, Font::Title, rect(l + 54.0, y0, end, y1), label_color)?;
                    text(&widget.tag, Font::Tag, rect(end + 4.0, y0, right - 6.0, y1), &p.subtext)?;
                }
                if !widget.detail.is_empty() {
                    text(
                        &widget.detail,
                        Font::Subtitle,
                        rect(l + 54.0, cy + 1.0, right - 6.0, cy + 18.0),
                        detail_color,
                    )?;
                }
            }
        }
        Ok(())
    }
}
