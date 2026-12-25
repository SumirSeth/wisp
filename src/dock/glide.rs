//! Carries the dock from one layout to the next. Every block of the row and
//! the dock's own length are read from one clock, so the dock moves as one
//! piece: a block that stays slides, one that arrives opens its place as it
//! fades in, one that leaves closes it, and one that changes size grows or
//! shrinks between its neighbours. A change midway goes on from what shows.

use super::logic::{RowLayout, Section};
use super::*;
use crate::motion::{BASE, Curve, TRAVEL, Tween};

/// Text that changes again this soon is a readout, not a new card.
const READOUT: Duration = Duration::from_millis(1500);

/// A place along the dock, in DIPs: a section's, from the dock's middle, or a
/// labelled button's, from the start of the apps.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Block<K = Section> {
    pub key: K,
    pub left: f32,
    pub width: f32,
    pub opacity: f32,
    /// Its content is wider or narrower than its place.
    pub resizing: bool,
}

/// A labelled button: its app, and its window unless it is a pin without one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ButtonKey {
    pub app: u64,
    pub window: isize,
}

impl<K: Copy + PartialEq> Block<K> {
    fn right(self) -> f32 {
        self.left + self.width
    }

    /// The gap this block opens from, or closes into, at `left`.
    fn closed(self, left: f32) -> Self {
        Self {
            left,
            width: 0.0,
            opacity: 0.0,
            ..self
        }
    }

    fn between(from: Self, to: Self, level: f32) -> Self {
        let between = |from: f32, to: f32| from + (to - from) * level;
        Self {
            key: to.key,
            left: between(from.left, to.left),
            width: between(from.width, to.width),
            opacity: between(from.opacity, to.opacity),
            resizing: level < 1.0 && from.width != to.width,
        }
    }
}

fn find<K: PartialEq>(blocks: &[Block<K>], key: K) -> Option<&Block<K>> {
    blocks.iter().find(|block| block.key == key)
}

/// Where a block missing from `blocks` would open: before the block that
/// follows it in `order`, or after the one it follows.
fn gap<K: Copy + PartialEq>(blocks: &[Block<K>], order: &[Block<K>], at: usize) -> f32 {
    let here = |block: &Block<K>| find(blocks, block.key).copied();
    order[at + 1..]
        .iter()
        .find_map(here)
        .map(|next| next.left)
        .or_else(|| order[..at].iter().rev().find_map(here).map(Block::right))
        .unwrap_or(order[at].left)
}

/// Both ends of every block that shows on the way, in row order.
fn runs<K: Copy + PartialEq>(from: &[Block<K>], to: &[Block<K>]) -> Vec<(Block<K>, Block<K>)> {
    let mut runs: Vec<_> = to
        .iter()
        .enumerate()
        .map(|(at, &block)| {
            let start = find(from, block.key)
                .copied()
                .unwrap_or_else(|| block.closed(gap(from, to, at)));
            (start, block)
        })
        .collect();
    for (at, &block) in from.iter().enumerate() {
        if find(to, block.key).is_some() {
            continue;
        }
        let mut before = from[..at].iter().rev();
        let place = before
            .find_map(|old| runs.iter().position(|(run, _)| run.key == old.key))
            .map_or(0, |found| found + 1);
        runs.insert(place, (block, block.closed(gap(to, from, at))));
    }
    runs
}

/// Where every block is, and how long the dock is, in DIPs.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Layout {
    pub along: f32,
    pub blocks: Vec<Block>,
    /// The labelled buttons that stay, in slot order, then the ones closing.
    pub buttons: Vec<Block<ButtonKey>>,
    /// How much of the rule between pinned and running apps shows.
    pub divider: f32,
}

impl Layout {
    pub fn of(row: RowLayout, scale: f32, along: f32, buttons: impl Iterator<Item = ButtonKey>) -> Self {
        let place = |key, left, width| Block {
            key,
            left,
            width,
            opacity: 1.0,
            resizing: false,
        };
        Self {
            along,
            blocks: row
                .sections(scale)
                .map(|(section, left, width)| place(section, left - along / 2.0, width))
                .collect(),
            buttons: Self::buttons(row, scale, 0.0, buttons),
            divider: f32::from(u8::from(row.apps.divider())),
        }
    }

