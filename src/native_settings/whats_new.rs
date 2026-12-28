//! The release tour, drawn on the same paper and controls as Settings.
use super::*;
use crate::{
    motion,
    plugins::store::Channel,
    whats_new_seen::{self, Release, Slide},
};
use plugin_store::{Action, Browse, Offer};
use std::{
    collections::{BTreeSet, VecDeque},
    time::{Duration, Instant},
};

pub(in crate::native_settings) const ANIMATION_TIMER: usize = 46;
const FOCUS_TIMER: &str = "focus-timer@wisp";
const OFFICIAL: [&str; 6] = [
    FOCUS_TIMER,
    "media@wisp",
    "notes@wisp",
    "system-monitor@wisp",
    "tray-list@wisp",
    "labelled-icons@wisp",
];
const CARD_TOP: f32 = 170.;
const CARD_HEIGHT: f32 = 68.;
const GAP: f32 = 10.;
const CARD_END: f32 = CARD_TOP + 3. * CARD_HEIGHT + 2. * GAP;
const HOLD: Duration = motion::BASE;
const TOTAL: Duration = Duration::from_millis(
    (HOLD.as_millis() + motion::BASE.as_millis() + motion::TRAVEL.as_millis() + motion::SETTLE.as_millis()) as u64,
);
/// How long a finished figure stays still before it plays back.
const REST: Duration = Duration::from_millis(1400);

pub(in crate::native_settings) struct Tour {
    release: &'static Release,
    step: usize,
    about: bool,
    selected: BTreeSet<PluginId>,
    queue: VecDeque<PluginId>,
    working: Option<PluginId>,
    failed: BTreeSet<PluginId>,
    started: Option<Instant>,
    animating: bool,
}

impl Tour {
    pub(in crate::native_settings) fn new(release: &'static Release, upgrade: bool, about: bool) -> Self {
        let mut tour = Self {
            release,
            step: 0,
            about,
            selected: BTreeSet::new(),
            queue: VecDeque::new(),
            working: None,
            failed: BTreeSet::new(),
            started: None,
            animating: false,
        };
        if upgrade && release.version == "1.0.0" {
            tour.select_focus_timer();
        }
        tour
    }

    pub(in crate::native_settings) fn select_focus_timer(&mut self) {
        self.selected.extend(PluginId::parse(FOCUS_TIMER));
    }

    fn slide(&self) -> Slide {
        self.release.slides[self.step]
    }

    fn last(&self) -> bool {
        self.step + 1 == self.release.slides.len()
    }

    fn busy(&self) -> bool {
        self.working.is_some() || !self.queue.is_empty()
    }

    fn card(&self, offer: Offer<'_>, installed: bool) -> Card {
        let id = offer.id;
        if self.working == Some(id) {
            Card::Status("Adding…")
        } else if self.queue.contains(&id) {
            Card::Status("Queued")
        } else if self.failed.contains(&id) {
            Card::Retry
        } else if installed {
            Card::Status("Added")
        } else if !offer.compatible {
            Card::Status("Incompatible")
        } else {
            Card::Pick(self.selected.contains(&id))
        }
    }

    fn elapsed(&self) -> Duration {
        #[cfg(debug_assertions)]
        if let Some(ms) = shot::tour_time() {
            return Duration::from_millis(ms.into());
        }
        self.started.map_or(TOTAL, |start| motion::since(start, Instant::now()))
    }
}

enum Card {
    Pick(bool),
    Status(&'static str),
    Retry,
}

impl Settings {
    pub(in crate::native_settings) fn start_tour(&mut self, about: bool) {
        self.commit_text();
        self.flush_slider();
        self.flush_color();
        self.cancel_plugin_prompt(false);
        self.leave_tour();
        self.welcome = None;
        self.recording = None;
        self.filter.clear();
        self.scroll = 0.;
        self.focus = None;
        let release = whats_new_seen::manual_release();
        self.tour = Some(Tour::new(release, false, about));
        if !self.preview {
            whats_new_seen::opened(release);
        }
        self.rebuild();
    }

