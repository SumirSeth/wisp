use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use windows::Win32::Foundation::{HWND, LPARAM, RECT, WPARAM};

use windows::Win32::Graphics::Direct2D::Common::D2D1_COLOR_F;

/// The accent when Windows has none to give, for the light and dark themes.
const FALLBACK_ACCENT: (u32, u32) = (0x73559C, 0xB9A2DA);

/// The highlight color chosen in Settings, or `NO_HIGHLIGHT` for Windows' accent.
static HIGHLIGHT: AtomicU32 = AtomicU32::new(NO_HIGHLIGHT);
const NO_HIGHLIGHT: u32 = u32::MAX;

/// Sets the highlight color every palette made after this uses, as `0xRRGGBB`.
/// `None` follows the Windows accent color.
pub fn set_highlight(rgb: Option<u32>) {
    HIGHLIGHT.store(rgb.unwrap_or(NO_HIGHLIGHT), Ordering::Relaxed);
}

/// How much of the acrylic or mica backdrop shows through, 0 to 100.
static TRANSPARENCY: AtomicU32 = AtomicU32::new(DEFAULT_TRANSPARENCY);
pub const DEFAULT_TRANSPARENCY: u32 = 75;
/// Gives each theme its usual fill: 40% light, 30% dark.
const USUAL_TRANSPARENCY: u32 = 60;

/// Sets the transparency every palette made after this uses, 0 to 100.
pub fn set_transparency(percent: u32) {
    TRANSPARENCY.store(percent.min(100), Ordering::Relaxed);
}

fn transparency() -> u32 {
    TRANSPARENCY.load(Ordering::Relaxed)
}

/// The fill's opacity over the backdrop: opaque at 0, the theme's own `usual`
/// opacity at the default, and the bare backdrop at 100.
fn fill_alpha(usual: f32, percent: u32) -> f32 {
    let (t, default) = (percent.min(100) as f32, USUAL_TRANSPARENCY as f32);
    if t <= default {
        1.0 + (usual - 1.0) * t / default
    } else {
        usual * (100.0 - t) / (100.0 - default)
    }
}

fn highlight() -> Option<u32> {
    let rgb = HIGHLIGHT.load(Ordering::Relaxed);
    (rgb != NO_HIGHLIGHT).then_some(rgb)
}

/// The highlight for `dark`: a chosen color is lifted toward white in the dark
/// theme, as Windows lifts its own accent, so text in it stays readable.
fn accent_for(dark: bool) -> u32 {
    configured_accent(dark, highlight())
}

fn configured_accent(dark: bool, highlight: Option<u32>) -> u32 {
    match highlight {
        Some(rgb) if dark => mix(rgb, 0xFFFFFF, 0.4),
        Some(rgb) => rgb,
        None => system_accent(dark).unwrap_or(if dark { FALLBACK_ACCENT.1 } else { FALLBACK_ACCENT.0 }),
    }
}

/// `a` moved toward `b` by `t`, channel by channel.
fn mix(a: u32, b: u32, t: f32) -> u32 {
    let channel = |shift: u32| {
        let (x, y) = (((a >> shift) & 0xFF) as f32, ((b >> shift) & 0xFF) as f32);
        ((x + (y - x) * t).round() as u32) << shift
    };
    channel(16) | channel(8) | channel(0)
}

fn rgba(hex: u32, a: f32) -> D2D1_COLOR_F {
    D2D1_COLOR_F {
        r: ((hex >> 16) & 0xFF) as f32 / 255.0,
        g: ((hex >> 8) & 0xFF) as f32 / 255.0,
        b: (hex & 0xFF) as f32 / 255.0,
        a,
    }
}

/// Colors as they appear on the 8-bit, premultiplied render target.
pub fn visible_color_changed(a: D2D1_COLOR_F, b: D2D1_COLOR_F) -> bool {
    let packed = |c: D2D1_COLOR_F| [c.r * c.a, c.g * c.a, c.b * c.a, c.a].map(|v| (v * 255.0).round() as u8);
    packed(a) != packed(b)
}

fn rim_opacity(text: D2D1_COLOR_F) -> f32 {
    1.0 - 0.64 * ((text.r - 0.1) / 0.85).clamp(0.0, 1.0)
}