    /// The row's apps as buttons, each moved along by `shift`.
    fn buttons(row: RowLayout, scale: f32, shift: f32, keys: impl Iterator<Item = ButtonKey>) -> Vec<Block<ButtonKey>> {
        let apps = row.section_left(Section::Apps, scale).unwrap_or_default();
        (1..=row.apps.count)
            .zip(keys)
            .map(|(slot, key)| Block {
                key,
                left: row.left(slot, scale) - apps + shift,
                width: row.button_step(slot, scale),
                opacity: 1.0,
                resizing: false,
            })
            .collect()
    }

    /// Lets plain icons slide apart into labelled buttons, and back. `icon` is
    /// how far a plain icon sits from the start of its slot, and `label` how
    /// far a labelled one does; `row` is the one with plain icons.
    fn follow_labels(
        &mut self,
        to: &mut Self,
        row: RowLayout,
        scale: f32,
        [icon, label]: [f32; 2],
        keys: impl Iterator<Item = ButtonKey>,
    ) {
        if self.buttons.is_empty() {
            self.buttons = Self::buttons(row, scale, icon - label, keys);
        } else {
            for button in &mut self.buttons {
                button.left += label - icon;
                button.width = row.apps.step(scale);
            }
            to.buttons = Self::buttons(row, scale, 0.0, keys);
        }
    }

    pub fn block(&self, section: Section) -> Option<&Block> {
        find(&self.blocks, section)
    }

    /// A labelled button that is closing.
    pub fn closing(&self, count: usize, key: ButtonKey) -> Option<&Block<ButtonKey>> {
        find(self.buttons.get(count..)?, key)
    }

    /// The pin that `key`'s window left behind, while its button shrinks.
    pub fn emptied(&self, count: usize, key: ButtonKey) -> Option<&Block<ButtonKey>> {
        self.buttons
            .iter()
            .take(count)
            .find(|button| button.resizing && button.key.app == key.app && button.key.window == 0)
    }

    /// Names a pin's button after the window it just gained, and a window's
    /// after the pin it leaves behind, so the button changes in place.
    fn follow_pins(&mut self, to: &Self) {
        for new in &to.buttons {
            if find(&self.buttons, new.key).is_some() {
                continue;
            }
            let same = |old: &&mut Block<ButtonKey>| {
                old.key.app == new.key.app
                    && (old.key.window == 0 || new.key.window == 0)
                    && find(&to.buttons, old.key).is_none()
            };
            if let Some(old) = self.buttons.iter_mut().find(same) {
                old.key = new.key;
            }
        }
    }

    /// The same blocks measured from the window's start, whose middle is at `middle`.
    pub fn placed(mut self, middle: f32) -> Self {
        for block in &mut self.blocks {
            block.left += middle;
        }
        self
    }
}

pub struct Glide {
    to: Layout,
    from: (f32, f32),
    runs: Vec<(Block, Block)>,
    buttons: Vec<(Block<ButtonKey>, Block<ButtonKey>)>,
    level: Tween,
}

impl Glide {
    /// `None` when nothing would move.
    pub fn new(from: &Layout, to: Layout, now: Instant) -> Option<Self> {
        if *from == to {
            return None;
        }
        let mut from = from.clone();
        from.follow_pins(&to);
        let mut buttons = runs(&from.buttons, &to.buttons);
        // Slots count the buttons that stay.
        buttons.sort_by_key(|(_, button)| find(&to.buttons, button.key).is_none());
        Some(Self {
            from: (from.along, from.divider),
            runs: runs(&from.blocks, &to.blocks),
            buttons,
            to,
            level: Tween::new(now, 0.0, 1.0, TRAVEL, Curve::Enter),
        })
    }

    /// Whether this ends in `layout`. Icons that just lost their labels slide
    /// as buttons, which the dock's own layout no longer has.
    fn reaches(&self, layout: &Layout, labelled: bool) -> bool {
        self.to.along == layout.along
            && self.to.blocks == layout.blocks
            && self.to.divider == layout.divider
            && (self.to.buttons == layout.buttons || !labelled)
    }

    pub fn done(&self, now: Instant) -> bool {
        self.level.done(now)
    }

    /// The dock's length alone: placing the window needs no layout.
    pub fn along(&self, now: Instant) -> f32 {
        self.from.0 + (self.to.along - self.from.0) * self.level.value(now)
    }

    pub fn at(&self, now: Instant) -> Layout {
        let level = self.level.value(now);
        let between = |from: f32, to: f32| from + (to - from) * level;
        Layout {
            along: self.along(now),
            divider: between(self.from.1, self.to.divider),
            blocks: (self.runs.iter())
                .map(|&(from, to)| Block::between(from, to, level))
                .collect(),
            buttons: (self.buttons.iter())
                .map(|&(from, to)| Block::between(from, to, level))
                .collect(),
        }
    }
}

