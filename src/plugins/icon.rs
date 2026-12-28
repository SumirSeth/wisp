use std::{
    fs::File,
    io::{self, Read},
    path::Path,
};
use windows::{
    Graphics::Imaging::{
        BitmapAlphaMode, BitmapDecoder, BitmapInterpolationMode, BitmapPixelFormat, BitmapTransform,
        ColorManagementMode, ExifOrientationMode,
    },
    Win32::System::WinRT::{RO_INIT_MULTITHREADED, RoInitialize, RoUninitialize},
};

use crate::indexer::IconPixels;

pub(super) const MAX_BYTES: usize = 64 * 1024;
pub(crate) const DISPLAY_SIZE: u32 = 24;
pub(super) const PREVIEW_MAX_BYTES: usize = 256 * 1024;
const PREVIEW_SIZE: (u32, u32) = (840, 300);

pub(super) fn read(path: &Path) -> io::Result<Vec<u8>> {
    read_bounded(path, MAX_BYTES)
}

pub(super) fn read_bounded(path: &Path, limit: usize) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    File::open(path)?.take((limit + 1) as u64).read_to_end(&mut bytes)?;
    Ok(bytes)
}

fn png_size(bytes: &[u8], limit: usize) -> Option<(u32, u32)> {
    if bytes.len() > limit || !bytes.starts_with(b"\x89PNG\r\n\x1a\n\x00\x00\x00\x0dIHDR") {
        return None;
    }
    let width = u32::from_be_bytes(bytes.get(16..20)?.try_into().ok()?);
    let height = u32::from_be_bytes(bytes.get(20..24)?.try_into().ok()?);
    Some((width, height))
}

fn png_side(bytes: &[u8]) -> Option<u32> {
    let (width, height) = png_size(bytes, MAX_BYTES)?;
    (width == height && (16..=256).contains(&width)).then_some(width)
}

/// Decode on a worker thread. Check the header before asking WIC to decode.
pub(super) fn decode(bytes: &[u8]) -> Option<IconPixels> {
    let side = png_side(bytes)?;
    // The largest Settings icon is 56 DIPs at 200%.
    let scaled = side.min(112);
    decode_png(bytes, (side, side), (scaled, scaled))
}

pub(super) fn decode_preview(bytes: &[u8]) -> Option<IconPixels> {
    is_preview(bytes)
        .then(|| decode_png(bytes, PREVIEW_SIZE, PREVIEW_SIZE))
        .flatten()
}

pub(super) fn is_preview(bytes: &[u8]) -> bool {
    png_size(bytes, PREVIEW_MAX_BYTES) == Some(PREVIEW_SIZE)
}

fn decode_png(bytes: &[u8], (width, height): (u32, u32), (out_w, out_h): (u32, u32)) -> Option<IconPixels> {
    struct Apartment;
    impl Drop for Apartment {
        fn drop(&mut self) {
            unsafe { RoUninitialize() };
        }
    }
    unsafe { RoInitialize(RO_INIT_MULTITHREADED) }.ok()?;
    let _apartment = Apartment;
    let decoder = crate::image_decode::decoder(bytes, Some(BitmapDecoder::PngDecoderId().ok()?)).ok()?;
    if decoder.PixelWidth().ok()? != width || decoder.PixelHeight().ok()? != height {
        return None;
    }
    let transform = BitmapTransform::new().ok()?;
    if (out_w, out_h) != (width, height) {
        transform.SetScaledWidth(out_w).ok()?;
        transform.SetScaledHeight(out_h).ok()?;
        transform.SetInterpolationMode(BitmapInterpolationMode::Fant).ok()?;
    }
    let bgra = decoder
        .GetPixelDataTransformedAsync(
            BitmapPixelFormat::Bgra8,
            BitmapAlphaMode::Premultiplied,
            &transform,
            ExifOrientationMode::IgnoreExifOrientation,
            ColorManagementMode::ColorManageToSRgb,
        )
        .ok()?
        .join()
        .ok()?
        .DetachPixelData()
        .ok()?
        .to_vec();
    (bgra.len() == (out_w * out_h * 4) as usize).then_some(IconPixels {
        width: out_w,
        height: out_h,
        bgra,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checks_square_dimensions_before_decoding() {
        let png = include_bytes!("../../tests/fixtures/plugins/media-icon.png");
        for (width, height, expected) in [
            (15_u32, 15_u32, None),
            (16, 16, Some(16)),
            (256, 256, Some(256)),
            (257, 257, None),
            (48, 47, None),
        ] {
            let mut header = png[..24].to_vec();
            header[16..20].copy_from_slice(&width.to_be_bytes());
            header[20..24].copy_from_slice(&height.to_be_bytes());
            assert_eq!(png_side(&header), expected);
        }
    }
}
