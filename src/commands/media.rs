//! What is playing, and play, pause, next and previous, through the system
//! media controls that Windows shows in its volume flyout.

use std::sync::{Arc, Mutex};

use windows::Graphics::Imaging::{
    BitmapAlphaMode, BitmapBounds, BitmapDecoder, BitmapInterpolationMode, BitmapPixelFormat, BitmapTransform,
    ColorManagementMode, ExifOrientationMode,
};
use windows::Media::Control::{
    GlobalSystemMediaTransportControlsSession as Session, GlobalSystemMediaTransportControlsSessionManager as Manager,
    GlobalSystemMediaTransportControlsSessionMediaProperties as Properties,
    GlobalSystemMediaTransportControlsSessionPlaybackStatus as Status,
};
use windows::Storage::Streams::{Buffer, DataReader, DataWriter, InMemoryRandomAccessStream, InputStreamOptions};

use crate::indexer::IconPixels;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Control {
    Play,
    Pause,
    Next,
    Previous,
}

#[derive(Debug, Clone, PartialEq)]
pub struct State {
    pub title: String,
    pub artist: String,
    /// The app that plays, such as "Spotify".
    pub app: String,
    pub playing: bool,
    /// Key into the icon map for the track's art, cropped to a square.
    pub art: Option<String>,
    /// The app sent its logo in place of art, as browsers do while the art
    /// loads and when a site has none.
    pub logo: bool,
}

impl Control {
    /// The button for media in this state: pause while playing, otherwise play.
    /// Setting a state, rather than flipping it, makes repeated presses safe to collapse.
    pub fn toggle(playing: bool) -> Self {
        if playing { Self::Pause } else { Self::Play }
    }
}

fn session() -> windows::core::Result<Session> {
    Manager::RequestAsync()?.join()?.GetCurrentSession()
}

/// `None` if nothing is playing or paused.
pub fn state() -> Option<State> {
    let session = session().ok()?;
    let properties = session.TryGetMediaPropertiesAsync().and_then(|op| op.join()).ok();
    let text = |value: windows::core::Result<windows::core::HSTRING>| value.map(|v| v.to_string()).unwrap_or_default();
    let (art, logo) = picture(properties.as_ref());
    Some(State {
        title: properties.as_ref().map(|p| text(p.Title())).unwrap_or_default(),
        artist: properties.as_ref().map(|p| text(p.Artist())).unwrap_or_default(),
        app: app_name(&text(session.SourceAppUserModelId())),
        playing: session
            .GetPlaybackInfo()
            .and_then(|info| info.PlaybackStatus())
            .is_ok_and(|status| status == Status::Playing),
        art,
        logo,
    })
}

/// The side of the decoded art, in pixels: sharp in the Now tile at 200%.
const ART: u32 = 96;
/// The largest thumbnail read, in bytes. Album art is far smaller.
const MAX_ENCODED: u32 = 8 << 20;

/// What a thumbnail turned out to be.
#[derive(Clone)]
enum Picture {
    Art(Arc<IconPixels>),
    Logo,
    /// Not an image Windows can decode.
    Unreadable,
}

/// The last thumbnail decoded and its key, so a read that finds the same image
/// does not decode it again.
static LAST_PICTURE: Mutex<Option<(String, Picture)>> = Mutex::new(None);

/// The art's key, which changes with the image itself, and whether the app sent
/// its logo instead. Browsers send their logo first and the artwork once it
/// loads, under the same title.
fn picture(properties: Option<&Properties>) -> (Option<String>, bool) {
    let Some(encoded) = properties.and_then(|properties| encoded(properties).ok()) else {
        return (None, false);
    };
    let key = format!("media:{:016x}", hash(&encoded));
    let mut last = LAST_PICTURE.lock().unwrap_or_else(|e| e.into_inner());
    let picture = match &*last {
        Some((old, picture)) if *old == key => picture.clone(),
        _ => {
            let picture = match decode(&encoded) {
                Ok(Some(pixels)) => Picture::Art(Arc::new(pixels)),
                Ok(None) => Picture::Logo,
                Err(_) => Picture::Unreadable,
            };
            *last = Some((key.clone(), picture.clone()));
            picture
        }
    };
    match picture {
        Picture::Art(_) => (Some(key), false),
        Picture::Logo => (None, true),
        Picture::Unreadable => (None, false),
    }
}

