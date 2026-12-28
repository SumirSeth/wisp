//! Presentation of Wisp's existing app groups as dock buttons.

use super::{Item, Window, logic};
use std::collections::HashMap;

pub(super) const PADDING: f32 = 8.0;
const TYPICAL_WIDTH: u16 = 160;
const MAX_WIDTH: u16 = 176;
const MIN_WIDTH: u16 = 50;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Labelled {
    max_width: u16,
}

impl Labelled {
    pub(super) fn new(max_width: Option<u16>) -> Self {
        Self {
            max_width: max_width.unwrap_or(TYPICAL_WIDTH).clamp(MIN_WIDTH, MAX_WIDTH),
        }
    }

    pub(super) fn preferred_width(self) -> f32 {
        f32::from(self.max_width)
    }

    /// Fits `icons` icon-only buttons at `slot` and the rest at one shared
    /// width, shrinking labelled buttons before scrolling. In DIPs.
    pub(super) fn fit(self, count: usize, icons: usize, slot: f32, budget: f32) -> (usize, f32) {
        let icons = icons.min(count);
        if icons == count {
            return (count.min(((budget / slot) as usize).max(1)), self.preferred_width());
        }
        let (labelled, width) = self.fit_labelled(count - icons, budget - icons as f32 * slot);
        (icons + labelled, width)
    }

    fn fit_labelled(self, count: usize, budget: f32) -> (usize, f32) {
        let min = f32::from(MIN_WIDTH);
        let capacity = count.min(((budget / min) as usize).max(1));
        let width = (budget / capacity.max(1) as f32).clamp(min, self.preferred_width());
        (capacity, width)
    }
}

/// Creation order for windows the shell announced while the presenter was active.
#[derive(Default)]
pub(super) struct WindowOrder {
    next: u64,
    opened: HashMap<isize, u64>,
}

impl WindowOrder {
    pub(super) fn opened(&mut self, hwnd: isize) {
        self.next += 1;
        self.opened.insert(hwnd, self.next);
    }

    pub(super) fn closed(&mut self, hwnd: isize) {
        self.opened.remove(&hwnd);
    }

    pub(super) fn sort_new(&self, previous: &[Window], current: &mut [Window]) {
        // Shell notifications can arrive before a single refresh reports several
        // new windows. Enumerating them yields z-order, so use the open events.
        current.sort_by_key(|window| {
            if previous.iter().any(|old| old.hwnd == window.hwnd) {
                0
            } else {
                self.opened.get(&window.hwnd).copied().unwrap_or(u64::MAX)
            }
        });
    }
}

/// Indexes into the app groups for the current refresh. Grouped mode uses the
/// app index directly, so it does not need to allocate a second collection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Button {
    pub app: usize,
    window: Option<usize>,
}

impl Button {
    /// A pin with no window shows only its icon.
    pub(super) fn icon_only(self) -> bool {
        self.window.is_none()
    }

    pub(super) fn project(items: &[Item], buttons: &mut Vec<Self>) {
        buttons.clear();
        for (app, item) in items.iter().enumerate() {
            if item.windows.is_empty() {
                buttons.push(Self { app, window: None });
            } else {
                buttons.extend((0..item.windows.len()).map(|window| Self {
                    app,
                    window: Some(window),
                }));
            }
        }
    }
}

#[derive(Clone, Copy)]
pub(super) struct ButtonView<'a> {
    pub item: &'a Item,
    pub window: Option<&'a Window>,
}

impl<'a> ButtonView<'a> {
    pub(super) fn at(items: &'a [Item], buttons: Option<&[Button]>, index: usize) -> Option<Self> {
        match buttons {
            Some(buttons) => {
                let button = buttons.get(index)?;
                let item = items.get(button.app)?;
                let window = button.window.and_then(|index| item.windows.get(index));
                Some(Self { item, window })
            }
            None => items.get(index).map(|item| Self { item, window: None }),
        }
    }

    pub(super) fn key(self) -> super::glide::ButtonKey {
        use std::hash::{DefaultHasher, Hash, Hasher};
        let mut app = DefaultHasher::new();
        self.item.key.hash(&mut app);
        super::glide::ButtonKey {
            app: app.finish(),
            window: self.window.map_or(0, |window| window.hwnd),
        }
    }