impl State {
    pub(super) fn gliding(&self) -> bool {
        self.glide.is_some() || !self.card_fades.is_empty()
    }

    /// Notes the layout the dock now rests in, and glides there from the one
    /// that shows. It jumps when it isn't in view, moved to another screen, or
    /// Windows animations are off.
    pub(super) fn lay_out(&mut self, monitor: HMONITOR, along: i32) {
        let scale = self.scale();
        let count = if self.presenter.is_some() { self.count() } else { 0 };
        let buttons = (1..=count).filter_map(|slot| self.button_at(slot).map(|button| button.key()));
        let mut layout = Layout::of(self.row_layout(), self.layout_scale(), along as f32 / scale, buttons);
        let place = (monitor.0 as isize, self.edge, self.dpi, self.layout_scale().to_bits());
        let old = self.rest.replace(Rest {
            place,
            layout: layout.clone(),
            row: self.row_metrics(),
        });
        let now = self.sample_motion();
        let still = old.filter(|old| old.place == place).map(|old| (old.layout, old.row));
        let Some((still, row)) = still.filter(|_| {
            self.animations_enabled
                && self.visible
                && self.revealed
                && self.slide.is_none()
                && !self.suspended
                && unsafe { IsWindowVisible(self.hwnd) }.as_bool()
        }) else {
            self.drop_glide();
            return;
        };
        let labelled = self.presenter.is_some();
        if self
            .glide
            .as_ref()
            .is_some_and(|glide| glide.reaches(&layout, labelled))
        {
            // The window is placed for this sample next: the row follows it.
            self.show_glide(now);
            return;
        }
        let mut from = self.glide.as_ref().map_or(still, |glide| glide.at(now));
        if labelled == from.buttons.is_empty() {
            let icons = if labelled { row } else { self.row_metrics() };
            let scale = self.layout_scale();
            let inset = [
                (icons.apps.step(scale) - self.app_icon_size) / 2.0,
                presenter::PADDING * scale,
            ];
            let items = self.items.iter().skip(self.scroll);
            let keys = items.map(|item| presenter::ButtonView { item, window: None }.key());
            from.follow_labels(&mut layout, icons, scale, inset, keys);
        }
        let resting = self.glide.is_none();
        // A section still closing from the change before this one keeps its row.
        self.left_row = Some(self.left_row.map_or(row, |older| row.keeping(older)));
        let ends = [from.along, layout.along].map(|along| (along * self.scale()).round() as i32);
        self.glide = Glide::new(&from, layout, now);
        if self.glide.is_none() {
            self.drop_glide();
            return;
        }
        crate::flicker_log::note(
            crate::flicker_log::Event::Glide,
            [ends[0], ends[1], i32::from(!resting), 0, 0],
        );
        self.show_glide(now);
        if resting {
            self.pause_glass();
        }
        self.request_frame();
    }

    /// The dock's extent along its edge at rest: where it starts and its length.
    fn rest_span(&self) -> (i32, i32) {
        let start = if self.edge.vertical() { self.top } else { self.left };
        (start, self.along_px())
    }

    /// The same extent as it shows now, around the same middle.
    fn shown_span(&self) -> (i32, i32) {
        let (start, along) = self.rest_span();
        self.glide.as_ref().map_or((start, along), |glide| {
            let shown = (glide.along(self.motion_sample) * self.scale()).round() as i32;
            (start + (along - shown).div_euclid(2), shown)
        })
    }

    /// The window's corner now, before any slide.
    pub(super) fn corner(&self) -> (i32, i32) {
        let (start, _) = self.shown_span();
        if self.edge.vertical() {
            (self.left, start)
        } else {
            (start, self.top)
        }
    }

    pub(super) fn shown_rect(&self) -> RECT {
        let (left, top) = self.corner();
        let (_, along) = self.shown_span();
        let cross = self.cross_px();
        let (width, height) = if self.edge.vertical() {
            (cross, along)
        } else {
            (along, cross)
        };
        RECT {
            left,
            top,
            right: left + width,
            bottom: top + height,
        }
    }

    /// Forgets a glide and all it kept to draw: the dock is at rest.
    fn drop_glide(&mut self) {
        self.glide = None;
        self.shown = None;
        self.left_row = None;
        self.leaving.clear();
    }