/// A dusk gradient in place of album art, for captures.
pub fn mock_art() -> Option<String> {
    let side = ART as usize;
    let bgra = (0..side * side)
        .flat_map(|i| {
            let (x, y) = ((i % side) as f32 / side as f32, (i / side) as f32 / side as f32);
            let t = (x + y) / 2.0;
            let mix = |a: f32, b: f32| (a + (b - a) * t) as u8;
            [mix(120.0, 160.0), mix(94.0, 40.0), mix(255.0, 70.0), 255]
        })
        .collect();
    let key = "media:mock".to_string();
    let pixels = IconPixels {
        width: ART,
        height: ART,
        bgra,
    };
    *LAST_PICTURE.lock().unwrap_or_else(|e| e.into_inner()) = Some((key.clone(), Picture::Art(Arc::new(pixels))));
    Some(key)
}

/// The pixels for the key `state` returned last.
pub fn art_pixels(key: &str) -> Option<Arc<IconPixels>> {
    let last = LAST_PICTURE.lock().unwrap_or_else(|e| e.into_inner());
    match last.as_ref()? {
        (old, Picture::Art(pixels)) if old == key => Some(pixels.clone()),
        _ => None,
    }
}

/// The thumbnail as the app encoded it, such as PNG or JPEG bytes.
fn encoded(properties: &Properties) -> windows::core::Result<Vec<u8>> {
    let stream = properties.Thumbnail()?.OpenReadAsync()?.join()?;
    let size = u32::try_from(stream.Size()?).unwrap_or(u32::MAX).min(MAX_ENCODED);
    let buffer = stream
        .ReadAsync(&Buffer::Create(size)?, size, InputStreamOptions::None)?
        .join()?;
    let mut bytes = vec![0; buffer.Length()? as usize];
    DataReader::FromBuffer(&buffer)?.ReadBytes(&mut bytes)?;
    if bytes.is_empty() {
        return Err(windows::core::Error::empty());
    }
    Ok(bytes)
}

/// FNV-1a, enough to tell one thumbnail from the next.
fn hash(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325, |hash, &byte| {
        (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3)
    })
}

/// Scales the image so its short side is `ART` pixels and crops the middle
/// square. Video thumbnails are wide; album art is square. `None` for a logo,
/// which browsers send while the art loads and when a site has none: its
/// corners are see-through, and art is opaque.
fn decode(bytes: &[u8]) -> windows::core::Result<Option<IconPixels>> {
    let stream = InMemoryRandomAccessStream::new()?;
    let writer = DataWriter::CreateDataWriter(&stream)?;
    writer.WriteBytes(bytes)?;
    writer.StoreAsync()?.join()?;
    writer.DetachStream()?;
    stream.Seek(0)?;
    let decoder = BitmapDecoder::CreateAsync(&stream)?.join()?;
    let (width, height) = (decoder.OrientedPixelWidth()?, decoder.OrientedPixelHeight()?);
    if width == 0 || height == 0 {
        return Err(windows::core::Error::empty());
    }
    let short = width.min(height);
    let scaled = |side: u32| (u64::from(side) * u64::from(ART)).div_ceil(u64::from(short)) as u32;
    let (scaled_width, scaled_height) = (scaled(width).max(ART), scaled(height).max(ART));
    let transform = BitmapTransform::new()?;
    transform.SetScaledWidth(scaled_width)?;
    transform.SetScaledHeight(scaled_height)?;
    transform.SetInterpolationMode(BitmapInterpolationMode::Fant)?;
    transform.SetBounds(BitmapBounds {
        X: (scaled_width - ART) / 2,
        Y: (scaled_height - ART) / 2,
        Width: ART,
        Height: ART,
    })?;
    let bgra = decoder
        .GetPixelDataTransformedAsync(
            BitmapPixelFormat::Bgra8,
            BitmapAlphaMode::Premultiplied,
            &transform,
            ExifOrientationMode::RespectExifOrientation,
            ColorManagementMode::ColorManageToSRgb,
        )?
        .join()?
        .DetachPixelData()?
        .to_vec();
    if bgra.len() != (ART * ART * 4) as usize {
        return Err(windows::core::Error::empty());
    }
    let side = ART as usize;
    let logo = [0, side - 1, side * (side - 1), side * side - 1]
        .iter()
        .all(|&pixel| bgra.get(pixel * 4 + 3).is_some_and(|&alpha| alpha < 128));
    Ok((!logo).then_some(IconPixels {
        width: ART,
        height: ART,
        bgra,
    }))
}