fn luminance(color: D2D1_COLOR_F) -> f32 {
    let linear = |c: f32| {
        if c <= 0.04045 {
            c / 12.92
        } else {
            ((c + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * linear(color.r) + 0.7152 * linear(color.g) + 0.0722 * linear(color.b)
}

fn contrast(a: f32, b: f32) -> f32 {
    (a.max(b) + 0.05) / (a.min(b) + 0.05)
}

/// The contrast the dock's text keeps over what shows through it, on
/// screen: 3 with an opaque fill, easing to 2 at full transparency, so each
/// step of the slider still shows more of the backdrop.
fn text_contrast(percent: u32) -> f32 {
    // DWM's acrylic shows a little darker than the colors behind it, so the
    // fit aims a little higher than the screen needs.
    const MARGIN: f32 = 1.15;
    MARGIN * (3.0 - percent.min(100) as f32 / 100.0)
}

/// The contrast the launcher's text keeps at any transparency, WCAG's for
/// body text: unlike the dock's few marks, its results are there to be read.
const LAUNCHER_CONTRAST: f32 = 4.5;

/// Quieter text, such as the date, keeps about three quarters as much
/// while the fill is fitted.
const SUBTEXT_SHARE: f32 = 0.73;
/// Quieter inks then move toward the text color until they reach 3:1 on
/// screen: small grey text needs more than the fill alone gives, and a
/// darker ink costs the glass nothing.
const QUIET_INK_CONTRAST: f32 = 3.0 * 1.15;

/// `top` at its own opacity over the opaque `below`, as one opaque color.
fn flatten(top: D2D1_COLOR_F, below: D2D1_COLOR_F) -> D2D1_COLOR_F {
    let mix = |t: f32, b: f32| t * top.a + b * (1.0 - top.a);
    D2D1_COLOR_F {
        r: mix(top.r, below.r),
        g: mix(top.g, below.g),
        b: mix(top.b, below.b),
        a: 1.0,
    }
}

/// Whether `palette`'s text keeps contrast `text` (and its subtext the
/// matching share) over the backdrop color `behind` with the fill at `alpha`.
fn readable(palette: &Palette, behind: D2D1_COLOR_F, alpha: f32, text: f32) -> bool {
    let surface = flatten(
        D2D1_COLOR_F {
            a: alpha,
            ..palette.background
        },
        behind,
    );
    let lum = luminance(surface);
    contrast(luminance(flatten(palette.text, surface)), lum) >= text
        && contrast(luminance(flatten(palette.subtext, surface)), lum) >= text * SUBTEXT_SHARE
}

/// `ink` moved toward `text` just far enough to keep `target` over the
/// opaque `surface`, or `text` itself when nothing less does.
fn toward_text(ink: D2D1_COLOR_F, text: D2D1_COLOR_F, surface: D2D1_COLOR_F, target: f32) -> D2D1_COLOR_F {
    let lum = luminance(surface);
    let lerp = |a: f32, b: f32, t: f32| a + (b - a) * t;
    (0..=10)
        .map(|step| {
            let t = step as f32 / 10.0;
            D2D1_COLOR_F {
                r: lerp(ink.r, text.r, t),
                g: lerp(ink.g, text.g, t),
                b: lerp(ink.b, text.b, t),
                a: lerp(ink.a, text.a, t),
            }
        })
        .find(|candidate| contrast(luminance(flatten(*candidate, surface)), lum) >= target)
        .unwrap_or(text)
}

/// Reads the screen behind a hidden surface on a thread, so the surface
/// shows meanwhile, and keeps the latest reading for its window to take.
#[derive(Default)]
pub struct BehindReader {
    asked: u64,
    work: Option<Arc<(Mutex<ReadWork>, Condvar)>>,
}

#[derive(Default)]
struct ReadWork {
    asked: u64,
    pending: Option<ReadRequest>,
    ready: Option<Reading>,
    stopped: bool,
    busy: bool,
    spare: Behind,
}

impl ReadWork {
    fn keep_buffer(&mut self, mut behind: Behind) {
        if behind.0.capacity() > self.spare.0.capacity() {
            behind.0.clear();
            self.spare = behind;
        }
    }

    fn clear_ready(&mut self) {
        if let Some(behind) = self.ready.take().and_then(|reading| reading.behind) {
            self.keep_buffer(behind);
        }
    }
}

struct ReadRequest {
    asked: u64,
    rects: [Option<RECT>; 4],
    edge: Option<EdgeBand>,
    hwnd: isize,
    msg: u32,
}

/// One reading of the screen, with either part optional.
struct Reading {
    asked: u64,
    behind: Option<Behind>,
    edge: Option<EdgeLight>,
}

/// The light read along the dock's inner edge, and whether any window sat
/// there to give it: with none, only the wallpaper shows, which never leaks.
#[derive(Clone, Copy)]
pub struct EdgeLight {
    pub leak: Leak,
    pub covered: bool,
}

/// Where the dock's inner edge looks: the band just past it, and whether
/// that band runs down the screen rather than across.
#[derive(Clone, Copy, PartialEq)]
pub struct EdgeBand {
    pub rect: windows::Win32::Foundation::RECT,
    pub vertical: bool,
    /// Whether the band's first pixels, top or left, lie nearest the dock.
    pub near_first: bool,
    /// The distance in physical pixels before clipping at the monitor.
    pub reach: i32,
}

impl BehindReader {
    /// Reads a surface while it is out of the way and posts `msg` when ready.
    pub fn read(&mut self, rect: RECT, hwnd: HWND, msg: u32) {
        self.read_all([Some(rect), None, None, None], None, hwnd, msg);
    }

    /// Reads several rectangles as one backdrop, and the edge when given.
    /// An empty set of rectangles reads only the edge.
    pub fn read_all(&mut self, rects: [Option<RECT>; 4], edge: Option<EdgeBand>, hwnd: HWND, msg: u32) {
        let (lock, wake) = &**self.work.get_or_insert_with(|| {
            let work = Arc::new((Mutex::new(ReadWork::default()), Condvar::new()));
            let reader = work.clone();
            std::thread::spawn(move || Self::run(&reader));
            work
        });
        self.asked += 1;
        let mut work = lock.lock().unwrap_or_else(|e| e.into_inner());
        work.asked = self.asked;
        work.clear_ready();
        work.pending = Some(ReadRequest {
            asked: self.asked,
            rects,
            edge,
            hwnd: hwnd.0 as isize,
            msg,
        });
        wake.notify_one();
    }

    fn run((lock, wake): &(Mutex<ReadWork>, Condvar)) {
        let mut sampler = ScreenSampler::default();
        let mut work = lock.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            work = wake
                .wait_while(work, |work| !work.stopped && work.pending.is_none())
                .unwrap_or_else(|e| e.into_inner());
            if work.stopped {
                return;
            }
            let Some(request) = work.pending.take() else { continue };
            work.busy = true;
            let mut colors = std::mem::take(&mut work.spare);
            drop(work);
            colors.0.clear();

            let obsolete = || {
                let work = lock.lock().unwrap_or_else(|e| e.into_inner());
                work.stopped || work.asked != request.asked
            };
            // Every read uses the same edge capture, before any fill work.
            let edge = request.edge.filter(|_| !obsolete()).and_then(|band| sampler.edge(band));
            for rect in request.rects.into_iter().flatten() {
                if obsolete() {
                    break;
                }
                sampler.backdrop(rect, &mut colors);
            }

            work = lock.lock().unwrap_or_else(|e| e.into_inner());
            work.busy = false;
            if work.stopped || work.asked != request.asked {
                work.keep_buffer(colors);
                continue;
            }
            let behind = if colors.0.is_empty() {
                work.keep_buffer(colors);
                None
            } else {
                Some(colors)
            };
            work.ready = Some(Reading {
                asked: request.asked,
                behind,
                edge,
            });
            unsafe {
                if windows::Win32::UI::WindowsAndMessaging::PostMessageW(
                    Some(HWND(request.hwnd as *mut _)),
                    request.msg,
                    WPARAM(0),
                    LPARAM(0),
                )
                .is_err()
                {
                    work.clear_ready();
                }
            }
        }
    }

    pub fn busy(&self) -> bool {
        self.work.as_ref().is_some_and(|work| {
            let work = work.0.lock().unwrap_or_else(|e| e.into_inner());
            work.busy || work.pending.is_some() || work.ready.is_some()
        })
    }

    pub fn recycle(&self, behind: Behind) {
        if let Some((lock, _)) = self.work.as_deref() {
            lock.lock().unwrap_or_else(|e| e.into_inner()).keep_buffer(behind);
        }
    }

    pub fn cancel(&mut self) {
        if let Some((lock, _)) = self.work.as_deref() {
            let mut work = lock.lock().unwrap_or_else(|e| e.into_inner());
            self.asked += 1;
            work.asked = self.asked;
            work.pending = None;
            work.clear_ready();
        }
    }

    pub fn take(&mut self) -> Option<Behind> {
        self.take_with_edge().and_then(|(behind, _)| behind)
    }

    pub fn take_with_edge(&mut self) -> Option<(Option<Behind>, Option<EdgeLight>)> {
        let reading = self
            .work
            .as_ref()?
            .0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .ready
            .take()?;
        (reading.asked == self.asked).then_some((reading.behind, reading.edge))
    }
}

impl Drop for BehindReader {
    fn drop(&mut self) {
        if let Some((lock, wake)) = self.work.as_deref() {
            lock.lock().unwrap_or_else(|e| e.into_inner()).stopped = true;
            wake.notify_one();
        }
    }
}

/// How many stretches along the dock's edge a leak tells apart.
pub const LEAK_STRETCHES: usize = 16;

/// Light from something bright just past the dock's inner edge, spilling a
/// little way onto its glass: a color and a strength for each stretch along
/// that edge. Only bright things leak; the wallpaper's blue does not.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Leak(pub [[f32; 4]; LEAK_STRETCHES]);

impl Leak {
    /// How strongly the brightest light covers the glass at its edge.
    const MOST: f32 = 0.6;
    /// How much of the light is left at the far side of the dock.
    const FAR: f32 = 0.18;

    /// Number of sampling cells away from the dock.
    const DEPTH: usize = 6;
    /// How far past the dock's edge light still reaches it, in pixels at 96 DPI.
    pub const REACH: i32 = 200;

    /// The leak from RGB samples and their distance-weighted coverage.
    fn of(steps: &[[(u32, f32); LEAK_STRETCHES]; Self::DEPTH]) -> Self {
        let mut leak = Self::default();
        for row in steps {
            for (stretch, &(pixel, weight)) in leak.0.iter_mut().zip(row) {
                if weight == 0.0 {
                    continue;
                }
                let color = rgba(pixel, 1.0);
                // Halfway between the strongest channel and luminance, so a
                // saturated red or blue glows softer than white of the same
                // value, as it looks to the eye.
                let glow = (color.r.max(color.g).max(color.b) + luminance(color)) / 2.0;
                let t = ((glow - 0.25) / 0.6).clamp(0.0, 1.0);
                let strength = t * t * (3.0 - 2.0 * t) * Self::MOST * weight;
                if strength > stretch[3] {
                    *stretch = [color.r, color.g, color.b, strength];
                }
            }
        }
        leak
    }

    /// Compares the rendered light at the inner edge, where its changes
    /// are most apparent. Invisible steps in a reading need no fade.
    pub fn differs(&self, other: &Leak) -> bool {
        self.0
            .iter()
            .zip(other.0)
            .any(|(&a, b)| leak_pixel(a, 1.0) != leak_pixel(b, 1.0))
    }

    /// This leak with every strength times `by`.
    pub fn scaled(&self, by: f32) -> Leak {
        let mut leak = *self;
        for stretch in &mut leak.0 {
            stretch[3] *= by;
        }
        leak
    }

    pub fn is_none(&self) -> bool {
        self.0.iter().all(|stretch| stretch[3] <= 0.0)
    }

    /// Premultiplied BGRA pixels, `LEAK_STRETCHES` wide and `rows` deep,
    /// the first row at the edge the light comes from.
    pub fn pixels(&self, rows: &mut [[u32; LEAK_STRETCHES]]) {
        let last = (rows.len().max(2) - 1) as f32;
        for (row, pixels) in rows.iter_mut().enumerate() {
            let reach = 1.0 - (1.0 - Self::FAR) * row as f32 / last;
            for (pixel, color) in pixels.iter_mut().zip(self.0) {
                *pixel = leak_pixel(color, reach);
            }
        }
    }
}

fn leak_pixel([r, g, b, strength]: [f32; 4], reach: f32) -> u32 {
    let a = strength * reach;
    let byte = |c: f32| (c * a * 255.0).round() as u32;
    ((a * 255.0).round() as u32) << 24 | byte(r) << 16 | byte(g) << 8 | byte(b)
}

/// What can fade from one look to the next.
pub trait Blend: Copy + PartialEq {
    fn between(from: &Self, to: &Self, t: f32) -> Self;
}

impl Blend for Palette {
    fn between(from: &Self, to: &Self, t: f32) -> Self {
        Palette::between(from, to, t)
    }
}

impl Blend for Leak {
    fn between(from: &Self, to: &Self, t: f32) -> Self {
        let t = t.clamp(0.0, 1.0);
        let mut leak = *to;
        for ((out, a), b) in leak.0.iter_mut().zip(from.0).zip(to.0) {
            // A light that comes or goes keeps its color and only fades.
            let color = if a[3] <= 0.0 {
                b
            } else if b[3] <= 0.0 {
                a
            } else {
                [
                    a[0] + (b[0] - a[0]) * t,
                    a[1] + (b[1] - a[1]) * t,
                    a[2] + (b[2] - a[2]) * t,
                    0.0,
                ]
            };
            *out = [color[0], color[1], color[2], a[3] + (b[3] - a[3]) * t];
        }
        leak
    }
}

impl<A: Blend, B: Blend> Blend for (A, B) {
    fn between(from: &Self, to: &Self, t: f32) -> Self {
        (A::between(&from.0, &to.0, t), B::between(&from.1, &to.1, t))
    }
}

/// How surfaces fit their fill: `off`, `floor` (any backdrop) or `auto`
/// (what was read behind them), from WISP_CONTRAST. Read once.
pub fn contrast_mode() -> &'static str {
    static MODE: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    MODE.get_or_init(|| std::env::var("WISP_CONTRAST").unwrap_or_else(|_| "auto".into()))
}

/// The settled dock palette and its material, for the launcher to wear too.
static DOCK_GLASS: std::sync::Mutex<Option<(MaterialKey, Palette)>> = std::sync::Mutex::new(None);
/// The window, and its message, told when the dock's glass changes.
static GLASS_FOLLOWER: std::sync::Mutex<Option<(isize, u32)>> = std::sync::Mutex::new(None);

pub fn dock_glass_changed(glass: Option<(MaterialKey, Palette)>) {
    let mut current = DOCK_GLASS.lock().unwrap_or_else(|e| e.into_inner());
    let changed = match (*current, glass) {
        (Some((old_key, old)), Some((key, palette))) => old_key != key || !old.close_to(&palette),
        (None, None) => false,
        _ => true,
    };
    *current = glass;
    drop(current);
    if !changed {
        return;
    }
    let mut follower = GLASS_FOLLOWER.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((hwnd, msg)) = *follower {
        unsafe {
            let _ = windows::Win32::UI::WindowsAndMessaging::PostMessageW(
                Some(windows::Win32::Foundation::HWND(hwnd as *mut _)),
                msg,
                windows::Win32::Foundation::WPARAM(0),
                windows::Win32::Foundation::LPARAM(0),
            );
        }
    }
    if glass.is_none() {
        *follower = None;
    }
}

pub fn dock_palette(material: MaterialKey) -> Option<Palette> {
    let (key, palette) = (*DOCK_GLASS.lock().unwrap_or_else(|e| e.into_inner()))?;
    (key == material).then_some(palette)
}

/// `glass` made solid enough for the launcher over `behind`.
pub fn launcher_palette(glass: &Palette, material: MaterialKey, behind: &Behind) -> Palette {
    if material.adaptive_glass() && contrast_mode() == "auto" {
        glass.with_readable_fill(behind)
    } else {
        *glass
    }
}

/// Posts `msg` to `hwnd` whenever the dock's glass changes.
pub fn follow_dock_glass(hwnd: windows::Win32::Foundation::HWND, msg: u32) {
    *GLASS_FOLLOWER.lock().unwrap_or_else(|e| e.into_inner()) = Some((hwnd.0 as isize, msg));
}

/// Whether the dusk glass suits `behind` better than the light one.
fn dusk_suits(behind: &Behind, was_dusk: bool) -> bool {
    // Light glass over a darker backdrop fogs it: the text may still read,
    // but the glass turns a milky tint of what is behind. So dusk is worn
    // where most of the backdrop, `MOST`, sits below a mid tone; the fill
    // is then fitted to the backdrop's brightest parts as usual. A backdrop
    // near the line keeps the glass it has, so it does not flip back and forth.
    const MOST: f32 = 0.6;
    let mid_tone = if was_dusk { 0.36 } else { 0.3 };
    behind.share(MOST, |rgb| luminance(rgba(rgb, 1.0))).0 < mid_tone
}

/// The light theme's glass for dark backdrops: a smoky grey with light text,
/// lighter than the dark theme's. It keeps the light blur beneath, so moving
/// between the two glasses changes only the fill and inks, which fade.
pub fn dusk(light: &Palette) -> Palette {
    let rgb = 0x4A4953;
    let mut palette = Palette::new(true, true);
    palette.background = rgba(rgb, light.background.a);
    palette.background_solid = rgba(mix(rgb, 0x1F1E24, 0.5), 1.0);
    palette.acrylic_tint = light.acrylic_tint;
    palette.update_match_text();
    palette
}

/// A fade from one palette to the next, so a surface whose glass changes
/// eases into it instead of jumping.
pub struct Fade<T> {
    from: T,
    to: T,
    start: std::time::Instant,
}

/// The fade between a surface's glasses.
pub type GlassFade = Fade<Palette>;

impl<T: Blend> Fade<T> {
    const MS: f32 = 288.0;

    pub fn new(from: T, to: T) -> Self {
        Self {
            from,
            to,
            start: std::time::Instant::now(),
        }
    }

    /// The look the fade ends on.
    pub fn to(&self) -> &T {
        &self.to
    }

    /// The look to draw at `at`, and whether the fade has finished.
    pub fn at(&self, at: std::time::Instant) -> (T, bool) {
        let t = (at.saturating_duration_since(self.start).as_secs_f32() * 1000.0 / Self::MS).min(1.0);
        if t >= 1.0 {
            // The exact end, so a hairline fading out is gone, not clear.
            return (self.to, true);
        }
        let eased = t * t * (3.0 - 2.0 * t);
        (T::between(&self.from, &self.to, eased), false)
    }
}

/// `base` fitted to `behind`, as `contrast_mode` asks.
pub fn fitted(base: &Palette, behind: &Behind, material: MaterialKey, was_dusk: bool) -> Palette {
    match contrast_mode() {
        "off" => *base,
        "floor" => base.over(&Behind::any()),
        _ if !material.0 && material.adaptive_glass() && dusk_suits(behind, was_dusk) => dusk(base).over(behind),
        _ => base.over(behind),
    }
}

/// The least fill opacity that keeps `palette` readable over the color
/// `behind`, or 1 when even an opaque fill cannot.
fn fill_floor(palette: &Palette, behind: D2D1_COLOR_F, text: f32, from: f32) -> f32 {
    if readable(palette, behind, from, text) {
        return from;
    }
    let (mut low, mut high) = (from, 1.0);
    for _ in 0..16 {
        let mid = (low + high) / 2.0;
        if readable(palette, behind, mid, text) {
            high = mid
        } else {
            low = mid
        }
    }
    high
}

/// The colors that show behind a surface, with how often each shows.
/// Saturated colors mix with the fill darker than a grey of the same
/// luminance, so the fill is fitted to the colors themselves.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Behind(Vec<(u32, u64)>);

impl Behind {
    /// The share of the backdrop the fill must suit. The rest, such as a
    /// small bright icon on the wallpaper, does not thicken the whole fill.
    const SHARE: f32 = 0.9;

    /// Any backdrop at all: black and white are the worst a fill meets.
    pub fn any() -> Self {
        Self(vec![(0x000000, 1), (0xFFFFFF, 1)])
    }

    /// Counts colors in sorted order. A strip's samples together have the
    /// weight of its physical area, even when its sample grid was capped.
    fn add_samples(&mut self, pixels: &mut [u32], area: u64) {
        pixels.sort_unstable();
        let total = pixels.len() as u64;
        let mut seen = 0;
        for run in pixels.chunk_by(|a, b| a == b) {
            let next = seen + run.len() as u64;
            let weight = next * area / total - seen * area / total;
            self.0.push((run[0], weight));
            seen = next;
        }
    }

    #[cfg(test)]
    pub fn of(pixels: impl IntoIterator<Item = u32>) -> Self {
        let mut pixels: Vec<_> = pixels.into_iter().map(|rgb| rgb & 0xFF_FFFF).collect();
        let mut behind = Self::default();
        let area = pixels.len() as u64;
        behind.add_samples(&mut pixels, area);
        behind
    }

    /// Whether most of the backdrop matches `blends`.
    fn mostly(&self, blends: impl Fn(u32) -> bool) -> bool {
        let total: u64 = self.0.iter().map(|&(_, count)| count).sum();
        let matching: u64 = self
            .0
            .iter()
            .filter(|&&(rgb, _)| blends(rgb))
            .map(|&(_, count)| count)
            .sum();
        total > 0 && matching * 2 >= total
    }

    /// The least fill that suits `SHARE` of the backdrop, given the fill
    /// each color needs, and the color that decided it.
    fn floor(&self, need: impl Fn(u32) -> f32) -> (f32, Option<u32>) {
        self.share(Self::SHARE, need)
    }

    /// The value of `of` that `share` of the backdrop stays at or under,
    /// and the color it belongs to.
    fn share(&self, share: f32, of: impl Fn(u32) -> f32) -> (f32, Option<u32>) {
        let need = of;
        let mut needs: Vec<(f32, u64, u32)> = self.0.iter().map(|&(rgb, count)| (need(rgb), count, rgb)).collect();
        needs.sort_by(|a, b| a.0.total_cmp(&b.0));
        let total: u64 = needs.iter().map(|&(_, count, _)| count).sum();
        let enough = (total as f32 * share).ceil() as u64;
        let mut seen = 0;
        for (fill, count, rgb) in needs {
            seen += count;
            if seen >= enough {
                return (fill, Some(rgb));
            }
        }
        (0.0, None)
    }
}

impl Palette {
    /// The most opacity fitting may add to the fill the slider gives.
    const MOST_ADDED: f32 = 0.35;

    /// Keeps the dock's colors, raising the fill's opacity as far as the
    /// text needs. The quieter inks move toward the text where that leaves
    /// them faint: a fill thick enough for them would hardly be glass.
    fn with_readable_fill(mut self, behind: &Behind) -> Self {
        if self.background.a >= 1.0 {
            return self;
        }
        let text = Palette {
            subtext: self.text,
            ..self
        };
        let (floor, decided_by) =
            behind.floor(|rgb| fill_floor(&text, rgba(rgb, 1.0), LAUNCHER_CONTRAST, self.background.a));
        self.background.a = self.background.a.max(floor);
        if let Some(rgb) = decided_by {
            self.brighten_inks(rgb);
            let surface = flatten(self.background, rgba(rgb, 1.0));
            self.match_text = toward_text(self.match_text, self.text, surface, QUIET_INK_CONTRAST);
        }
        self
    }

    /// Moves the quieter inks toward the text color where they are faint
    /// over `rgb`, as Apple's vibrant labels follow what is behind them.
    fn brighten_inks(&mut self, rgb: u32) {
        let surface = flatten(self.background, rgba(rgb, 1.0));
        for ink in [
            &mut self.subtext,
            &mut self.placeholder,
            &mut self.icon,
            &mut self.indicator,
        ] {
            *ink = toward_text(*ink, self.text, surface, QUIET_INK_CONTRAST);
        }
    }

    /// This palette with its fill thickened just enough that text stays
    /// readable over most of `behind`. An opaque fill is left as it is.
    pub fn over(&self, behind: &Behind) -> Palette {
        let mut palette = *self;
        let text = text_contrast(transparency());
        let (floor, decided_by) = behind.floor(|rgb| fill_floor(self, rgba(rgb, 1.0), text, 0.0));
        if self.background.a < 1.0 {
            // Like Apple's dimming under clear glass, it adds at most a light
            // layer, so a see-through setting stays see-through.
            palette.background.a = self.background.a.max(floor.min(self.background.a + Self::MOST_ADDED));
        }
        // The capped fill can still leave the quieter inks faint.
        if let Some(rgb) = decided_by {
            palette.brighten_inks(rgb);
        }
        palette.edge = palette.edge_over(behind);
        palette
    }

    /// The hairline the surface needs over `behind`, if most of the backdrop
    /// is so close to the surface that its edge would disappear.
    fn edge_over(&self, behind: &Behind) -> Option<D2D1_COLOR_F> {
        const BLENDS: f32 = 1.35;
        let surface = |rgb: u32| {
            let below = rgba(rgb, 1.0);
            luminance(flatten(self.background, below))
        };
        let blends = |rgb: u32| contrast(surface(rgb), luminance(rgba(rgb, 1.0))) < BLENDS;
        if !behind.mostly(blends) {
            return None;
        }
        // Light surfaces get a dark line, dark ones a light line.
        let light = behind
            .0
            .iter()
            .max_by_key(|&&(_, count)| count)
            .is_some_and(|&(rgb, _)| surface(rgb) > 0.3);
        Some(if light {
            rgba(0x000000, 0.16)
        } else {
            rgba(0xFFFFFF, 0.18)
        })
    }
}

/// The visible window frames that can light the edge band.
fn edge_windows(band: RECT, windows: &mut Vec<RECT>) {
    use windows::Win32::Graphics::Dwm::*;
    use windows::Win32::UI::WindowsAndMessaging::*;
    use windows::core::BOOL;

    unsafe extern "system" fn visit(hwnd: HWND, data: LPARAM) -> BOOL {
        let (band, windows) = unsafe { &mut *(data.0 as *mut (RECT, &mut Vec<RECT>)) };
        let mut bounds = RECT::default();
        let mut overlap = RECT::default();
        unsafe {
            if !IsWindowVisible(hwnd).as_bool()
                || IsIconic(hwnd).as_bool()
                || GetWindowRect(hwnd, &mut bounds).is_err()
                || !windows::Win32::Graphics::Gdi::IntersectRect(&mut overlap, &bounds, band).as_bool()
            {
                return BOOL(1);
            }
            let mut pid = 0;
            GetWindowThreadProcessId(hwnd, Some(&mut pid));
            let mut class = [0u16; 16];
            let len = GetClassNameW(hwnd, &mut class) as usize;
            if stands_in_for_wallpaper(hwnd) {
                return BOOL(0);
            }
            if pid == std::process::id()
                || ["Progman", "WorkerW", "Shell_TrayWnd", "Shell_SecondaryTrayWnd"]
                    .iter()
                    .any(|name| name.encode_utf16().eq(class[..len].iter().copied()))
                || !casts_light(hwnd)
            {
                return BOOL(1);
            }
            let mut cloaked = 0u32;
            let _ = DwmGetWindowAttribute(hwnd, DWMWA_CLOAKED, (&raw mut cloaked).cast(), 4);
            if cloaked != 0 {
                return BOOL(1);
            }
            let _ = DwmGetWindowAttribute(
                hwnd,
                DWMWA_EXTENDED_FRAME_BOUNDS,
                (&raw mut bounds).cast(),
                size_of::<RECT>() as u32,
            );
            if windows::Win32::Graphics::Gdi::IntersectRect(&mut overlap, &bounds, band).as_bool() {
                if overlap == *band {
                    windows.clear();
                    windows.push(overlap);
                    return BOOL(0);
                }
                windows.push(overlap);
            }
        }
        BOOL(1)
    }

    windows.clear();
    let mut found = (band, windows);
    unsafe {
        let _ = EnumWindows(Some(visit), LPARAM(&raw mut found as isize));
    }
}

/// Whether a window shows anything of its own. Overlays such as NVIDIA's
/// cover the whole screen while fully clear, and tool windows (glow frames,
/// tooltips, popups) come and go around real windows: counting them would
/// light the dock from whatever lies beneath them, wherever it is.
fn casts_light(hwnd: HWND) -> bool {
    use windows::Win32::UI::WindowsAndMessaging::*;
    unsafe {
        let ex = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32;
        if ex & (WS_EX_TOOLWINDOW.0 | WS_EX_TRANSPARENT.0) != 0 {
            return false;
        }
        if ex & WS_EX_LAYERED.0 != 0 {
            let (mut alpha, mut flags) = (255u8, LAYERED_WINDOW_ATTRIBUTES_FLAGS(0));
            if GetLayeredWindowAttributes(hwnd, None, Some(&mut alpha), Some(&mut flags)).is_ok()
                && flags.contains(LWA_ALPHA)
                && alpha < 16
            {
                return false;
            }
        }
    }
    true
}

/// Splits the union of the window frames into disjoint strips, so overlapping
/// windows only count once.
#[derive(Default)]
struct Coverage {
    edges: Vec<i32>,
    spans: Vec<(i32, i32)>,
}

impl Coverage {
    fn visit(&mut self, windows: &[RECT], mut add: impl FnMut(RECT)) {
        if let [window] = windows {
            add(*window);
            return;
        }
        let Self { edges, spans } = self;
        edges.clear();
        edges.extend(windows.iter().flat_map(|r| [r.left, r.right]));
        edges.sort_unstable();
        edges.dedup();
        for pair in edges.windows(2) {
            let (left, right) = (pair[0], pair[1]);
            spans.clear();
            spans.extend(
                windows
                    .iter()
                    .filter(|r| r.left <= left && r.right >= right)
                    .map(|r| (r.top, r.bottom)),
            );
            spans.sort_unstable();
            let mut bottom = i32::MIN;
            for &(top, end) in spans.iter() {
                if end > bottom {
                    add(RECT {
                        left,
                        right,
                        top: top.max(bottom),
                        bottom: end,
                    });
                    bottom = end;
                }
            }
        }
    }
}

#[derive(Clone, Copy, Default)]
struct EdgeSample {
    weight: f32,
    strongest: f32,
    point: (f32, f32),
}

fn edge_leak(band: EdgeBand, windows: &[RECT], coverage: &mut Coverage, color_at: impl Fn(f32, f32) -> u32) -> Leak {
    let (stretches, depth) = (LEAK_STRETCHES, Leak::DEPTH);
    let (w, h) = if band.vertical {
        (depth, stretches)
    } else {
        (stretches, depth)
    };
    let (left, top) = (band.rect.left as f32, band.rect.top as f32);
    let cell_w = (band.rect.right as f32 - left) / w as f32;
    let cell_h = (band.rect.bottom as f32 - top) / h as f32;
    let mut cells = [[EdgeSample::default(); LEAK_STRETCHES]; Leak::DEPTH];

    // Map every covered fragment to physical cells. A cell glows by the
    // falloff at its nearest covered point, so the light follows a window's
    // distance exactly, and fades smoothly as its edge crosses cells.
    let falloff = |d: f32| {
        let t = (d / band.reach as f32).clamp(0.0, 1.0);
        1.0 - t * t * (3.0 - 2.0 * t)
    };
    coverage.visit(windows, |rect| {
        for (step, row) in cells.iter_mut().enumerate() {
            let at = if band.near_first { step } else { depth - 1 - step };
            for (stretch, cell) in row.iter_mut().enumerate() {
                let (x, y) = if band.vertical { (at, stretch) } else { (stretch, at) };
                let x0 = (left + x as f32 * cell_w).max(rect.left as f32);
                let x1 = (left + (x + 1) as f32 * cell_w).min(rect.right as f32);
                let y0 = (top + y as f32 * cell_h).max(rect.top as f32);
                let y1 = (top + (y + 1) as f32 * cell_h).min(rect.bottom as f32);
                if x1 <= x0 || y1 <= y0 {
                    continue;
                }
                let (start, end, axis_start, axis_end, along) = if band.vertical {
                    (x0, x1, left, band.rect.right as f32, (y1 - y0) / cell_h)
                } else {
                    (y0, y1, top, band.rect.bottom as f32, (x1 - x0) / cell_w)
                };
                let near = if band.near_first {
                    start - axis_start
                } else {
                    axis_end - end
                };
                let weight = along * falloff(near);
                cell.weight += weight;
                if weight > cell.strongest {
                    cell.strongest = weight;
                    cell.point = ((x0 + x1) / 2.0, (y0 + y1) / 2.0);
                }
            }
        }
    });
    Leak::of(&cells.map(|row| {
        row.map(|cell| {
            if cell.weight > 0.0 {
                (color_at(cell.point.0, cell.point.1), cell.weight.min(1.0))
            } else {
                (0, 0.0)
            }
        })
    }))
}

#[cfg(test)]
pub(crate) fn solid_edge_scene(band: EdgeBand, windows: &[RECT], pixel: u32) -> Leak {
    edge_leak(band, windows, &mut Coverage::default(), |_, _| pixel)
}

/// Captures stand a window in for the wallpaper, named by WISP_CAPTURE_WALL.
#[cfg(feature = "perf-trace")]
fn stands_in_for_wallpaper(root: windows::Win32::Foundation::HWND) -> bool {
    static WALL: std::sync::OnceLock<Option<isize>> = std::sync::OnceLock::new();
    *WALL.get_or_init(|| {
        std::env::var("WISP_CAPTURE_WALL")
            .ok()
            .and_then(|wall| wall.parse().ok())
    }) == Some(root.0 as isize)
}

#[cfg(not(feature = "perf-trace"))]
fn stands_in_for_wallpaper(_: windows::Win32::Foundation::HWND) -> bool {
    false
}

#[derive(Default)]
struct ScreenSampler {
    grab: Option<ScreenGrab>,
    pixels: Vec<u32>,
    windows: Vec<RECT>,
    coverage: Coverage,
}

impl ScreenSampler {
    fn backdrop(&mut self, rect: RECT, behind: &mut Behind) {
        let (width, height) = (rect.right - rect.left, rect.bottom - rect.top);
        if width <= 0 || height <= 0 {
            return;
        }
        let cells = |length: i32| (length / 12).clamp(1, ScreenGrab::SIDE);
        let (w, h, area) = (cells(width), cells(height), width as u64 * height as u64);
        let Some(grab) = ScreenGrab::prepare(&mut self.grab) else {
            return;
        };
        if !grab.read(rect, w, h) {
            return;
        }
        self.pixels.clear();
        for row in 0..h {
            for x in 0..w {
                self.pixels.push(grab.pixel(x, row));
            }
        }
        behind.add_samples(&mut self.pixels, area);
    }

    fn edge(&mut self, band: EdgeBand) -> Option<EdgeLight> {
        edge_windows(band.rect, &mut self.windows);
        let Some((&first, others)) = self.windows.split_first() else {
            return Some(EdgeLight {
                leak: Leak::default(),
                covered: false,
            });
        };
        // Crop the capture to the contributing windows within the band.
        // Wallpaper between the dock and a window then cannot dilute a
        // full-width light, and a tall window costs no more than the band.
        let windows = others.iter().fold(first, |bounds, rect| RECT {
            left: bounds.left.min(rect.left),
            top: bounds.top.min(rect.top),
            right: bounds.right.max(rect.right),
            bottom: bounds.bottom.max(rect.bottom),
        });
        let bounds = RECT {
            left: windows.left.max(band.rect.left),
            top: windows.top.max(band.rect.top),
            right: windows.right.min(band.rect.right),
            bottom: windows.bottom.min(band.rect.bottom),
        };
        let (width, height) = (bounds.right - bounds.left, bounds.bottom - bounds.top);
        let (w, h) = if band.vertical {
            (Leak::DEPTH, LEAK_STRETCHES)
        } else {
            (LEAK_STRETCHES, Leak::DEPTH)
        };
        let (w, h) = ((w as i32).min(width), (h as i32).min(height));
        let grab = ScreenGrab::prepare(&mut self.grab)?;
        if !grab.read(bounds, w, h) {
            return None;
        }
        let leak = edge_leak(band, &self.windows, &mut self.coverage, |x, y| {
            let index = |pos: f32, start, size, count: i32| {
                (((pos - start as f32) * count as f32 / size as f32) as i32).clamp(0, count - 1)
            };
            grab.pixel(index(x, bounds.left, width, w), index(y, bounds.top, height, h))
        });
        #[cfg(feature = "perf-trace")]
        if crate::util::perf::hook_on("WISP_LEAK_TRACE") {
            let sample = |x, y| format!("{:06X}", grab.pixel(x, y));
            eprintln!(
                "edge {band_rect:?} crop {bounds:?} windows {} rgb {} {} {} glow {:?}",
                self.windows.len(),
                sample(0, 0),
                sample(w / 2, h / 2),
                sample(w - 1, h - 1),
                leak.0.map(|cell| (cell[3] * 255.0).round() as u8),
                band_rect = band.rect,
            );
        }
        Some(EdgeLight { leak, covered: true })
    }
}

use windows::Win32::Graphics::Gdi::{HBITMAP, HDC, HGDIOBJ};

/// One top-down DIB per reader, large enough for every sample grid.
struct ScreenGrab {
    memory: HDC,
    bitmap: HBITMAP,
    previous: HGDIOBJ,
    bits: *const u32,
}

impl ScreenGrab {
    const SIDE: i32 = 64;

    fn prepare(slot: &mut Option<Self>) -> Option<&Self> {
        if slot.is_none() {
            *slot = Self::new();
        }
        slot.as_ref()
    }

    fn new() -> Option<Self> {
        use windows::Win32::Graphics::Gdi::*;
        unsafe {
            let memory = CreateCompatibleDC(None);
            if memory.is_invalid() {
                return None;
            }
            let info = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: Self::SIDE,
                    biHeight: -Self::SIDE,
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut bits = std::ptr::null_mut();
            let Ok(bitmap) = CreateDIBSection(Some(memory), &info, DIB_RGB_COLORS, &mut bits, None, 0) else {
                let _ = DeleteDC(memory);
                return None;
            };
            let previous = SelectObject(memory, bitmap.into());
            SetStretchBltMode(memory, HALFTONE);
            let _ = SetBrushOrgEx(memory, 0, 0, None);
            crate::util::perf::background_event("grab_dib_create");
            Some(Self {
                memory,
                bitmap,
                previous,
                bits: bits.cast(),
            })
        }
    }

    fn read(&self, rect: RECT, w: i32, h: i32) -> bool {
        use windows::Win32::Graphics::Gdi::*;
        unsafe {
            let screen = GetDC(None);
            if screen.is_invalid() {
                return false;
            }
            crate::util::perf::background_event("stretch_blt");
            let copied = StretchBlt(
                self.memory,
                0,
                0,
                w,
                h,
                Some(screen),
                rect.left,
                rect.top,
                rect.right - rect.left,
                rect.bottom - rect.top,
                SRCCOPY,
            )
            .as_bool();
            let _ = GdiFlush();
            ReleaseDC(None, screen);
            copied
        }
    }

    fn pixel(&self, x: i32, y: i32) -> u32 {
        debug_assert!((0..Self::SIDE).contains(&x) && (0..Self::SIDE).contains(&y));
        unsafe { *self.bits.add((y * Self::SIDE + x) as usize) & 0xFF_FFFF }
    }
}

impl Drop for ScreenGrab {
    fn drop(&mut self) {
        use windows::Win32::Graphics::Gdi::*;
        unsafe {
            SelectObject(self.memory, self.previous);
            let _ = DeleteObject(self.bitmap.into());
            let _ = DeleteDC(self.memory);
        }
    }
}

/// A user-chosen surface color from `dock_color`: `#RRGGBB`, or `#RRGGBBAA`
/// where `AA` sets how strongly the color covers the theme's acrylic.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Tint {
    pub rgb: u32,
    pub alpha: Option<f32>,
}

impl Tint {
    /// How much of the theme's acrylic the color covers when `AA` is absent.
    const DEFAULT_ALPHA: f32 = 0.75;
    /// Below this strength the surface looks mostly like the theme's own
    /// acrylic, so the text follows the theme instead of the color.
    const TEXT_ALPHA: f32 = 0.4;

    /// Reads `#RRGGBB` or `#RRGGBBAA`. An empty string means no tint.
    pub fn parse(text: &str) -> Option<Self> {
        let hex = text.trim().strip_prefix('#')?;
        if !matches!(hex.len(), 6 | 8) || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        let value = u32::from_str_radix(hex, 16).ok()?;
        Some(if hex.len() == 6 {
            Self {
                rgb: value,
                alpha: None,
            }
        } else {
            Self {
                rgb: value >> 8,
                alpha: Some((value & 0xFF) as f32 / 255.0),
            }
        })
    }

    /// Only acrylic shows the blur through the color. Mica and solid surfaces
    /// take it at full strength, whatever `AA` says.
    fn on(self, backdrop: crate::config::Backdrop) -> Self {
        if backdrop == crate::config::Backdrop::Acrylic {
            self
        } else {
            Self {
                alpha: Some(1.0),
                ..self
            }
        }
    }

    /// Whether light text reads better on this color, by WCAG relative luminance.
    pub fn is_dark(self) -> bool {
        luminance(rgba(self.rgb, 1.0)) < 0.18
    }
}

/// How strongly composition acrylic tints its blur without a dock color.
const ACCENT_ALPHA: f32 = 0x70 as f32 / 255.0;
/// The light theme's tint is fainter: white over the blur washes colors
/// toward white, which reads as frost rather than glass.
const LIGHT_ACCENT_ALPHA: f32 = 0x40 as f32 / 255.0;
/// How opaque the surface's own fill is over the plain blur at the usual
/// transparency: close to the look Windows' acrylic and mica gave. Mica is
/// the more solid of the two.
fn usual_fill(mica: bool) -> f32 {
    if mica { 0.85 } else { 0.75 }
}

/// The fill's opacity over the blur, the same for both themes. Past the
/// usual transparency it thins faster than the plain fade, so the blur keeps
/// the wallpaper's color; fitting it to what is behind keeps text readable.
fn glass_alpha(usual: f32, percent: u32) -> f32 {
    if percent <= USUAL_TRANSPARENCY {
        return fill_alpha(usual, percent);
    }
    usual * (1.0 - past_usual(percent)).powi(2)
}

fn dark_glass(usual: f32, percent: u32) -> D2D1_COLOR_F {
    rgba(0x1C1B21, glass_alpha(usual, percent))
}

fn light_glass(usual: f32, percent: u32) -> D2D1_COLOR_F {
    rgba(0xF7F7FA, glass_alpha(usual, percent))
}

/// A light theme's secondary ink for a fill `past` the usual transparency.
fn light_ink(rgb: u32, past: f32) -> u32 {
    mix(rgb, 0x1B1B1F, 0.6 * past)
}

/// How far `percent` is past the usual transparency: 0 there, 1 at 100.
fn past_usual(percent: u32) -> f32 {
    percent.min(100).saturating_sub(USUAL_TRANSPARENCY) as f32 / (100 - USUAL_TRANSPARENCY) as f32
}

/// `rgb` at opacity `alpha` laid over `below`, as one color.
fn over(below: D2D1_COLOR_F, rgb: u32, alpha: f32) -> D2D1_COLOR_F {
    let top = rgba(rgb, 1.0);
    let out = alpha + below.a * (1.0 - alpha);
    if out <= 0.0 {
        return rgba(rgb, 0.0);
    }
    let mix = |t: f32, b: f32| (t * alpha + b * below.a * (1.0 - alpha)) / out;
    D2D1_COLOR_F {
        r: mix(top.r, below.r),
        g: mix(top.g, below.g),
        b: mix(top.b, below.b),
        a: out,
    }
}

/// What composition draws behind a surface.
#[derive(Clone, Copy, PartialEq)]
enum Accent {
    Off,
    /// A plain blur of what is behind the surface; its fill does the rest.
    Blur,
}

#[derive(Clone, Copy, PartialEq)]
pub struct Palette {
    pub background: D2D1_COLOR_F,
    pub text: D2D1_COLOR_F,
    pub subtext: D2D1_COLOR_F,
    pub placeholder: D2D1_COLOR_F,
    pub row_selected: D2D1_COLOR_F,
    pub divider: D2D1_COLOR_F,
    pub accent: D2D1_COLOR_F,
    pub match_text: D2D1_COLOR_F,
    pub text_selection: D2D1_COLOR_F,
    pub tile: D2D1_COLOR_F,
    pub scrollbar: D2D1_COLOR_F,
    /// Monochrome glyphs and values: stronger than `subtext`, quieter than `text`.
    pub icon: D2D1_COLOR_F,
    /// The dot under a running app.
    pub indicator: D2D1_COLOR_F,
    /// A low battery and other states that want attention.
    pub warning: D2D1_COLOR_F,
    /// An opaque background color, for marks on the accent color.
    pub background_solid: D2D1_COLOR_F,
    /// The color composition acrylic lays over its blur, behind the surface.
    pub acrylic_tint: D2D1_COLOR_F,
    /// A hairline around the surface where it would otherwise blend into
    /// what is behind it: dark over light backdrops, light over dark ones.
    pub edge: Option<D2D1_COLOR_F>,
}

impl Palette {
    /// Whether `other` looks the same at a glance: the same glass and edge,
    /// and a fill within a few percent. A reading taken while content scrolls
    /// past moves the fitted fill a little each time; fading to each of those
    /// would shimmer.
    pub fn close_to(&self, other: &Palette) -> bool {
        const NOTICE: f32 = 0.03;
        let near = |a: D2D1_COLOR_F, b: D2D1_COLOR_F| {
            (a.r - b.r).abs() < NOTICE && (a.g - b.g).abs() < NOTICE && (a.b - b.b).abs() < NOTICE
        };
        near(self.text, other.text)
            && near(self.background, other.background)
            && (self.background.a - other.background.a).abs() < NOTICE
            && near(self.subtext, other.subtext)
            && near(self.placeholder, other.placeholder)
            && near(self.icon, other.icon)
            && near(self.indicator, other.indicator)
            && self.edge == other.edge
    }

    pub fn glass_colors_changed(&self, old: &Self) -> bool {
        let clear = rgba(0, 0.0);
        visible_color_changed(self.background, old.background)
            || self.edge.is_some() != old.edge.is_some()
            || visible_color_changed(self.edge.unwrap_or(clear), old.edge.unwrap_or(clear))
            || (rim_opacity(self.text) * 255.0).round() != (rim_opacity(old.text) * 255.0).round()
    }

    /// The palette `t` of the way from `from` to `to`, for a fade between them.
    pub fn between(from: &Palette, to: &Palette, t: f32) -> Palette {
        let t = t.clamp(0.0, 1.0);
        let lerp = |a: D2D1_COLOR_F, b: D2D1_COLOR_F| D2D1_COLOR_F {
            r: a.r + (b.r - a.r) * t,
            g: a.g + (b.g - a.g) * t,
            b: a.b + (b.b - a.b) * t,
            a: a.a + (b.a - a.a) * t,
        };
        let clear = |color: D2D1_COLOR_F| D2D1_COLOR_F { a: 0.0, ..color };
        Palette {
            background: lerp(from.background, to.background),
            text: lerp(from.text, to.text),
            subtext: lerp(from.subtext, to.subtext),
            placeholder: lerp(from.placeholder, to.placeholder),
            row_selected: lerp(from.row_selected, to.row_selected),
            divider: lerp(from.divider, to.divider),
            accent: lerp(from.accent, to.accent),
            match_text: lerp(from.match_text, to.match_text),
            text_selection: lerp(from.text_selection, to.text_selection),
            tile: lerp(from.tile, to.tile),
            scrollbar: lerp(from.scrollbar, to.scrollbar),
            icon: lerp(from.icon, to.icon),
            indicator: lerp(from.indicator, to.indicator),
            warning: lerp(from.warning, to.warning),
            background_solid: lerp(from.background_solid, to.background_solid),
            acrylic_tint: to.acrylic_tint,
            edge: match (from.edge, to.edge) {
                (None, None) => None,
                (Some(a), None) => Some(lerp(a, clear(a))),
                (None, Some(b)) => Some(lerp(clear(b), b)),
                (Some(a), Some(b)) => Some(lerp(a, b)),
            },
        }
    }

    pub fn settings(dark: bool, highlight: Option<u32>) -> Self {
        let mut p = Self::new(dark, false);
        p.background = rgba(if dark { 0x151514 } else { 0xEFEEEA }, 1.);
        p.background_solid = p.background;
        p.tile = rgba(if dark { 0x262624 } else { 0xFFFFFF }, 1.);
        p.divider = if dark {
            rgba(0xFFFFFF, 18. / 255.)
        } else {
            rgba(0x0D0D0D, 20. / 255.)
        };
        p.text = rgba(if dark { 0xEFEEEA } else { 0x0D0D0D }, 1.);
        p.subtext = rgba(if dark { 0xA3A29D } else { 0x555555 }, 1.);
        p.placeholder = rgba(if dark { 0x5F5E5A } else { 0xA9A8A3 }, 1.);
        p.accent = rgba(configured_accent(dark, highlight), 1.);
        p.text_selection = D2D1_COLOR_F { a: 0.35, ..p.accent };
        p.update_match_text();
        p
    }

    pub fn settings_system_accent(dark: bool) -> D2D1_COLOR_F {
        rgba(configured_accent(dark, None), 1.)
    }

    /// The palette for `dark` and `translucent`, recolored by `tint`. A
    /// translucent surface keeps the theme's own acrylic and lays the color
    /// over it at the tint's strength: at none it looks like the theme, at
    /// full strength it is the color alone. Text is light or dark for the
    /// color's brightness, or the theme's while the color is too faint to set
    /// the surface's look.
    pub fn with_tint(dark: bool, translucent: bool, tint: Option<Tint>) -> Self {
        Self::with_tint_on(dark, translucent, false, tint)
    }

    /// `with_tint`, over mica's more solid fill when `mica`.
    fn with_tint_on(dark: bool, translucent: bool, mica: bool, tint: Option<Tint>) -> Self {
        let Some(tint) = tint else {
            return Self::new_on(dark, translucent, mica);
        };
        let alpha = tint.alpha.unwrap_or(Tint::DEFAULT_ALPHA);
        let text_dark = if alpha < Tint::TEXT_ALPHA { dark } else { tint.is_dark() };
        let theme = Self::new_on(dark, translucent, mica);
        let mut palette = Self::new_on(text_dark, translucent, mica);
        palette.background = over(theme.background, tint.rgb, alpha);
        if translucent {
            // The blur keeps the theme's tint, whichever way the text went.
            palette.acrylic_tint = theme.acrylic_tint;
        }
        palette.update_match_text();
        palette
    }

    /// A translucent fill lets the acrylic or mica backdrop show through.
    /// Fills are one cool violet-grey at different strengths, so rows, tiles
    /// and tracks read the same over any backdrop; the accent is Windows'.
    pub fn new(dark: bool, translucent: bool) -> Self {
        Self::new_on(dark, translucent, false)
    }

    /// `new`, over mica's more solid fill when `mica`.
    fn new_on(dark: bool, translucent: bool, mica: bool) -> Self {
        let accent = accent_for(dark);
        let mut palette = if dark {
            Self {
                background: if translucent {
                    dark_glass(usual_fill(mica), transparency())
                } else {
                    rgba(0x1F1E24, 1.0)
                },
                text: rgba(0xF4F3F8, 1.0),
                subtext: rgba(0xE6E3F0, 0.6),
                placeholder: rgba(0xE6E3F0, 0.42),
                row_selected: rgba(0xD9D0F2, 0.12),
                divider: rgba(0xFFFFFF, 0.08),
                accent: rgba(accent, 1.0),
                match_text: rgba(accent, 1.0),
                text_selection: rgba(accent, 0.45),
                tile: rgba(0xD9D0F2, 0.065),
                scrollbar: rgba(0xD9D0F2, 0.2),
                icon: rgba(0xF4F3F8, 0.82),
                indicator: rgba(0xE6E3F0, 0.55),
                warning: rgba(0xF59A62, 1.0),
                background_solid: rgba(0x1F1E24, 1.0),
                acrylic_tint: rgba(0x1C1B21, ACCENT_ALPHA),
                edge: None,
            }
        } else {
            // A thinner fill lets more of the backdrop through, so the
            // secondary inks darken toward the text to keep their contrast.
            let past = if translucent { past_usual(transparency()) } else { 0.0 };
            let ink = |rgb: u32| rgba(light_ink(rgb, past), 1.0);
            let subtext = light_ink(0x5F5F6B, past);
            Self {
                background: if translucent {
                    light_glass(usual_fill(mica), transparency())
                } else {
                    rgba(0xF7F7FA, 1.0)
                },
                text: rgba(0x1B1B1F, 1.0),
                subtext: rgba(subtext, 1.0),
                placeholder: rgba(subtext, 0.75),
                // Over #F7F7FA the selected row is #E6E4EC and the scrollbar
                // #DAD8E2; tiles are lighter than the surface, as in Windows'
                // quick settings, so a selected tile stands apart from the rest.
                row_selected: rgba(0x4D396E, 0.1),
                divider: rgba(0x000000, 0.08),
                accent: rgba(accent, 1.0),
                match_text: rgba(accent, 1.0),
                text_selection: rgba(accent, 0.3),
                tile: rgba(0xFFFFFF, 0.7),
                scrollbar: rgba(0x4D396E, 0.17),
                icon: ink(0x3E3E48),
                indicator: ink(0x6A6A76),
                warning: rgba(0xA8430A, 1.0),
                background_solid: rgba(0xFFFFFF, 1.0),
                acrylic_tint: rgba(0xFFFFFF, LIGHT_ACCENT_ALPHA),
                edge: None,
            }
        };
        palette.update_match_text();
        palette
    }

    fn update_match_text(&mut self) {
        // Use the surface fill and its selected row as the nominal backgrounds.
        // A translucent fill is judged over the theme's own solid color: its
        // RGB alone can be a thin white layer on a dark surface.
        let (top, solid) = (self.background, self.background_solid);
        let fill = D2D1_COLOR_F {
            r: top.r * top.a + solid.r * (1.0 - top.a),
            g: top.g * top.a + solid.g * (1.0 - top.a),
            b: top.b * top.a + solid.b * (1.0 - top.a),
            a: 1.0,
        };
        let row = self.row_selected;
        let selected = D2D1_COLOR_F {
            r: fill.r + (row.r - fill.r) * row.a,
            g: fill.g + (row.g - fill.g) * row.a,
            b: fill.b + (row.b - fill.b) * row.a,
            a: 1.0,
        };
        let (fill, selected) = (luminance(fill), luminance(selected));
        let against_rows = |ink: f32| contrast(ink, fill).min(contrast(ink, selected));
        let accent = self.accent;
        self.match_text = accent;
        if against_rows(luminance(accent)) >= 4.5 {
            return;
        }
        let endpoint = if against_rows(0.0) >= against_rows(1.0) {
            0.0
        } else {
            1.0
        };
        let blend = |amount: f32| D2D1_COLOR_F {
            r: accent.r + (endpoint - accent.r) * amount,
            g: accent.g + (endpoint - accent.g) * amount,
            b: accent.b + (endpoint - accent.b) * amount,
            a: 1.0,
        };
        let (mut low, mut high) = (0.0, 1.0);
        for _ in 0..12 {
            let amount = (low + high) / 2.0;
            if against_rows(luminance(blend(amount))) >= 4.5 {
                high = amount;
            } else {
                low = amount;
            }
        }
        self.match_text = blend(high);
    }
}

/// The Windows accent color as Settings shows it on filled controls: the
/// darker shade in the light theme and the lighter one in the dark theme.
/// `AccentPalette` holds eight RGBA shades, lightest first.
fn system_accent(dark: bool) -> Option<u32> {
    use windows::Win32::System::Registry::*;
    use windows::core::w;
    let mut shades = [0u8; 32];
    let mut size = shades.len() as u32;
    unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            w!("Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\Accent"),
            w!("AccentPalette"),
            RRF_RT_REG_BINARY,
            None,
            Some(shades.as_mut_ptr().cast()),
            Some(&mut size),
        )
        .ok()
        .ok()?;
    }
    accent_shade(&shades[..size as usize], dark)
}