    /// Samples the glide for this frame, measured from the window's start.
    fn show_glide(&mut self, now: Instant) {
        self.motion_sample = now;
        let (rest, along) = self.rest_span();
        let (start, _) = self.shown_span();
        // The window lands on whole pixels; the blocks keep to the true middle.
        let middle = (rest as f32 + along as f32 / 2.0 - start as f32) / self.scale();
        self.shown = self.glide.as_ref().map(|glide| glide.at(now).placed(middle));
    }

    pub(super) fn step_glide(&mut self, now: Instant) {
        let _span = crate::util::perf::Span::new("dock_glide");
        self.card_fades.retain(|fade| !fade.level.done(now));
        let ended = self.glide.as_ref().is_some_and(|glide| glide.done(now));
        if ended {
            self.drop_glide();
        }
        self.show_glide(now);
        self.move_window();
        self.paint_now();
        if self.flyout_open {
            self.layout_flyout();
        }
        if ended {
            let rect = self.shown_rect();
            crate::flicker_log::note(
                crate::flicker_log::Event::GlideEnd,
                [rect.right - rect.left, rect.bottom - rect.top, 0, 0, 0],
            );
            // Popups, other apps and the glass follow where it came to rest.
            if unsafe { IsWindowVisible(self.tip) }.as_bool() {
                self.show_tip();
            }
            self.publish_rects();
            self.sync_glass_reads();
        }
    }

    /// Ends any glide where it was heading.
    pub(super) fn finish_glide(&mut self) {
        self.card_fades.clear();
        let gliding = self.glide.is_some();
        self.drop_glide();
        if gliding {
            self.move_window();
            self.paint_now();
        }
    }

    /// Gives the window the size and place of this frame.
    fn move_window(&self) {
        let rect = self.shown_rect();
        let (width, height) = (rect.right - rect.left, rect.bottom - rect.top);
        let (x, y) = self.slid_origin(self.slide_value());
        let mut old = RECT::default();
        unsafe {
            let _ = GetWindowRect(self.hwnd, &mut old);
            let resized = old.right - old.left != width || old.bottom - old.top != height;
            if resized || old.left != x || old.top != y {
                // The whole window is drawn next, as in the launcher's morph.
                let whole = SWP_NOCOPYBITS | SWP_NOREDRAW | SWP_DEFERERASE;
                let flags = SWP_NOACTIVATE | SWP_NOZORDER | if resized { whole } else { SWP_NOSIZE };
                let _ = SetWindowPos(self.hwnd, None, x, y, width, height, flags);
            }
        }
    }