    /// The tour has the focus, so the user has seen it.
    pub(in crate::native_settings) fn tour_reached(&self) {
        if let Some(tour) = self.tour.as_ref().filter(|_| !self.preview) {
            whats_new_seen::opened(tour.release);
        }
    }

    pub(in crate::native_settings) fn leave_tour(&mut self) {
        if self.tour.take().is_some() {
            self.sync_tour_motion();
        }
    }

    pub(in crate::native_settings) fn tour_shows_plugins(&self) -> bool {
        self.tour.as_ref().is_some_and(|tour| tour.slide() == Slide::Plugins)
    }

    fn tour_offers(&self) -> impl Iterator<Item = Offer<'_>> {
        let index = self.plugin_store.ready();
        OFFICIAL.into_iter().filter_map(move |id| {
            let offer = index?
                .offer(PluginId::parse(id)?)
                .filter(|offer| offer.channel == Channel::Official)?;
            Some(offer)
        })
    }

    fn selected_offers(&self, tour: &Tour) -> VecDeque<PluginId> {
        let Some(installed) = &self.installed_plugins else {
            return VecDeque::new();
        };
        self.tour_offers()
            .filter(|offer| {
                matches!(
                    tour.card(*offer, installed.contains_key(offer.id.as_str())),
                    Card::Pick(true)
                )
            })
            .map(|offer| offer.id)
            .collect()
    }