/// AccentLight2 for the dark theme, AccentDark1 for the light one.
fn accent_shade(shades: &[u8], dark: bool) -> Option<u32> {
    let at = if dark { 1 } else { 4 } * 4;
    let [r, g, b] = [*shades.get(at)?, *shades.get(at + 1)?, *shades.get(at + 2)?];
    Some(u32::from(r) << 16 | u32::from(g) << 8 | u32::from(b))
}

pub fn transparency_available() -> bool {
    use windows::Win32::System::Registry::*;
    use windows::core::w;
    let mut enabled = 1u32;
    let mut size = 4u32;
    unsafe {
        let _ = RegGetValueW(
            HKEY_CURRENT_USER,
            w!("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize"),
            w!("EnableTransparency"),
            RRF_RT_REG_DWORD,
            None,
            Some((&mut enabled as *mut u32).cast()),
            Some(&mut size),
        );
        let saver = crate::commands::power_saver::read().unwrap_or(false);
        enabled != 0 && !saver
    }
}

/// Nonactivating surfaces blur through the composition accent: DWM draws its
/// own backdrop only behind an active window.
fn composition_accent(hwnd: windows::Win32::Foundation::HWND, accent: Accent, palette: &Palette) -> bool {
    set_accent(hwnd, accent, palette, &[0])
}