pub fn control(control: Control) -> Result<(), String> {
    let session = session().map_err(|_| "Nothing is playing.".to_string())?;
    let playing = || {
        session
            .GetPlaybackInfo()
            .and_then(|info| info.PlaybackStatus())
            .is_ok_and(|status| status == Status::Playing)
    };
    let target = match control {
        Control::Play => Some(true),
        Control::Pause => Some(false),
        Control::Next | Control::Previous => None,
    };
    if target == Some(playing()) {
        return Ok(());
    }
    let request = match control {
        Control::Play => session.TryPlayAsync(),
        Control::Pause => session.TryPauseAsync(),
        Control::Next => session.TrySkipNextAsync(),
        Control::Previous => session.TrySkipPreviousAsync(),
    };
    match request.and_then(|op| op.join()) {
        Ok(true) => {
            // Browsers report the new state a moment later. Wait for it, so the
            // launcher reads it and the next press asks for the right thing.
            if let Some(target) = target {
                for _ in 0..30 {
                    if playing() == target {
                        break;
                    }
                    std::thread::sleep(std::time::Duration::from_millis(50));
                }
            }
            Ok(())
        }
        Ok(false) => Err("The app that is playing did not accept the request.".into()),
        Err(error) => Err(error.message()),
    }
}

/// "Spotify.exe" → "Spotify"; "Microsoft.ZuneMusic_8wekyb3d8bbwe!Microsoft.ZuneMusic" → "ZuneMusic".
/// Installed web apps are named for their site, and a browser profile for its browser.
fn app_name(id: &str) -> String {
    if let Some(site) = web_app(id) {
        return site;
    }
    // Chromium browsers add a profile hash: "Helium.ZGMTV6DRHIA4UHG6MSLPBAMRT4".
    if let Some((browser, profile)) = id.split_once('.')
        && profile.len() >= 16
        && profile.bytes().all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
    {
        return browser.to_string();
    }
    // Many Store apps call their entry just "App"; the package has the name.
    let id = id
        .strip_suffix("!App")
        .map_or(id, |package| package.split('_').next().unwrap_or(package));
    let base = id.rsplit(['!', '\\']).next().unwrap_or(id);
    let base = base
        .strip_suffix(".exe")
        .or_else(|| base.strip_suffix(".EXE"))
        .unwrap_or(base);
    let base = base.rsplit('.').next().unwrap_or(base);
    match base.to_lowercase().as_str() {
        "msedge" => "Microsoft Edge".into(),
        "chrome" => "Google Chrome".into(),
        _ => base.to_string(),
    }
}

/// "open.spotify.com-D55111A4_nwqr74yvdh6rj!App" → "Spotify".
fn web_app(id: &str) -> Option<String> {
    let (package, entry) = id.split_once('!')?;
    if entry != "App" {
        return None;
    }
    let name = package.split('_').next()?;
    // Only a web app's package ends in a hash of its address.
    let (host, hash) = name.rsplit_once('-')?;
    if hash.len() != 8 || !hash.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let mut labels: Vec<&str> = host.split('.').collect();
    if labels.len() < 2 {
        return None;
    }
    labels.pop();
    let site = labels.last()?;
    let mut chars = site.chars();
    let first = chars.next()?;
    Some(first.to_uppercase().chain(chars).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_apps_from_their_ids() {
        assert_eq!(app_name("Spotify.exe"), "Spotify");
        assert_eq!(
            app_name("Microsoft.ZuneMusic_8wekyb3d8bbwe!Microsoft.ZuneMusic"),
            "ZuneMusic"
        );
        assert_eq!(app_name("MSEdge"), "Microsoft Edge");
        assert_eq!(app_name(r"C:\Apps\helium.exe"), "helium");
        assert_eq!(app_name("open.spotify.com-D55111A4_nwqr74yvdh6rj!App"), "Spotify");
        assert_eq!(app_name("www.netflix.com-AB12CD34_abcdefghijk01!App"), "Netflix");
        assert_eq!(app_name("AppleInc.AppleMusicWin_nzyj5cx40ttqa!App"), "AppleMusicWin");
        assert_eq!(app_name("Helium.ZGMTV6DRHIA4UHG6MSLPBAMRT4"), "Helium");
    }
}