    pub(in crate::native_settings) fn tour_action(&mut self, control: &str) -> bool {
        if control == "whats-new" {
            self.start_tour(true);
            return true;
        }
        let Some(tour) = &self.tour else { return false };
        match control {
            "tour-add" => {
                let queue = self.selected_offers(tour);
                let tour = self.tour.as_mut().unwrap();
                tour.selected.clear();
                tour.queue = queue;
                self.next_tour_install();
            }
            "tour-reload" => self.fetch_plugins(),
            "tour-back" => self.tour_step(tour.step - 1),
            "tour-next" if !tour.last() => self.tour_step(tour.step + 1),
            "tour-next" if tour.about => self.show_page(ABOUT),
            "tour-next" => unsafe {
                let _ = PostMessageW(Some(self.hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
            },
            _ => {
                let Some(id) = control.strip_prefix("tour-plugin:").and_then(PluginId::parse) else {
                    return false;
                };
                let tour = self.tour.as_mut().unwrap();
                if tour.failed.contains(&id) {
                    tour.queue.push_back(id);
                    self.next_tour_install();
                } else if !tour.selected.remove(&id) {
                    tour.selected.insert(id);
                }
            }
        }
        self.rebuild();
        true
    }

    pub(in crate::native_settings) fn next_tour_install(&mut self) {
        if self.plugin_store.editing.is_none()
            && let Some(tour) = self.tour.as_mut()
            && let Some(id) = tour.queue.pop_front()
        {
            tour.working = Some(id);
            self.edit_plugin(id, Action::Install);
        }
    }

    pub(in crate::native_settings) fn tour_install_done(&mut self, id: PluginId, action: Action, ok: bool) {
        let Some(tour) = self
            .tour
            .as_mut()
            .filter(|tour| tour.working == Some(id) && action == Action::Install)
        else {
            return;
        };
        tour.working = None;
        if ok {
            tour.failed.remove(&id);
        } else {
            tour.failed.insert(id);
        }
        if !tour.busy() && tour.failed.is_empty() && !tour.last() {
            let next = tour.step + 1;
            self.tour_step(next);
        }
    }

    fn tour_step(&mut self, step: usize) {
        if let Some(tour) = &mut self.tour {
            tour.step = step;
            tour.started = if motion::reduced() { None } else { Some(Instant::now()) };
        }
        self.focus = None;
        self.scroll = 0.;
        self.sync_tour_motion();
    }

    pub(in crate::native_settings) fn sync_tour_motion(&mut self) {
        let Some(tour) = &mut self.tour else {
            unsafe {
                let _ = KillTimer(Some(self.hwnd), ANIMATION_TIMER);
            }
            return;
        };
        let visible = unsafe { IsWindowVisible(self.hwnd).as_bool() && !IsIconic(self.hwnd).as_bool() };
        let moving = visible && tour.slide() != Slide::Plugins && tour.started.is_some() && !motion::reduced();
        unsafe {
            if moving {
                // One long wait covers the pause, so a resting figure costs nothing.
                let wait = frame_wait(tour.elapsed()).as_millis() as u32;
                tour.animating = SetTimer(Some(self.hwnd), ANIMATION_TIMER, wait, None) != 0;
            } else if tour.animating {
                let _ = KillTimer(Some(self.hwnd), ANIMATION_TIMER);
                tour.animating = false;
            }
            if motion::reduced() {
                tour.started = None;
            }
        }
    }

    pub(in crate::native_settings) fn layout_tour(&mut self) {
        self.dismiss_tooltip();
        self.hover = None;
        let focused = self.focus.and_then(|i| self.controls.get(i)).map(|row| row.id.clone());
        let tour = self.tour.as_ref().unwrap();
        let (left, right) = edges(self.width);
        let mut rows = vec![Control::new("", "", "", Kind::Heading, false); SIDEBAR_COUNT];
        let footer = if tour.slide() == Slide::Plugins {
            let busy = tour.busy() || self.plugin_store.editing.is_some();
            if let Some(installed) = &self.installed_plugins {
                for (slot, offer) in self.tour_offers().enumerate() {
                    let (kind, enabled) = match tour.card(offer, installed.contains_key(offer.id.as_str())) {
                        Card::Pick(selected) => (Kind::Toggle(selected), !busy),
                        Card::Status(status) => (Kind::Button(status.into()), false),
                        Card::Retry => (Kind::Button("Try again".into()), !busy),
                    };
                    let mut card = Control::new(
                        &format!("tour-plugin:{}", offer.id.as_str()),
                        offer.name,
                        offer.description,
                        kind,
                        enabled,
                    )
                    .with_plugin_tile(offer.id.as_str(), offer.icon.cloned().map(PluginImage::Store));
                    card.rect = card_bounds(left, right, slot);
                    rows.push(card);
                }
            }
            if rows.len() == SIDEBAR_COUNT
                && matches!(self.plugin_store.browse, Browse::Failed | Browse::Ready(_))
                && self.installed_plugins.is_some()
            {
                button(
                    &mut rows,
                    "tour-reload",
                    "Try again",
                    rect(left, 218., left + 100., 252.),
                    true,
                );
            }
            let count = self.selected_offers(tour).len();
            let y = (self.height - 56.).max(CARD_END + 42.);
            let label = match count {
                0 => "Add".into(),
                1 => "Add 1 plugin".into(),
                _ => format!("Add {count} plugins"),
            };
            let secondary = if tour.last() {
                "Done"
            } else if tour.failed.is_empty() {
                "Skip"
            } else {
                "Next"
            };
            button(
                &mut rows,
                "tour-next",
                secondary,
                rect(right - 211., y, right - 127., y + 34.),
                !busy,
            );
            button(
                &mut rows,
                "tour-add",
                &label,
                rect(right - 117., y, right, y + 34.),
                !busy && count != 0,
            );
            y
        } else {
            let y = (self.height - 56.).max(406.);
            if tour.step != 0 {
                button(
                    &mut rows,
                    "tour-back",
                    "Back",
                    rect(right - 178., y, right - 94., y + 34.),
                    true,
                );
            }
            button(
                &mut rows,
                "tour-next",
                if tour.last() { "Done" } else { "Next" },
                rect(right - 84., y, right, y + 34.),
                true,
            );
            y
        };
        self.focus = focused.and_then(|id| rows.iter().position(|row| row.id == id && row.focusable()));
        self.controls = rows;
        self.extent = footer + 56.;
        self.scroll = self.scroll.clamp(0., (self.extent - self.height).max(0.));
    }
}

fn edges(width: f32) -> (f32, f32) {
    let left = INSET.max((width - 640.) / 2.);
    (left, width - left)
}

fn card_bounds(left: f32, right: f32, slot: usize) -> D2D_RECT_F {
    let width = (right - left - GAP) / 2.;
    let x = left + (slot % 2) as f32 * (width + GAP);
    let y = CARD_TOP + (slot / 2) as f32 * (CARD_HEIGHT + GAP);
    rect(x, y, x + width, y + CARD_HEIGHT)
}

fn button(rows: &mut Vec<Control>, id: &str, label: &str, bounds: D2D_RECT_F, enabled: bool) {
    let mut control = Control::new(id, "", "", Kind::Button(label.into()), enabled);
    control.rect = bounds;
    rows.push(control);
}

impl Canvas<'_> {
    pub(super) fn step_marks(&self, step: usize, count: usize, right: f32, y: f32) {
        for i in 0..count {
            let x = right + 4. - (count - i) as f32 * 26.;
            self.fill(
                rect(x, y - 1., x + 22., y + 1.),
                1.,
                if i <= step {
                    &self.palette.text
                } else {
                    &self.palette.divider
                },
            );
        }
    }

    pub(super) fn draw_tour(&self, scene: &Scene<'_>, tour: &Tour) {
        let p = &self.palette;
        let (left, right) = edges(scene.size.0);
        let (heading, lead) = match tour.slide() {
            Slide::Plugins => (
                "plugins.",
                "Wisp 1.0 lets you add to the dock and the launcher. Pick what you want.",
            ),
            Slide::Arrange => (
                "arrange.",
                "Press and hold anything in the dock, then drag it where you want it.",
            ),
            Slide::Smoother => ("smoother.", "The dock and launcher now move as one."),
        };
        self.draw_text(
            heading,
            rect(left, 30., right, 118.),
            &self.fm.title,
            &p.text,
            None,
            -2.9,
        );
        unsafe {
            self.target.rt.PushAxisAlignedClip(
                &rect(0., HEADER, scene.size.0, scene.size.1),
                D2D1_ANTIALIAS_MODE_PER_PRIMITIVE,
            );
        }
        let y = |value: f32| value - scene.scroll;
        self.text(lead, rect(left, y(124.), right, y(151.)), &self.fm.prompt, &p.subtext);
        if tour.slide() == Slide::Plugins {
            self.text(
                "The focus timer from earlier versions is now the Focus Timer plugin.",
                rect(left, y(CARD_END + 10.), right, y(CARD_END + 34.)),
                &self.fm.small,
                &p.subtext,
            );
            let rows = &scene.rows[SIDEBAR_COUNT..];
            if rows.iter().any(|row| row.id == "tour-reload") {
                self.text(
                    "Couldn't load plugins.",
                    rect(left, y(174.), right, y(202.)),
                    &self.fm.body,
                    &p.subtext,
                );
            } else if !rows.iter().any(|row| row.plugin_tile.is_some()) {
                for slot in 0..OFFICIAL.len() {
                    let mut r = card_bounds(left, right, slot);
                    r.top = y(r.top);
                    r.bottom = y(r.bottom);
                    self.outline(r, 9., 1., &p.divider);
                    self.fill(
                        rect(r.left + 14., r.top + 18., r.left + 46., r.top + 50.),
                        7.,
                        &p.divider,
                    );
                    self.fill(
                        rect(r.left + 58., r.top + 21., r.left + 131., r.top + 29.),
                        4.,
                        &p.divider,
                    );
                    self.fill(
                        rect(r.left + 58., r.top + 42., r.right - 50., r.top + 47.),
                        2.5,
                        &p.divider,
                    );
                }
            }
        } else {
            let figure = rect(left, y(170.), right, y(386.));
            self.outline(figure, 12., 1., &p.divider);
            match tour.slide() {
                Slide::Arrange => self.arrange_figure(figure, tour.elapsed()),
                Slide::Smoother => self.smoother_figure(figure, tour.elapsed()),
                Slide::Plugins => unreachable!(),
            }
        }
        for (index, c) in scene.rows.iter().enumerate().skip(SIDEBAR_COUNT) {
            let r = rect(c.rect.left, y(c.rect.top), c.rect.right, y(c.rect.bottom));
            let hovered = c.enabled && (scene.hover == Some(index) || scene.pressed == Some(index));
            if let Some(tile) = &c.plugin_tile {
                self.tour_card(scene, c, tile, r, hovered);
            } else if let Kind::Button(label) = &c.kind {
                let primary = c.id == "tour-add" || (tour.slide() != Slide::Plugins && c.id == "tour-next");
                let foreground = if primary && c.enabled && !hovered {
                    self.fill(r, 7., &p.text);
                    &p.background_solid
                } else {
                    self.chip_state(r, 7., hovered);
                    if c.enabled { &p.text } else { &p.placeholder }
                };
                self.text(label, r, &self.fm.center, foreground);
                if c.id == "tour-next" {
                    self.step_marks(tour.step, tour.release.slides.len(), left + 74., r.top + 17.);
                }
            }
            if scene.focus == Some(index) && scene.focus_visible {
                self.outline(
                    rect(r.left - 2., r.top - 2., r.right + 2., r.bottom + 2.),
                    9.,
                    1.5,
                    &p.accent,
                );
            }
        }
        unsafe { self.target.rt.PopAxisAlignedClip() };
        if scene.extent > scene.size.1 {
            let area = (scene.size.1 - HEADER).max(0.);
            let total = scene.extent - HEADER;
            let top = HEADER + scene.scroll / total * area;
            self.fill(
                rect(scene.size.0 - 7., top, scene.size.0 - 4., top + area * area / total),
                1.5,
                &p.scrollbar,
            );
        }
    }

    fn tour_card(&self, scene: &Scene<'_>, c: &Control, tile: &PluginTile, r: D2D_RECT_F, hovered: bool) {
        let p = &self.palette;
        let picked = matches!(c.kind, Kind::Toggle(true));
        let failed = matches!(&c.kind, Kind::Button(label) if label == "Try again");
        if hovered || picked {
            self.fill(r, 9., &p.tile);
        }
        self.outline(r, 9., 1., if picked { &p.accent } else { &p.divider });
        let pixels = match &tile.image {
            Some(PluginImage::Installed(pixels)) => Some(pixels),
            Some(PluginImage::Store(source)) => scene.plugin_icons.get(&source.sha256),
            None => None,
        };
        self.plugin_icon(r.left + 14., (r.top + r.bottom) / 2. - 16., 32., tile, pixels);
        let x = r.left + 58.;
        let end = r.right - 14.;
        let label_end = if matches!(c.kind, Kind::Toggle(_)) {
            end - 25.
        } else {
            end - 72.
        };
        self.row_text(
            &c.label,
            rect(x, r.top + 14., label_end, r.top + 34.),
            &self.fm.plugin_name,
            &p.text,
        );
        let (line, ink) = if failed {
            ("Couldn't add", &p.warning)
        } else {
            (c.hint.as_str(), &p.subtext)
        };
        self.row_text(line, rect(x, r.top + 34., end, r.top + 54.), &self.fm.plugin_line, ink);
        match &c.kind {
            Kind::Toggle(on) => {
                let x = end - 9.;
                let y = r.top + 24.;
                if *on {
                    self.disc(x, y, 9., &p.accent);
                    let ink = if self.dark {
                        &p.background_solid
                    } else {
                        &color(0xFFFFFF, 1.)
                    };
                    self.line(point(x - 4., y), point(x - 1., y + 3.), 1.5, ink);
                    self.line(point(x - 1., y + 3.), point(x + 4., y - 3.), 1.5, ink);
                } else {
                    self.outline(rect(x - 9., y - 9., x + 9., y + 9.), 9., 1., &p.placeholder);
                }
            }
            Kind::Button(label) if failed => {
                let retry = rect(end - 72., r.top + 11., end, r.top + 37.);
                self.chip_state(retry, 6., hovered);
                self.text(label, retry, &self.fm.center, &p.text);
            }
            Kind::Button(label) => self.text(
                label,
                rect(label_end, r.top + 14., end, r.top + 34.),
                &self.fm.number,
                &p.subtext,
            ),
            _ => {}
        }
    }

    fn arrange_figure(&self, r: D2D_RECT_F, time: Duration) {
        let p = &self.palette;
        let cx = (r.left + r.right) / 2.;
        let y = r.top + 121.;
        let x = cx - 100.;
        let (time, back) = leg(time);
        let lift = progress(time, HOLD, motion::BASE);
        let travel = progress(time, HOLD + motion::BASE, motion::TRAVEL);
        let settle = progress(time, HOLD + motion::BASE + motion::TRAVEL, motion::SETTLE);
        self.chip(rect(cx - 130., y - 8., cx + 130., y + 48.), 16.);
        for i in 0..5 {
            let at = x + i as f32 * 50.;
            self.fill(rect(at - 18., y + 2., at + 18., y + 38.), 8., &p.divider);
        }
        for i in 0..5 {
            self.disc(x + 50. + i as f32 * 25., y - 16., 1.5, &p.placeholder);
        }
        let (from, to) = if back { (x + 150., x + 50.) } else { (x + 50., x + 150.) };
        self.disc(x, y + 20., 8., &p.subtext);
        self.fill(rect(x + 93., y + 13., x + 107., y + 27.), 3., &p.subtext);
        self.fill(rect(x + 191., y + 17., x + 209., y + 23.), 3., &p.subtext);
        let offset = from + (to - from) * travel;
        let top = y + 2. - 44. * lift * (1. - settle);
        self.chip(rect(offset - 18., top, offset + 18., top + 36.), 8.);
        self.disc(offset, top + 18., 8., &p.accent);
    }

    fn smoother_figure(&self, r: D2D_RECT_F, time: Duration) {
        let p = &self.palette;
        let cx = (r.left + r.right) / 2.;
        let base = r.bottom - 38.;
        let (time, back) = leg(time);
        let expand = progress(time, HOLD + motion::BASE, motion::TRAVEL);
        let expand = if back { 1. - expand } else { expand };
        let half = 100. + 34. * expand;
        let top = base - 42. - 104. * expand;
        self.chip(rect(cx - half, top, cx + half, base), 14.);
        for i in -2..=2 {
            let x = cx + i as f32 * 35.;
            self.fill(rect(x - 12., base - 33., x + 12., base - 9.), 6., &p.divider);
            self.disc(x, base - 21., 4., if i == 0 { &p.accent } else { &p.subtext });
        }
        if expand > 0.5 {
            let ink = D2D1_COLOR_F {
                a: (expand - 0.5) * 2. * p.subtext.a,
                ..p.subtext
            };
            let line = D2D1_COLOR_F {
                a: (expand - 0.5) * 2. * p.divider.a,
                ..p.divider
            };
            self.outline(
                rect(cx - half + 15., top + 13., cx + half - 15., top + 37.),
                7.,
                1.,
                &line,
            );
            self.disc(cx - half + 30., top + 25., 3., &ink);
            for i in 0..2 {
                let y = top + 52. + i as f32 * 21. * expand;
                self.fill(rect(cx - half + 17., y, cx + half - 17., y + 15.), 4., &line);
                self.fill(
                    rect(cx - half + 25., y + 6., cx - half + 80. + i as f32 * 27., y + 9.),
                    1.5,
                    &ink,
                );
            }
        }
    }
}

/// The time within the current leg, and whether that leg plays back to the start.
fn leg(time: Duration) -> (Duration, bool) {
    let leg = (TOTAL + REST).as_millis();
    let time = time.as_millis();
    (Duration::from_millis((time % leg) as u64), time / leg % 2 == 1)
}

fn frame_wait(time: Duration) -> Duration {
    let (time, _) = leg(time);
    let wait = if time < TOTAL {
        HOLD.saturating_sub(time)
    } else {
        TOTAL + REST + HOLD - time
    };
    wait.max(Duration::from_millis(16))
}

fn progress(time: Duration, start: Duration, duration: Duration) -> f32 {
    motion::enter(time.saturating_sub(start).as_secs_f32() / duration.as_secs_f32())
}

#[test]
fn figures_loop_there_and_back_and_rest_without_frames() {
    let cycle = TOTAL + REST;
    assert_eq!(leg(TOTAL), (TOTAL, false));
    assert_eq!(leg(cycle), (Duration::ZERO, true));
    assert_eq!(leg(cycle * 2), (Duration::ZERO, false));
    assert_eq!(frame_wait(HOLD), Duration::from_millis(16));
    assert_eq!(frame_wait(TOTAL), REST + HOLD);
}