/// Makes Windows redo the blur behind a persistent surface. It can keep a
/// stale image of a window that moved past it, which no repaint clears;
/// briefly changing the blur's flags does.
pub fn refresh_blur(hwnd: windows::Win32::Foundation::HWND, backdrop: crate::config::Backdrop, palette: &Palette) {
    if backdrop != crate::config::Backdrop::Solid && transparency_available() {
        let clear = Palette {
            acrylic_tint: D2D1_COLOR_F {
                a: 0.0,
                ..palette.acrylic_tint
            },
            ..*palette
        };
        // With the flag the surface is dark, whatever the tint: both calls
        // have to reach Windows for the same frame.
        let started = crate::flicker_log::ticks();
        crate::frame::past_refresh();
        set_accent(hwnd, Accent::Blur, &clear, &[2, 0]);
        crate::flicker_log::note(
            crate::flicker_log::Event::Blur,
            [
                crate::flicker_log::handle(hwnd),
                crate::flicker_log::micros_since(started),
                0,
                0,
                0,
            ],
        );
    }
}

/// Sets the surface's composition accent once for each of `flags`, in turn.
fn set_accent(hwnd: windows::Win32::Foundation::HWND, accent: Accent, palette: &Palette, flags: &[u32]) -> bool {
    use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
    use windows::core::{BOOL, s, w};
    #[repr(C)]
    struct Policy {
        state: u32,
        flags: u32,
        tint: u32,
        animation: u32,
    }
    #[repr(C)]
    struct Attribute {
        attribute: u32,
        data: *mut Policy,
        size: usize,
    }
    unsafe {
        let Ok(module) = GetModuleHandleW(w!("user32.dll")) else {
            return false;
        };
        let _span = crate::util::perf::Span::new("composition_accent");
        let Some(proc) = GetProcAddress(module, s!("SetWindowCompositionAttribute")) else {
            return false;
        };
        let set: unsafe extern "system" fn(windows::Win32::Foundation::HWND, *mut Attribute) -> BOOL =
            std::mem::transmute(proc);
        let alpha = (palette.acrylic_tint.a * 255.0).round() as u32;
        let mut accent = Policy {
            state: match accent {
                Accent::Off => 0,
                // Plain blur: acrylic's own layer pulls everything behind it
                // toward the tint's brightness, so a white window turned grey.
                Accent::Blur => 3,
            },
            flags: 0,
            tint: alpha << 24
                | ((palette.acrylic_tint.b * 255.0) as u32) << 16
                | ((palette.acrylic_tint.g * 255.0) as u32) << 8
                | (palette.acrylic_tint.r * 255.0) as u32,
            animation: 0,
        };
        let mut ok = true;
        for &flag in flags {
            accent.flags = flag;
            let mut attribute = Attribute {
                attribute: 19,
                data: &mut accent,
                size: size_of::<Policy>(),
            };
            ok &= set(hwnd, &mut attribute).as_bool();
        }
        ok
    }
}