    pub(super) fn windows(self) -> &'a [Window] {
        self.window.map_or(self.item.windows.as_slice(), std::slice::from_ref)
    }

    pub(super) fn window_rows(self) -> Vec<String> {
        self.windows()
            .iter()
            .map(|window| self.item.window_row(window))
            .collect()
    }

    pub(super) fn title(self) -> &'a str {
        self.window
            .map(|window| window.title.trim())
            .filter(|title| !title.is_empty())
            .unwrap_or(&self.item.app.name)
    }
}

/// Resolve a button drag to its app group, including either side of the pin divider.
pub(super) fn drop_target(
    row: logic::RowLayout,
    x: f32,
    scale: f32,
    visible: &[Button],
    pinned: usize,
    at_first_unpinned: bool,
) -> Option<logic::DropTarget> {
    let first = visible.first()?;
    let step = row.button_step(1, scale);
    let boundary = match row.apps.pinned {
        0 if pinned == 0 => row.left(1, scale) + step / 2.0,
        0 if at_first_unpinned => row.left(1, scale),
        0 => f32::NEG_INFINITY,
        count if count == visible.len() => row.left(count, scale) + step,
        count => row.left(count + 1, scale) - logic::separator_width(scale) / 2.0,
    };
    let mut index = first.app;
    for (slot, button) in visible.iter().enumerate() {
        if x < row.left(slot + 1, scale) && x < boundary {
            break;
        }
        index = button.app;
        if x < row.left(slot + 1, scale) + step {
            break;
        }
    }
    let over_pins = x < boundary;
    if over_pins && row.apps.divider() && x >= row.left(row.apps.pinned, scale) + step {
        index = pinned;
    }
    Some(logic::DropTarget {
        index,
        pinned: over_pins,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dock::{app_slot, bare_app};
    use logic::{AppLayout, Edge, RowLayout, StatusPlacement};

    fn window(hwnd: isize) -> Window {
        Window {
            hwnd,
            title: format!("Window {hwnd}"),
            exe: String::new(),
        }
    }

    fn app(name: &str, windows: &[isize]) -> Item {
        let mut item = Item::new(bare_app(name.into(), name.into(), None), false);
        item.windows = windows.iter().copied().map(window).collect();
        item
    }

    fn buttons(items: &[Item]) -> Vec<Button> {
        let mut buttons = Vec::new();
        Button::project(items, &mut buttons);
        buttons
    }

    #[test]
    fn grouped_buttons_and_number_shortcuts_keep_app_identity() {
        let items = [app("Pinned", &[7, 3]), app("Launch", &[]), app("Running", &[9])];
        let buttons = buttons(&items);
        let grouped = ButtonView::at(&items, None, 0).unwrap();
        assert_eq!(
            grouped.windows().iter().map(|window| window.hwnd).collect::<Vec<_>>(),
            [7, 3]
        );
        assert_eq!(ButtonView::at(&items, None, 1).unwrap().item.app.id, "Launch");
        assert!(ButtonView::at(&items, None, 3).is_none());
        assert_eq!(ButtonView::at(&items, Some(&buttons), 1).unwrap().title(), "Window 3");
        assert_eq!(app_slot(&items, 2).unwrap().app.id, "Launch");
        assert_eq!(app_slot(&items, 3).unwrap().app.id, "Running");
        assert!(app_slot(&items, 4).is_none());
    }

    #[test]
    fn window_buttons_replace_a_running_pin_and_new_windows_append_to_its_group() {
        let mut items = [app("Pinned", &[7, 3]), app("Launch", &[]), app("Running", &[9, 2])];
        let describe = |items: &[Item]| {
            let buttons = buttons(items);
            buttons
                .iter()
                .enumerate()
                .map(|(index, button)| {
                    let window = ButtonView::at(items, Some(&buttons), index).unwrap().window;
                    (button.app, window.map(|window| window.hwnd))
                })
                .collect::<Vec<_>>()
        };
        assert_eq!(
            describe(&items),
            [(0, Some(7)), (0, Some(3)), (1, None), (2, Some(9)), (2, Some(2))]
        );

        let mut order = WindowOrder::default();
        order.opened(5);
        order.opened(8);
        let mut focused = vec![window(3), window(8), window(5), window(7)];
        order.sort_new(&items[0].windows, &mut focused);
        items[0].windows = logic::stable_order(&items[0].windows, focused, |a, b| a.hwnd == b.hwnd);
        assert_eq!(
            describe(&items),
            [
                (0, Some(7)),
                (0, Some(3)),
                (0, Some(5)),
                (0, Some(8)),
                (1, None),
                (2, Some(9)),
                (2, Some(2))
            ]
        );

        items[0].windows.clear();
        assert_eq!(describe(&items), [(0, None), (1, None), (2, Some(9)), (2, Some(2))]);
    }

    fn layout(edge: Edge, width: f32, count: usize, pinned: usize) -> RowLayout<'static> {
        RowLayout {
            launcher: true,
            button_width: Some(width),
            icon_only: 0,
            apps: AppLayout { count, pinned, edge },
            order: &logic::DEFAULT_ORDER,
            plugins: &[],
            plugin_budget: f32::INFINITY,
            tray: None,
            status: StatusPlacement::default(),
            percent_width: 0.0,
            edge,
            shown: None,
        }
    }

    #[test]
    fn windowless_pins_show_only_an_icon() {
        let presenter = Labelled::new(None);
        assert_eq!(presenter.fit(4, 2, 44.0, 2.0 * 44.0 + 2.0 * 160.0), (4, 160.0));
        assert_eq!(presenter.fit(4, 2, 44.0, 2.0 * 44.0 + 200.0), (4, 100.0));
        assert_eq!(presenter.fit(2, 2, 44.0, 500.0).0, 2);
        let mut row = layout(Edge::Bottom, 160.0, 4, 2);
        row.icon_only = 0b0110;
        let slot = row.apps.step(1.0);
        assert_eq!(row.button_step(1, 1.0), slot);
        assert_eq!(row.button_step(3, 1.0), 160.0);
        assert_eq!(row.left(2, 1.0) - row.left(1, 1.0), slot);
        assert_eq!(row.left(4, 1.0) - row.left(3, 1.0), 160.0);
        let (_, start, width) = row
            .sections(1.0)
            .find(|&(section, _, _)| section == logic::Section::Apps)
            .unwrap();
        assert_eq!(start + width, row.left(4, 1.0) + 160.0);
        row.edge = Edge::Left;
        assert!(!row.icon_only(1));
    }

    #[test]
    fn buttons_shrink_before_the_row_scrolls() {
        let presenter = Labelled { max_width: 160 };
        assert_eq!(presenter.fit_labelled(6, 1_100.0), (6, 160.0));
        assert_eq!(presenter.fit_labelled(6, 600.0), (6, 100.0));
        assert_eq!(presenter.fit_labelled(6, 300.0), (6, 50.0));
        let (capacity, width) = presenter.fit_labelled(6, 210.0);
        assert_eq!((capacity, width), (4, 52.5));
        assert_eq!(logic::scroll_into_view(0, capacity, 5, 6), 2);
        let items = [app("A", &[1, 2, 3]), app("B", &[4, 5, 6])];
        let buttons = buttons(&items);
        let scroll = logic::scroll_into_view(0, capacity, 5, buttons.len());
        let row = layout(Edge::Bottom, width, capacity, 1);
        let [left, top, right, bottom] = row.button_rect(4, 1.0);
        let index = row.hit((left + right) / 2.0, (top + bottom) / 2.0, 1.0).unwrap();
        let hit = ButtonView::at(&items, Some(&buttons), scroll + index - 1).unwrap();
        assert_eq!(hit.windows()[0].hwnd, 6);
    }

    #[test]
    fn hit_rects_fill_the_vertical_dock_and_share_boundaries_with_drop_targets() {
        let items = [app("A", &[1, 2]), app("B", &[3])];
        let buttons = buttons(&items);
        for edge in [Edge::Bottom, Edge::Left, Edge::Right] {
            for scale in [0.75, 1.0, 1.5] {
                let row = layout(edge, 120.0, buttons.len(), 2);
                for (index, button) in buttons.iter().enumerate() {
                    let slot = index + 1;
                    let [left, top, right, bottom] = row.button_rect(slot, scale);
                    assert_eq!(row.hit(left, top, scale), Some(slot));
                    assert_ne!(row.hit(left, bottom, scale), Some(slot));
                    let x = (left + right) / 2.0;
                    if edge.vertical() {
                        assert_eq!((top, bottom), (0.0, 120.0 * scale));
                    } else {
                        assert_eq!(right - left, 120.0 * scale);
                    }
                    assert_eq!(
                        drop_target(row, x, scale, &buttons, 1, false),
                        Some(logic::DropTarget {
                            index: button.app,
                            pinned: index < 2
                        })
                    );
                }
                let pin_end = row.button_rect(2, scale)[2];
                let first_running = row.button_rect(3, scale)[0];
                assert_eq!(row.hit((pin_end + first_running) / 2.0, 1.0, scale), None);
            }
        }
    }
}