    /// Takes the plugin views that just went, to fade them out.
    pub(super) fn keep_gone_views(&mut self) {
        let gone = self.plugins.take_gone();
        if !self.animations_enabled || !self.visible || !self.revealed || self.suspended {
            return;
        }
        let now = self.sample_motion();
        for (id, view) in gone {
            let Some(new) = self.plugins.view(id) else {
                self.card_changed.remove(&id);
                self.card_fades.retain(|fade| fade.id != id);
                self.leaving.retain(|leaving| leaving.slots.id != id);
                self.leaving.push(Leaving {
                    slots: crate::plugins::Slots::of(id, &view.body),
                    view,
                });
                continue;
            };
            self.leaving.retain(|leaving| leaving.slots.id != id);
            let (Some(old), Some(new)) = (&view.body.card, &new.body.card) else {
                continue;
            };
            let picture = old.art != new.art || old.app != new.app || old.icon != new.icon;
            let text = old.title != new.title || old.subtitle != new.subtitle;
            let readout = text
                && self
                    .card_changed
                    .insert(id, now)
                    .is_some_and(|last| now.saturating_duration_since(last) < READOUT);
            if old.graph.is_none() && new.graph.is_none() && (picture || text && !readout) {
                self.card_fades.retain(|fade| fade.id != id);
                self.card_fades.push(CardFade {
                    id,
                    view,
                    level: Tween::new(now, 0.0, 1.0, BASE, Curve::Enter),
                });
                self.request_frame();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const GAP: f32 = 10.0;

    /// A row of blocks with a gap between each two and at both ends.
    fn layout(blocks: &[(Section, f32)]) -> Layout {
        let along = GAP + blocks.iter().map(|(_, width)| width + GAP).sum::<f32>();
        let mut left = GAP - along / 2.0;
        let blocks = blocks
            .iter()
            .map(|&(section, width)| {
                let block = Block {
                    key: section,
                    left,
                    width,
                    opacity: 1.0,
                    resizing: false,
                };
                left += width + GAP;
                block
            })
            .collect();
        Layout {
            along,
            blocks,
            ..Layout::default()
        }
    }

    fn sample(glide: &Glide, start: Instant, ms: u64) -> Layout {
        glide.at(start + Duration::from_millis(ms))
    }

    /// Blocks keep their order, stay inside the dock and never overlap.
    fn check(shown: &Layout) {
        let half = shown.along / 2.0 + 0.01;
        for block in &shown.blocks {
            assert!(block.width >= 0.0 && (0.0..=1.0).contains(&block.opacity), "{block:?}");
            assert!(
                block.left >= -half && block.right() <= half,
                "{block:?} in {}",
                shown.along
            );
        }
        for pair in shown.blocks.windows(2) {
            assert!(pair[0].right() <= pair[1].left + 0.01, "{pair:?}");
        }
    }

    #[test]
    fn a_block_arrives_and_leaves_between_its_neighbours() {
        let start = Instant::now();
        let without = layout(&[(Section::Apps, 200.0), (Section::Clock, 60.0)]);
        for middle in 0..3 {
            let mut blocks = vec![(Section::Apps, 200.0), (Section::Clock, 60.0)];
            blocks.insert(middle, (Section::Status, 120.0));
            let with = layout(&blocks);
            for (from, to) in [(&without, &with), (&with, &without)] {
                let glide = Glide::new(from, to.clone(), start).unwrap();
                assert_eq!(sample(&glide, start, 0).along, from.along);
                let mut last = from.along;
                for ms in (0..=200).step_by(5) {
                    let shown = sample(&glide, start, ms);
                    check(&shown);
                    assert_eq!(glide.along(start + Duration::from_millis(ms)), shown.along);
                    let order: Vec<_> = shown.blocks.iter().map(|block| block.key).collect();
                    assert_eq!(order, blocks.iter().map(|block| block.0).collect::<Vec<_>>());
                    // The dock only ever heads for its new length.
                    assert!((shown.along - last) * (to.along - from.along) >= 0.0);
                    last = shown.along;
                }
                let end = sample(&glide, start, 200);
                assert_eq!(end.along, to.along);
                assert!(glide.done(start + TRAVEL));
                for block in &to.blocks {
                    assert_eq!(end.block(block.key), Some(block));
                }
            }
        }
    }

    #[test]
    fn several_blocks_arrive_or_leave_at_once_without_overlapping() {
        let start = Instant::now();
        let all = [
            (Section::Launcher, 44.0),
            (Section::Apps, 200.0),
            (Section::Tray, 90.0),
            (Section::Status, 120.0),
            (Section::Clock, 60.0),
        ];
        let pick = |mask: u32| {
            let blocks: Vec<_> = (0..all.len())
                .filter(|at| mask & (1 << at) != 0)
                .map(|at| all[at])
                .collect();
            layout(&blocks)
        };
        // Every smaller row, with every larger row that holds all of it.
        for few in 1..32u32 {
            for many in (few + 1..32).filter(|many| many & few == few) {
                let (few, many) = (pick(few), pick(many));
                for (from, to) in [(&few, &many), (&many, &few)] {
                    let glide = Glide::new(from, to.clone(), start).unwrap();
                    for ms in (0..=200).step_by(10) {
                        let shown = sample(&glide, start, ms);
                        check(&shown);
                        let order: Vec<_> = shown.blocks.iter().map(|block| block.key).collect();
                        assert_eq!(order, many.blocks.iter().map(|block| block.key).collect::<Vec<_>>());
                    }
                    let end = sample(&glide, start, 200);
                    assert_eq!(end.along, to.along);
                    for block in &to.blocks {
                        assert_eq!(end.block(block.key), Some(block));
                    }
                }
            }
        }
    }

    #[test]
    fn a_change_midway_goes_on_from_what_shows() {
        let start = Instant::now();
        let small = layout(&[(Section::Apps, 200.0), (Section::Clock, 60.0)]);
        let large = layout(&[(Section::Apps, 200.0), (Section::Status, 120.0), (Section::Clock, 60.0)]);
        let opening = Glide::new(&small, large, start).unwrap();
        let turn = start + Duration::from_millis(30);
        let shown = opening.at(turn);
        let closing = Glide::new(&shown, small.clone(), turn).unwrap();
        let first = closing.at(turn);
        assert_eq!(first.along, shown.along);
        for (now, before) in first.blocks.iter().zip(&shown.blocks) {
            assert_eq!(
                (now.key, now.left, now.width, now.opacity),
                (before.key, before.left, before.width, before.opacity)
            );
        }
        assert_eq!(closing.at(turn + TRAVEL).along, small.along);
        assert!(Glide::new(&small, small.clone(), turn).is_none());
    }

    #[test]
    fn blocks_that_trade_places_slide() {
        let start = Instant::now();
        let from = layout(&[(Section::Apps, 200.0), (Section::Clock, 60.0)]);
        let to = layout(&[(Section::Clock, 60.0), (Section::Apps, 200.0)]);
        let glide = Glide::new(&from, to.clone(), start).unwrap();
        for block in sample(&glide, start, 0).blocks {
            assert_eq!(from.block(block.key), Some(&block));
        }
        assert_eq!(sample(&glide, start, 200), to);
    }

    #[test]
    fn icons_slide_into_labelled_buttons_and_back_without_fading() {
        let plain = RowLayout {
            launcher: false,
            button_width: None,
            icon_only: 0,
            apps: logic::AppLayout {
                count: 3,
                pinned: 3,
                edge: logic::Edge::Bottom,
            },
            order: &logic::DEFAULT_ORDER,
            plugins: &[],
            plugin_budget: f32::INFINITY,
            tray: None,
            status: logic::StatusPlacement {
                group: [false; 4],
                icons: [false; 4],
            },
            percent_width: 0.0,
            edge: logic::Edge::Bottom,
            shown: None,
        };
        let wide = RowLayout {
            button_width: Some(160.0),
            ..plain
        };
        let icon = |app| ButtonKey { app, window: 0 };
        let window = |app| ButtonKey { app, window: 9 };
        let bare = |row| Layout::of(row, 1.0, 300.0, std::iter::empty());
        let start = Instant::now();

        let mut from = bare(plain);
        let mut to = Layout::of(wide, 1.0, 600.0, (1..=3).map(window));
        from.follow_labels(&mut to, plain, 1.0, [6.0, 8.0], (1..=3).map(icon));
        let on = Glide::new(&from, to.clone(), start).unwrap();
        for (at, button) in sample(&on, start, 0).buttons.iter().enumerate() {
            assert_eq!(button.key, window(at as u64 + 1));
            assert_eq!(button.left + 8.0, plain.left(at + 1, 1.0) - plain.left(1, 1.0) + 6.0);
        }
        for ms in [0, 60, 120, 200] {
            assert!(
                sample(&on, start, ms)
                    .buttons
                    .iter()
                    .all(|button| button.opacity == 1.0)
            );
        }
        assert_eq!(sample(&on, start, 200), to);

        let (mut from, mut to) = (to, bare(plain));
        from.follow_labels(&mut to, plain, 1.0, [6.0, 8.0], (1..=3).map(icon));
        let off = Glide::new(&from, to, start).unwrap();
        assert!(off.reaches(&bare(plain), false));
        let first = sample(&off, start, 0);
        assert_eq!(first.buttons.len(), 3);
        assert_eq!(first.buttons[1].left + 6.0, wide.left(2, 1.0) - wide.left(1, 1.0) + 8.0);
        assert!(first.buttons.iter().all(|button| button.opacity == 1.0));
    }

    #[test]
    fn a_button_keeps_its_place_when_its_pin_gains_a_window() {
        let button = |app, window, left, width| Block {
            key: ButtonKey { app, window },
            left,
            width,
            opacity: 1.0,
            resizing: false,
        };
        let of = |buttons: Vec<_>| Layout {
            buttons,
            ..Layout::default()
        };
        let start = Instant::now();
        let from = of(vec![
            button(1, 0, 0.0, 44.0),
            button(2, 7, 44.0, 160.0),
            button(3, 8, 204.0, 160.0),
        ]);
        let to = of(vec![button(1, 5, 0.0, 160.0), button(3, 8, 160.0, 160.0)]);
        let glide = Glide::new(&from, to.clone(), start).unwrap();
        let first = sample(&glide, start, 0);
        assert_eq!(
            first.buttons[0],
            Block {
                resizing: true,
                ..button(1, 5, 0.0, 44.0)
            }
        );
        assert_eq!(first.buttons[1].left, 204.0);
        assert_eq!(first.closing(2, ButtonKey { app: 2, window: 7 }).unwrap().width, 160.0);
        assert!(first.closing(2, ButtonKey { app: 3, window: 8 }).is_none());
        let end = sample(&glide, start, 200);
        assert_eq!(end.buttons[..2], to.buttons[..]);
        assert_eq!(end.buttons[2].opacity, 0.0);
    }
}