/// One material policy for launcher, dock and its owned popups. Persistent
/// acrylic uses composition blur because DWM's system material falls back
/// to solid when the nonactivating dock is inactive.
pub fn apply_backdrop(
    hwnd: windows::Win32::Foundation::HWND,
    dark: bool,
    backdrop: crate::config::Backdrop,
    persistent: bool,
    tint: Option<Tint>,
) -> Palette {
    use crate::config::Backdrop;
    use windows::Win32::Graphics::Dwm::*;
    use windows::Win32::UI::Controls::MARGINS;
    let tint = tint.map(|tint| tint.on(backdrop));
    let translucent = backdrop != Backdrop::Solid && transparency_available();
    let mica = backdrop == Backdrop::Mica;
    let mut palette = Palette::with_tint_on(dark, translucent, mica, tint);
    // DWM's caption and dark-mode flags follow the text the tint chose.
    let caption_dark = palette.text.r > 0.5;
    unsafe {
        let set = |attr, value: i32| DwmSetWindowAttribute(hwnd, attr, (&value as *const i32).cast(), 4);
        let _ = set(DWMWA_USE_IMMERSIVE_DARK_MODE, i32::from(caption_dark));
        let _ = set(DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND.0);
        let _ = set(DWMWA_BORDER_COLOR, DWMWA_COLOR_NONE as i32);
        // Persistent surfaces are rarely active, and DWM draws its acrylic and
        // mica only behind an active window. Both use composition blur there,
        // with the surface's fill setting how much shows through.
        let accent = persistent && translucent;
        let material = if !translucent || accent {
            DWMSBT_NONE
        } else {
            match backdrop {
                Backdrop::Acrylic => DWMSBT_TRANSIENTWINDOW,
                Backdrop::Mica => DWMSBT_MAINWINDOW,
                Backdrop::Solid => DWMSBT_NONE,
            }
        };
        {
            use windows::Win32::UI::WindowsAndMessaging::*;
            let style = GetWindowLongPtrW(hwnd, GWL_STYLE);
            SetWindowLongPtrW(
                hwnd,
                GWL_STYLE,
                if persistent {
                    style & !(WS_CAPTION.0 as isize)
                } else {
                    style | WS_CAPTION.0 as isize
                },
            );
            let _ = SetWindowPos(
                hwnd,
                None,
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED,
            );
        }
        let system = set(DWMWA_SYSTEMBACKDROP_TYPE, material.0).is_ok();
        let _ = DwmExtendFrameIntoClientArea(
            hwnd,
            &MARGINS {
                cxLeftWidth: if persistent { 0 } else { -1 },
                cxRightWidth: if persistent { 0 } else { -1 },
                cyTopHeight: if persistent { 0 } else { -1 },
                cyBottomHeight: if persistent { 0 } else { -1 },
            },
        );
        if !persistent {
            let _ = windows::Win32::Graphics::Gdi::SetWindowRgn(hwnd, None, false);
        }
        let composition = composition_accent(hwnd, if accent { Accent::Blur } else { Accent::Off }, &palette);
        if !backdrop_call_succeeded(accent, system, composition) {
            palette = Palette::with_tint(dark, false, tint);
        }
        crate::flicker_log::note(
            crate::flicker_log::Event::Backdrop,
            [
                crate::flicker_log::handle(hwnd),
                i32::from(persistent),
                i32::from(translucent),
                i32::from(accent),
                material.0,
            ],
        );
    }
    palette
}

/// Whether the call a surface's blur relies on succeeded. Persistent surfaces
/// blur through composition and set no system backdrop, which Windows 10
/// rejects, so a failed system call must not turn them opaque.
fn backdrop_call_succeeded(accent: bool, system: bool, composition: bool) -> bool {
    if accent { composition } else { system }
}

/// Square corners carry no shadow: a window tucked beneath another shows
/// none of its own.
pub fn round_corners(hwnd: windows::Win32::Foundation::HWND, round: bool) {
    use windows::Win32::Graphics::Dwm::*;
    let corners = if round { DWMWCP_ROUND } else { DWMWCP_DONOTROUND };
    unsafe {
        let _ = DwmSetWindowAttribute(hwnd, DWMWA_WINDOW_CORNER_PREFERENCE, (&raw const corners.0).cast(), 4);
    }
}

/// The shared tint and hairline, in device-independent coordinates. The
/// surface keeps its rim's brush in `rim` from one frame to the next, instead
/// of making it again each time.
pub fn paint_background_with(
    rt: &windows::Win32::Graphics::Direct2D::ID2D1HwndRenderTarget,
    brush: &windows::Win32::Graphics::Direct2D::ID2D1SolidColorBrush,
    palette: &Palette,
    rim: &mut Rim,
) {
    unsafe {
        // DWM owns the antialiased outer silhouette. Fill through that edge:
        // a second rounded alpha mask exposes the theme acrylic between the
        // independently rasterized curves, especially with an opaque tint.
        rt.Clear(Some(&palette.background));
    }
    paint_rim_with(rt, brush, palette, rim);
}

/// Paints the rim after any light on the glass.
pub fn paint_rim_with(
    rt: &windows::Win32::Graphics::Direct2D::ID2D1HwndRenderTarget,
    brush: &windows::Win32::Graphics::Direct2D::ID2D1SolidColorBrush,
    palette: &Palette,
    rim: &mut Rim,
) {
    use windows::Win32::Graphics::Direct2D::Common::*;
    use windows::Win32::Graphics::Direct2D::D2D1_ROUNDED_RECT;
    unsafe {
        let size = rt.GetSize();
        let (width, height) = (size.width, size.height);
        let (mut dpi, mut dpi_y) = (96.0, 96.0);
        rt.GetDpi(&mut dpi, &mut dpi_y);
        let pixel = 96.0 / dpi;
        // DWMWCP_ROUND uses the native 8-DIP corner for every surface.
        let radius = 8.0;
        // Leave a full physical pixel between the hairline and DWM's edge.
        let inset = 1.5 * pixel;
        let rect = D2D1_ROUNDED_RECT {
            rect: D2D_RECT_F {
                left: inset,
                top: inset,
                right: width - inset,
                bottom: height - inset,
            },
            radiusX: (radius - inset).max(0.0),
            radiusY: (radius - inset).max(0.0),
        };
        // Where the surface would blend into its backdrop, a hairline marks
        // its edge, and the rim moves one pixel inside it.
        let rect = match palette.edge {
            Some(edge) => {
                brush.SetColor(&edge);
                rt.DrawRoundedRectangle(&rect, brush, pixel, None);
                D2D1_ROUNDED_RECT {
                    rect: D2D_RECT_F {
                        left: rect.rect.left + pixel,
                        top: rect.rect.top + pixel,
                        right: rect.rect.right - pixel,
                        bottom: rect.rect.bottom - pixel,
                    },
                    radiusX: (rect.radiusX - pixel).max(0.0),
                    radiusY: (rect.radiusY - pixel).max(0.0),
                }
            }
            None => rect,
        };
        // A light rim, brightest along the top edge, as if lit from above.
        // Lighter glass needs more of it; it eases with the text through a
        // fade between glasses instead of jumping halfway.
        let light_text = palette.text.r > 0.5;
        match rim.brush(rt, rim_opacity(palette.text), height) {
            Some(rim) => rt.DrawRoundedRectangle(&rect, rim, pixel, None),
            None => {
                brush.SetColor(&D2D1_COLOR_F {
                    a: if light_text { 0.14 } else { 0.12 },
                    ..palette.text
                });
                rt.DrawRoundedRectangle(&rect, brush, pixel, None);
            }
        }
    }
}

/// The rim's gradient brush, kept between frames. It belongs to one render
/// target, so a new target starts with a new `Rim`.
#[derive(Default)]
pub struct Rim {
    brush: Option<windows::Win32::Graphics::Direct2D::ID2D1LinearGradientBrush>,
    height: f32,
    opacity: f32,
}

impl Rim {
    /// The brush for a surface `height` DIPs tall. Darker glass needs about
    /// a third as much rim to show the same.
    fn brush(
        &mut self,
        rt: &windows::Win32::Graphics::Direct2D::ID2D1HwndRenderTarget,
        opacity: f32,
        height: f32,
    ) -> Option<&windows::Win32::Graphics::Direct2D::ID2D1LinearGradientBrush> {
        if self.brush.is_none() {
            self.brush = rim(rt);
        }
        let brush = self.brush.as_ref()?;
        unsafe {
            if self.height != height {
                brush.SetEndPoint(windows_numerics::Vector2 { X: 0.0, Y: height });
                self.height = height;
            }
            if self.opacity != opacity {
                brush.SetOpacity(opacity);
                self.opacity = opacity;
            }
        }
        Some(brush)
    }
}

/// White, fading from the top edge to the bottom one. `Rim::brush` sets
/// where the fade ends and how strongly it shows.
fn rim(
    rt: &windows::Win32::Graphics::Direct2D::ID2D1HwndRenderTarget,
) -> Option<windows::Win32::Graphics::Direct2D::ID2D1LinearGradientBrush> {
    use windows::Win32::Graphics::Direct2D::Common::*;
    use windows::Win32::Graphics::Direct2D::*;
    let (top, bottom) = (0.58, 0.24);
    let white = |a| D2D1_COLOR_F {
        r: 1.0,
        g: 1.0,
        b: 1.0,
        a,
    };
    let stops = [
        D2D1_GRADIENT_STOP {
            position: 0.0,
            color: white(top),
        },
        D2D1_GRADIENT_STOP {
            position: 1.0,
            color: white(bottom),
        },
    ];
    unsafe {
        let stops = rt
            .CreateGradientStopCollection(&stops, D2D1_GAMMA_2_2, D2D1_EXTEND_MODE_CLAMP)
            .ok()?;
        crate::util::perf::event("rim_brush_create");
        rt.CreateLinearGradientBrush(&D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES::default(), None, &stops)
            .ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_fill_thickens_only_as_much_as_the_backdrop_needs() {
        for dark in [true, false] {
            // A clear fill, as at full transparency.
            let mut palette = Palette::new(dark, true);
            palette.background.a = 0.0;
            let (kind, worst) = if dark {
                (0x000000, 0xFFFFFF)
            } else {
                (0xFFFFFF, 0x000000)
            };
            let worst = rgba(worst, 1.0);
            // Over a backdrop like the theme's own, it stays as clear as asked.
            assert_eq!(palette.over(&Behind::of([kind])).background.a, 0.0, "dark {dark}");
            // Over the opposite one, just thick enough to read.
            let fitted = palette.over(&Behind::any()).background.a;
            // Capped at a light layer, or readable below the cap.
            assert!(
                fitted > 0.2 && fitted <= Palette::MOST_ADDED + 1e-6,
                "dark {dark}: {fitted}"
            );
            let text = text_contrast(transparency());
            assert!(fitted >= Palette::MOST_ADDED - 1e-6 || readable(&palette, worst, fitted, text));
        }
    }

    #[test]
    fn launcher_wears_the_dock_glass_as_solid_as_its_text_needs() {
        let mut dock = Palette::new(true, true);
        dock.background.a = 0.15;
        dock.edge = Some(rgba(0xABCDEF, 0.2));
        let over_black = dock.with_readable_fill(&Behind::of([0x000000]));
        assert_eq!((over_black.background, over_black.text), (dock.background, dock.text));

        let white = rgba(0xFFFFFF, 1.0);
        let fitted = dock.with_readable_fill(&Behind::of([0xFFFFFF]));
        assert!(fitted.background.a > dock.background.a);
        assert_eq!((fitted.text, fitted.edge), (dock.text, dock.edge));
        let surface = flatten(fitted.background, white);
        let on_it = |ink| contrast(luminance(flatten(ink, surface)), luminance(surface));
        // No more than the text needs, so it still looks like glass.
        assert!((LAUNCHER_CONTRAST..LAUNCHER_CONTRAST + 0.01).contains(&on_it(fitted.text)));
        for ink in [fitted.subtext, fitted.placeholder, fitted.icon, fitted.match_text] {
            assert!(on_it(ink) >= QUIET_INK_CONTRAST, "{}", on_it(ink));
        }
    }

    #[test]
    fn an_opaque_fill_is_left_alone() {
        let palette = Palette::new(true, false);
        assert_eq!(palette.over(&Behind::any()).background.a, 1.0);
    }

    #[test]
    fn a_leak_follows_the_distance_of_the_nearest_window() {
        // A band 200 px deep below a full-width white window, the dock below.
        let band = EdgeBand {
            rect: RECT {
                left: 0,
                top: 0,
                right: 320,
                bottom: 200,
            },
            vertical: false,
            near_first: false,
            reach: 200,
        };
        let strength = |gap: i32| {
            let window = RECT {
                bottom: 200 - gap,
                ..band.rect
            };
            solid_edge_scene(band, &[window], 0xFFFFFF).0[0][3]
        };
        for (gap, falloff) in [(0, 1.0), (50, 0.84375), (100, 0.5), (150, 0.15625)] {
            assert!((strength(gap) - Leak::MOST * falloff).abs() < 1e-4, "{gap}");
        }
        // It strengthens steadily as the window nears.
        let steps: Vec<f32> = (0..=200).step_by(10).map(strength).collect();
        assert!(steps.windows(2).all(|pair| pair[0] >= pair[1]));
        assert_eq!(strength(200), 0.0);
    }

    #[test]
    fn only_bright_things_leak_and_a_leak_fades_in_without_changing_color() {
        let mut cells = [[(0x202020, 1.0); LEAK_STRETCHES]; Leak::DEPTH];
        assert!(Leak::of(&cells).is_none());
        cells[0][0] = (0xFFFFFF, 1.0);
        let leak = Leak::of(&cells);
        assert_eq!(leak.0[0], [1.0, 1.0, 1.0, Leak::MOST]);
        assert!(leak.0[1..].iter().all(|stretch| stretch[3] == 0.0));
        cells[0][0] = (0xFFFFFF, 0.0);
        assert!(Leak::of(&cells).is_none());
        // Pure red keeps its color but glows softer than white.
        cells[0][0] = (0xFF0000, 1.0);
        let red = Leak::of(&cells).0[0];
        assert_eq!(red[..3], [1.0, 0.0, 0.0]);
        assert!(red[3] > Leak::MOST * 0.5 && red[3] < Leak::MOST * 0.75, "{}", red[3]);
        cells[0][0] = (0xFF0000, 0.25);
        // A larger bright window further off can outshine a nearer sliver.
        cells[Leak::DEPTH - 1][0] = (0xFFFFFF, 0.5);
        let far = Leak::of(&cells);
        assert!((far.0[0][3] - Leak::MOST * 0.5).abs() < 1e-6);
        let half = <Leak as Blend>::between(&Leak::default(), &leak, 0.5);
        assert_eq!(half.0[0], [1.0, 1.0, 1.0, Leak::MOST / 2.0]);
        // Strongest at the edge it comes from, a little left at the far side.
        let mut pixels = [[0; LEAK_STRETCHES]; 8];
        leak.pixels(&mut pixels);
        assert_eq!(pixels[0][0] >> 24, (Leak::MOST * 255.0).round() as u32);
        assert_eq!(pixels[7][0] >> 24, (Leak::MOST * Leak::FAR * 255.0).round() as u32);
        assert_eq!(pixels[0][1], 0);
    }

    #[test]
    fn capped_samples_still_count_by_area() {
        let mut long = Behind::default();
        long.add_samples(&mut [0xFFFFFF; 64], 2000);
        long.add_samples(&mut [0; 50], 100);
        assert_eq!(long.floor(|rgb| if rgb == 0 { 1.0 } else { 0.0 }).0, 0.0);
    }

    #[test]
    fn overlapping_frames_count_only_once() {
        let windows = [
            RECT {
                left: 0,
                top: 0,
                right: 5,
                bottom: 4,
            },
            RECT {
                left: 2,
                top: 2,
                right: 6,
                bottom: 5,
            },
        ];
        let mut area = 0;
        Coverage::default().visit(&windows, |r| area += (r.right - r.left) * (r.bottom - r.top));
        assert_eq!(area, 20 + 12 - 6);
    }

    #[test]
    fn full_width_light_reaches_both_ends_and_falls_smoothly_to_zero() {
        for dpi in [120, 144] {
            let reach = Leak::REACH * dpi / 96;
            let band = EdgeBand {
                rect: RECT {
                    left: -871,
                    top: 900 - reach,
                    right: -228,
                    bottom: 900,
                },
                vertical: false,
                near_first: false,
                reach,
            };
            let mut last = 1.0;
            for gap in 0..=reach {
                let window = RECT {
                    bottom: band.rect.bottom - gap,
                    ..band.rect
                };
                let leak = solid_edge_scene(band, &[window], 0xFFFFFF);
                let first = leak.0[0][3];
                assert!(
                    leak.0.iter().all(|cell| (cell[3] - first).abs() < 1e-5),
                    "{dpi} dpi gap {gap}"
                );
                assert!(first <= last + 1e-6);
                if gap == 4 || gap == 40 || gap == 160 {
                    assert!(first > 0.0);
                }
                if gap == reach {
                    assert!(leak.is_none());
                }
                last = first;
            }
        }
    }

    #[test]
    fn thin_coverage_produces_less_light_and_overlaps_do_not_double_it() {
        let band = EdgeBand {
            rect: RECT {
                left: 0,
                top: 0,
                right: 640,
                bottom: 200,
            },
            vertical: false,
            near_first: false,
            reach: 200,
        };
        let sliver = RECT {
            left: 1,
            top: 0,
            right: 3,
            bottom: 200,
        };
        let thin = solid_edge_scene(band, &[sliver], 0xFFFFFF);
        let doubled = solid_edge_scene(band, &[sliver, sliver], 0xFFFFFF);
        let full = solid_edge_scene(band, &[band.rect], 0xFFFFFF);
        assert_eq!(thin, doubled);
        assert!(thin.0[0][3] > 0.0 && thin.0[0][3] < full.0[0][3] * 0.06);
        assert!(thin.0[1..].iter().all(|cell| cell[3] == 0.0));
    }

    #[test]
    fn light_mode_wears_dusk_where_its_white_would_fog_the_backdrop() {
        for deep in [0x0D1117, 0x1E3A8A, 0x2F6FD6] {
            assert!(dusk_suits(&Behind::of([deep]), false), "{deep:06X}");
        }
        for pale in [0xFFFFFF, 0xB9D3F0, 0x8FC6C8] {
            assert!(!dusk_suits(&Behind::of([pale]), false), "{pale:06X}");
        }
        // Black and white alike stays with the theme.
        assert!(!dusk_suits(&Behind::any(), false));
        // A backdrop near the line keeps whichever glass it has.
        let between = Behind::of([0x9C9C9C]);
        assert!(dusk_suits(&between, true));
        assert!(!dusk_suits(&between, false));
    }

    #[test]
    fn an_edge_shows_only_where_the_surface_blends_in() {
        let dark = Palette::new(true, true);
        let light = Palette::new(false, true);
        // Dark on black and light on white get a line in the opposite tone.
        assert!(
            dark.over(&Behind::of([0x000000]))
                .edge
                .is_some_and(|edge| edge.r == 1.0)
        );
        assert!(
            light
                .over(&Behind::of([0xFFFFFF]))
                .edge
                .is_some_and(|edge| edge.r == 0.0)
        );
        // Against a contrasting backdrop, none.
        assert_eq!(dark.over(&Behind::of([0x3070C0])).edge, None);
        assert_eq!(light.over(&Behind::of([0x202020])).edge, None);
    }

    #[test]
    fn quiet_inks_darken_where_the_fill_cannot() {
        // A clear light fill over black: the fill is capped, so the date and
        // icons move toward the text color instead.
        let mut palette = Palette::new(false, true);
        palette.background.a = 0.0;
        let fitted = palette.over(&Behind::of([0x000000]));
        assert!(luminance(fitted.subtext) < luminance(palette.subtext));
        // Over white the light theme's inks stay as they are.
        assert_eq!(palette.over(&Behind::of([0xFFFFFF])).subtext.r, palette.subtext.r);
    }

    #[test]
    fn a_small_bright_patch_does_not_thicken_the_fill() {
        let mut palette = Palette::new(true, true);
        palette.background.a = 0.0;
        let mostly_dark = Behind::of(std::iter::repeat_n(0x101010, 95).chain(std::iter::repeat_n(0xFFFFFF, 5)));
        assert_eq!(palette.over(&mostly_dark).background.a, 0.0);
        let half = Behind::of(std::iter::repeat_n(0x101010, 50).chain(std::iter::repeat_n(0xFFFFFF, 50)));
        assert!(palette.over(&half).background.a > 0.3);
    }

    #[test]
    fn the_contrast_target_eases_with_transparency() {
        assert!(text_contrast(0) > text_contrast(70));
        assert!(text_contrast(70) > text_contrast(100));
        assert!(text_contrast(100) >= 2.0);
    }

    #[test]
    fn a_saturated_backdrop_needs_more_fill_than_its_grey() {
        // Pure blue and the grey of its luminance.
        let mut palette = Palette::new(false, true);
        palette.background.a = 0.0;
        let blue = palette.over(&Behind::of([0x0000FF])).background.a;
        let grey = palette.over(&Behind::of([0x4C4C4C])).background.a;
        assert!(blue > grey, "{blue} {grey}");
    }

    #[test]
    fn matched_letters_stay_light_on_clear_dark_glass() {
        // The glass's thin white layer must not read as a white surface.
        for percent in [70, 85, 100] {
            let mut palette = Palette::new_on(true, true, false);
            palette.background = dark_glass(usual_fill(false), percent);
            palette.update_match_text();
            assert!(
                luminance(palette.match_text) > 0.3,
                "{percent}: {:?}",
                palette.match_text
            );
        }
    }

    #[test]
    fn dark_glass_thins_faster_past_the_usual_transparency() {
        assert_eq!(dark_glass(0.75, 60).a, 0.75);
        let steps: Vec<_> = (60..=100).step_by(10).map(|t| dark_glass(0.75, t).a).collect();
        assert!(steps.windows(2).all(|w| w[1] < w[0]), "{steps:?}");
        // Thinner than the light theme's straight-line fade at the same setting.
        assert!(dark_glass(0.75, 80).a < fill_alpha(0.75, 80));
        assert_eq!(dark_glass(0.75, 100).a, 0.0);
    }

    #[test]
    fn both_themes_share_one_glass() {
        for percent in [0, 40, 70, 100] {
            assert_eq!(light_glass(0.75, percent).a, dark_glass(0.75, percent).a);
        }
    }

    #[test]
    fn light_secondary_inks_darken_as_the_fill_thins() {
        assert_eq!(past_usual(USUAL_TRANSPARENCY), 0.0);
        assert_eq!(light_ink(0x5F5F6B, past_usual(40)), 0x5F5F6B);
        let ink = |past| luminance(rgba(light_ink(0x5F5F6B, past), 1.0));
        assert!(ink(past_usual(90)) < ink(past_usual(70)));
        // Still a grey, not the text color, at full transparency.
        assert_ne!(light_ink(0x5F5F6B, 1.0), 0x1B1B1F);
    }

    #[test]
    fn each_surface_falls_back_only_when_its_own_blur_fails() {
        // Windows 10: no system backdrop, composition blur still works.
        assert!(backdrop_call_succeeded(true, false, true));
        assert!(!backdrop_call_succeeded(true, false, false));
        assert!(backdrop_call_succeeded(true, true, true));
        assert!(!backdrop_call_succeeded(true, true, false));
        assert!(backdrop_call_succeeded(false, true, false));
        assert!(!backdrop_call_succeeded(false, false, false));
        // Turning the accent off succeeding doesn't make Mica work.
        assert!(!backdrop_call_succeeded(false, false, true));
        assert!(backdrop_call_succeeded(false, true, true));
    }

    #[test]
    fn extreme_accents_stay_readable_as_match_text() {
        for (dark, rgb) in [(false, 0xFFFFFF), (true, 0x000000)] {
            let mut palette = Palette::new(dark, false);
            palette.accent = rgba(rgb, 1.0);
            palette.update_match_text();
            let base = palette.background;
            let row = palette.row_selected;
            let selected = D2D1_COLOR_F {
                r: base.r + (row.r - base.r) * row.a,
                g: base.g + (row.g - base.g) * row.a,
                b: base.b + (row.b - base.b) * row.a,
                a: 1.0,
            };
            for background in [base, selected] {
                assert!(contrast(luminance(palette.match_text), luminance(background)) >= 4.5);
            }
        }
    }

    #[test]
    fn transparency_runs_from_opaque_through_the_themes_fill_to_clear() {
        for usual in [usual_fill(false), usual_fill(true)] {
            assert_eq!(fill_alpha(usual, 0), 1.0);
            assert!((fill_alpha(usual, USUAL_TRANSPARENCY) - usual).abs() < 1e-6);
            assert_eq!(fill_alpha(usual, 100), 0.0);
            assert!(fill_alpha(usual, 30) > fill_alpha(usual, 50));
            assert!(fill_alpha(usual, 70) > fill_alpha(usual, 90));
        }
    }

    #[test]
    fn a_chosen_highlight_is_lifted_in_the_dark_theme() {
        assert_eq!(mix(0x000000, 0xFFFFFF, 0.4), 0x666666);
        assert_eq!(mix(0x73559C, 0x73559C, 0.4), 0x73559C);
        set_highlight(Some(0x0F6CBD));
        assert_eq!(accent_for(false), 0x0F6CBD);
        assert_eq!(accent_for(true), mix(0x0F6CBD, 0xFFFFFF, 0.4));
        set_highlight(None);
        assert_eq!(highlight(), None);
    }

    #[test]
    fn accent_shades_come_from_the_palette_by_theme() {
        let mut shades = [0u8; 32];
        shades[4..8].copy_from_slice(&[0xB9, 0xA2, 0xDA, 0]);
        shades[16..20].copy_from_slice(&[0x73, 0x55, 0x9C, 0]);
        assert_eq!(accent_shade(&shades, true), Some(0xB9A2DA));
        assert_eq!(accent_shade(&shades, false), Some(0x73559C));
        assert_eq!(accent_shade(&shades[..8], false), None);
    }

    #[test]
    fn tints_parse_with_and_without_alpha() {
        assert_eq!(
            Tint::parse("#1E3A8A"),
            Some(Tint {
                rgb: 0x1E3A8A,
                alpha: None
            })
        );
        let tint = Tint::parse(" #ff000080 ").unwrap();
        assert_eq!(tint.rgb, 0xFF0000);
        assert!((tint.alpha.unwrap() - 128.0 / 255.0).abs() < 1e-6);
        for bad in ["", "1E3A8A", "#12345", "#1234567", "#GGGGGG", "#123456789"] {
            assert_eq!(Tint::parse(bad), None, "{bad}");
        }
    }

    #[test]
    fn tints_choose_readable_text() {
        assert!(Tint::parse("#000000").unwrap().is_dark());
        assert!(Tint::parse("#1E3A8A").unwrap().is_dark());
        assert!(!Tint::parse("#FFFFFF").unwrap().is_dark());
        assert!(!Tint::parse("#FDE047").unwrap().is_dark());
        // Light text on a dark tint, whatever the theme says.
        let palette = Palette::with_tint(false, true, Tint::parse("#101010"));
        assert!(palette.text.r > 0.5);
        // The default strength over the light theme's fill at the default transparency.
        let fill = glass_alpha(usual_fill(false), DEFAULT_TRANSPARENCY);
        assert!((palette.background.a - (Tint::DEFAULT_ALPHA + fill * (1.0 - Tint::DEFAULT_ALPHA))).abs() < 1e-6);
        // A solid surface is always opaque.
        assert_eq!(
            Palette::with_tint(true, false, Tint::parse("#10101040")).background.a,
            1.0
        );
    }

    #[test]
    fn a_faint_tint_keeps_the_themes_text() {
        // Black at 6% over the light theme's acrylic: dark text, as the theme has.
        let faint = Tint::parse("#00000010");
        assert!(Palette::with_tint(false, true, faint).text.r < 0.5);
        assert!(Palette::with_tint(true, true, faint).text.r > 0.5);
        // At full strength the color decides, even if transparency is unavailable.
        assert!(Palette::with_tint(false, true, Tint::parse("#000000FF")).text.r > 0.5);
        assert!(Palette::with_tint(false, false, faint).text.r < 0.5);
    }

    #[test]
    fn only_acrylic_shows_through_a_tint() {
        use crate::config::Backdrop;
        let tint = Tint::parse("#1E3A8A1A").unwrap();
        assert_eq!(tint.on(Backdrop::Acrylic), tint);
        for backdrop in [Backdrop::Mica, Backdrop::Solid] {
            let palette = Palette::with_tint(true, true, Some(tint.on(backdrop)));
            assert_eq!(palette.background.a, 1.0);
        }
    }

    #[test]
    fn the_color_lies_over_the_themes_acrylic_at_its_strength() {
        let close = |a: D2D1_COLOR_F, b: D2D1_COLOR_F| {
            (a.r - b.r).abs() < 1e-5 && (a.g - b.g).abs() < 1e-5 && (a.b - b.b).abs() < 1e-5 && (a.a - b.a).abs() < 1e-5
        };
        for dark in [true, false] {
            let theme = Palette::new(dark, true);
            // No strength: the theme's own acrylic, accent and fill.
            let none = Palette::with_tint(dark, true, Tint::parse("#1E3A8A00"));
            assert!(close(none.background, theme.background) && close(none.acrylic_tint, theme.acrylic_tint));
            // Full strength: the color alone.
            let full = Palette::with_tint(dark, true, Tint::parse("#1E3A8AFF"));
            assert!(close(full.background, rgba(0x1E3A8A, 1.0)));
            // In between, more strength covers more of the theme.
            let low = Palette::with_tint(dark, true, Tint::parse("#1E3A8A33")).background;
            let high = Palette::with_tint(dark, true, Tint::parse("#1E3A8ACC")).background;
            assert!(theme.background.a < low.a && low.a < high.a && high.a < 1.0);
        }
        // The accent keeps the theme's usual strength.
        assert_eq!((Palette::new(true, true).acrylic_tint.a * 255.0).round(), 112.0);
    }
    #[test]
    fn opaque_fallback_preserves_tint_strength_and_theme() {
        // Expected RGB bytes are the visible composite over #1F1E24 or #F7F7FA.
        for (dark, tint, rgb) in [
            (true, "#00000010", [29., 28., 34.]),
            (true, "#FFFFFF10", [45., 44., 50.]),
            (true, "#00000000", [31., 30., 36.]),
            (true, "#FFFFFFFF", [255., 255., 255.]),
            (false, "#00000010", [232., 232., 234.]),
            (false, "#FFFFFF10", [248., 248., 250.]),
            (false, "#00000000", [247., 247., 250.]),
            (false, "#FFFFFFFF", [255., 255., 255.]),
            (true, "#FFFFFF80", [143., 143., 146.]),
            (false, "#00000080", [123., 123., 125.]),
        ] {
            let actual = Palette::with_tint(dark, false, Tint::parse(tint)).background;
            assert_eq!([actual.r, actual.g, actual.b].map(|c| (c * 255.).round()), rgb);
            assert_eq!(actual.a, 1.);
        }
        for dark in [false, true] {
            let contrast = Tint::parse(if dark { "#FFFFFF80" } else { "#00000080" });
            assert_ne!(Palette::with_tint(dark, true, contrast).text.r > 0.5, dark);
            assert_eq!(Palette::with_tint(dark, true, None).text.r > 0.5, dark);
        }
    }
}

/// The material inputs whose changes require DWM calls.
#[derive(Clone, Copy, PartialEq)]
pub struct MaterialKey(
    pub bool,
    pub crate::config::Backdrop,
    pub Option<Tint>,
    pub bool,
    /// The effective highlight colour, including the Windows accent.
    pub u32,
    /// The transparency, likewise.
    pub u32,
);

impl MaterialKey {
    pub fn adaptive_glass(self) -> bool {
        self.2.is_none() && self.1 != crate::config::Backdrop::Solid && self.3
    }

    pub fn new(dark: bool, backdrop: crate::config::Backdrop, tint: Option<Tint>) -> Self {
        Self(
            dark,
            backdrop,
            tint,
            transparency_available(),
            accent_for(dark),
            transparency(),
        )
    }
}

/// Classify the borrowed broadcast payload before any modal-loop deferral.
pub unsafe fn filter_broadcast(
    msg: u32,
    wp: windows::Win32::Foundation::WPARAM,
    lp: windows::Win32::Foundation::LPARAM,
) -> Option<u32> {
    use windows::Win32::UI::WindowsAndMessaging::*;
    if msg == WM_SETTINGCHANGE {
        let name = if lp.0 == 0 {
            None
        } else {
            unsafe { windows::core::PCWSTR(lp.0 as _).to_string().ok() }
        };
        if name.as_deref().is_some_and(|name| name.eq_ignore_ascii_case("intl")) {
            Some(WM_SETTINGCHANGE)
        } else {
            setting_message(wp.0, name.as_deref() == Some("ImmersiveColorSet"))
        }
    } else if msg == WM_POWERBROADCAST && wp.0 != PBT_APMPOWERSTATUSCHANGE as usize {
        // Only a power status change can be battery saver turning on or off.
        None
    } else {
        Some(msg)
    }
}

/// Windows' Ease of Access preference for client-area animations. Without
/// them the dock's slides and the launcher's morph jump to their end.
pub fn animations_enabled() -> bool {
    use windows::Win32::UI::WindowsAndMessaging::{
        SPI_GETCLIENTAREAANIMATION, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, SystemParametersInfoW,
    };
    use windows::core::BOOL;
    let mut enabled = BOOL(0);
    let result = unsafe {
        SystemParametersInfoW(
            SPI_GETCLIENTAREAANIMATION,
            0,
            Some((&raw mut enabled).cast()),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
    };
    result.map_or(true, |()| enabled.as_bool())
}

fn setting_message(action: usize, immersive: bool) -> Option<u32> {
    use windows::Win32::UI::WindowsAndMessaging::*;
    if immersive {
        Some(WM_THEMECHANGED)
    } else if action == SPI_SETWORKAREA.0 as usize || action == SPI_SETCLIENTAREAANIMATION.0 as usize {
        // The work area, for the taskbar, and animation effects, for the dock.
        Some(WM_SETTINGCHANGE)
    } else {
        None
    }
}

#[cfg(test)]
mod broadcast_tests {
    use super::*;
    use windows::Win32::UI::WindowsAndMessaging::*;
    #[test]
    fn only_theme_work_area_and_animation_settings_trigger_work() {
        assert_eq!(setting_message(0, false), None);
        assert_eq!(setting_message(SPI_SETMOUSE.0 as usize, false), None);
        for action in [SPI_SETWORKAREA, SPI_SETCLIENTAREAANIMATION] {
            assert_eq!(setting_message(action.0 as usize, false), Some(WM_SETTINGCHANGE));
        }
        assert_eq!(setting_message(0, true), Some(WM_THEMECHANGED));
    }
}
