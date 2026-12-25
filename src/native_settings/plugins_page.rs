//! The installed list, store grid, and plugin details.
use super::*;
use crate::plugins::store::{Channel, IconSource};
use controls::{EntryStyle, PluginEntry, PluginImage, PluginLink, rect, right_field};
use plugin_store::{Action, Browse, Offer};

impl Settings {
    fn shortcut_plan(&self) -> Vec<crate::plugins::shortcuts::Assigned> {
        let Some(installed) = &self.installed_plugins else {
            return Vec::new();
        };
        let declared: Vec<_> = installed
            .iter()
            .filter(|(_, package)| !package.shortcuts.is_empty())
            .filter_map(|(id, package)| Some((PluginId::parse(id)?, package.shortcuts.as_slice())))
            .collect();
        crate::plugins::shortcuts::assign(
            declared,
            &self.config.plugins,
            &self.config.plugin_shortcuts,
            &[self.config.hotkey.as_str(), self.config.dock_hotkey.as_str()],
            self.config.win_number_keys,
        )
    }

    fn plugin_setting_rows(
        &self,
        rows: &mut Vec<Control>,
        id: PluginId,
        settings: &[plugin_settings::Setting],
        shortcuts: &[crate::plugins::shortcuts::Shortcut],
        query: &str,
    ) {
        use plugin_settings::{Kind as SettingKind, Value};

        let saved = self.config.plugin_settings.get(id.as_str());
        let mut modified = false;
        for setting in settings {
            let value = setting.value(saved);
            modified |= *value != setting.default;
            if !query.is_empty() && controls::matched(&setting.label, query).is_none() {
                continue;
            }
            let mut unit = "";
            let kind = match (&setting.kind, value) {
                (SettingKind::Toggle, Value::Toggle(value)) => Kind::Toggle(*value),
                (
                    SettingKind::Number {
                        min, max, unit: units, ..
                    }
                    | SettingKind::Slider {
                        min, max, unit: units, ..
                    },
                    Value::Number(value),
                ) => {
                    unit = units;
                    // The slider reserves a compact readout beside its track.
                    if min < max && *min >= -999 && *max <= 999 && units.len() <= 3 {
                        Kind::Slider {
                            value: *value,
                            min: *min,
                            max: *max,
                        }
                    } else {
                        Kind::Text(value.to_string())
                    }
                }
                (SettingKind::Choice(choices), Value::Text(value)) => Kind::Select {
                    selected: choices
                        .iter()
                        .position(|choice| choice.value == *value)
                        .expect("valid choice"),
                    choices: choices
                        .iter()
                        .map(|choice| (choice.value.clone(), choice.label.clone()))
                        .collect(),
                },
                (SettingKind::Color, Value::Text(value)) => Kind::Color(value.clone()),
                (SettingKind::Path { .. }, Value::Text(value)) => Kind::Text(value.clone()),
                (SettingKind::Secret, Value::Text(value)) => {
                    Kind::Text(if value.is_empty() { String::new() } else { MASKED.into() })
                }
                (SettingKind::Text { .. }, Value::Text(value)) => Kind::Text(value.clone()),
                _ => unreachable!("validated plugin setting"),
            };
            let hint = if matches!(kind, Kind::Text(_) | Kind::Color(_)) {
                unit
            } else {
                ""
            };
            let trailing = match &setting.kind {
                SettingKind::Path { .. } => 126.,
                SettingKind::Secret if matches!(value, Value::Text(text) if !text.is_empty()) => 126.,
                _ => 0.,
            };
            rows.push(
                Control::new(
                    &format!("plugin-setting:{}:{}", id.as_str(), setting.key),
                    &setting.label,
                    hint,
                    kind,
                    true,
                )
                .with_unit(unit)
                .reserve_trailing(trailing),
            );
            match &setting.kind {
                SettingKind::Path { .. } => rows.push(Control::new(
                    &format!("plugin-path:{}:{}", id.as_str(), setting.key),
                    "",
                    "",
                    Kind::Button("Browse".into()),
                    true,
                )),
                SettingKind::Secret if matches!(value, Value::Text(text) if !text.is_empty()) => {
                    rows.push(Control::new(
                        &format!("plugin-secret-clear:{}:{}", id.as_str(), setting.key),
                        "",
                        "",
                        Kind::Button("Clear".into()),
                        true,
                    ))
                }
                _ => {}
            }
        }
        let plan = self.shortcut_plan();
        let mut shortcuts_modified = false;
        for (index, shortcut) in shortcuts.iter().enumerate() {
            let assigned = plan
                .iter()
                .find(|assigned| assigned.plugin == id && assigned.index == index as u8);
            let spec = assigned.map(|assigned| assigned.spec.as_str()).unwrap_or_default();
            shortcuts_modified |= !spec.is_empty();
            if !query.is_empty() && controls::matched(&shortcut.name, query).is_none() {
                continue;
            }
            let hint = assigned
                .and_then(|assigned| assigned.problem.clone())
                .unwrap_or_default();
            let target = format!("plugin-shortcut:{}:{}", id.as_str(), shortcut.id);
            rows.push(
                Control::new(&target, &shortcut.name, &hint, Kind::Text(spec.to_owned()), true).reserve_trailing(126.),
            );
            let recording = self.recording.as_deref() == Some(target.as_str());
            rows.push(Control::new(
                &format!("plugin-shortcut-record:{}:{}", id.as_str(), shortcut.id),
                "",
                "",
                Kind::Button(if recording { "Press a shortcut..." } else { "Record" }.into()),
                true,
            ));
        }
        if modified || shortcuts_modified {
            rows.push(Control::new(
                &format!("plugin-reset:{}", id.as_str()),
                "",
                "",
                Kind::Button("Reset".into()),
                true,
            ));
        }
    }
}

pub(super) const DETAIL_TOP: f32 = 28.;
const YOURS: &str = "plugins-yours";
const DISCOVER: &str = "plugins-discover";
const BACK: &str = "plugins-back";
const CARD_GAP: f32 = 14.;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Tab {
    Yours,
    Discover,
}

#[derive(Default)]
pub(super) struct PluginsPage {
    tab: Option<Tab>,
    scroll: [f32; 2],
    detail: Option<Detail>,
}

struct Detail {
    id: PluginId,
    previous_page: usize,
    filter: Editor,
    scroll: f32,
    opener: String,
}

impl PluginsPage {
    fn tab(&self, installed: Option<&BTreeMap<String, InstalledPackage>>) -> Tab {
        self.tab.unwrap_or_else(|| {
            if installed.is_some_and(BTreeMap::is_empty) {
                Tab::Discover
            } else {
                Tab::Yours
            }
        })
    }
}

fn link(id: &str, label: &str, style: PluginLink, enabled: bool) -> Control {
    Control::new(id, label, "", Kind::PluginLink(style), enabled)
}

fn heading(id: &str, label: &str) -> Control {
    Control::new(id, label, "", Kind::Heading, true)
}

fn button(id: &str, label: &'static str, width: f32, offset: f32, enabled: bool) -> Control {
    Control::new(
        id,
        label,
        "",
        Kind::PluginButton {
            label,
            width,
            offset,
            destructive: false,
        },
        enabled,
    )
}

fn toggle(id: &str, name: &str, enabled: bool, available: bool) -> Control {
    Control::new(&format!("plugin:{id}"), name, "", Kind::Toggle(enabled), available)
}

fn image(package: Option<&InstalledPackage>, offer: Option<Offer<'_>>) -> Option<PluginImage> {
    package
        .and_then(|package| package.icon.clone())
        .map(PluginImage::Installed)
        .or_else(|| offer?.icon.cloned().map(PluginImage::Store))
}

fn picture(package: Option<&InstalledPackage>, offer: Option<Offer<'_>>) -> Option<IconSource> {
    package
        .and_then(|package| package.preview.clone())
        .or_else(|| offer?.preview.cloned())
}

fn push_notice(status: &mut String, notice: &str) {
    if !status.is_empty() {
        status.push('\n');
    }
    status.push_str(notice);
}

struct Entry<'a> {
    id: &'a str,
    name: &'a str,
    description: &'a str,
    package: Option<&'a InstalledPackage>,
    offer: Option<Offer<'a>>,
}

impl Entry<'_> {
    fn official(&self) -> bool {
        self.offer
            .map_or(self.id.ends_with("@wisp"), |offer| offer.channel == Channel::Official)
    }

    fn control(&self, action: &str, hint: &str, entry: PluginEntry, trailing: f32) -> Control {
        let enabled = entry.style != EntryStyle::Detail && PluginId::parse(self.id).is_some();
        Control::new(
            &format!("{action}:{}", self.id),
            self.name,
            hint,
            Kind::PluginEntry(entry),
            enabled,
        )
        .reserve_trailing(trailing)
        .with_official(self.official())
        .with_plugin_tile(self.id, image(self.package, self.offer))
    }
}

impl Settings {
    fn plugin_tab(&self) -> Tab {
        self.plugins_page.tab(self.installed_plugins.as_ref())
    }

    /// Holds the current tab when the first install or last removal would change the default.
    pub(super) fn keep_plugin_tab(&mut self) {
        self.plugins_page.tab = Some(self.plugin_tab());
    }

    /// Takes in what changed since the last paint, to ease it.
    pub(super) fn update_moves(&mut self) {
        let place = moves::Place {
            page: self.page,
            detail: self.plugins_page.detail.as_ref().map(|detail| detail.id),
            tab: self.plugin_tab() as usize,
            welcome: self.welcome,
            tour: self.tour.is_some(),
            finding: !self.filter.text().trim().is_empty(),
        };
        let switches = self.controls.iter().filter_map(|c| match c.kind {
            Kind::Toggle(on) => Some((c.id.as_str(), on)),
            _ => None,
        });
        let animate = !crate::motion::reduced();
        self.moves
            .update(crate::frame::shown_at(), place, self.scroll, switches, animate);
    }

    pub(super) fn is_plugin_detail(&self) -> bool {
        self.plugins_page.detail.is_some() && self.page == PLUGINS && self.filter.text().trim().is_empty()
    }

    pub(super) fn content_top(&self) -> f32 {
        if self.is_plugin_detail() {
            DETAIL_TOP
        } else {
            controls::HEADER
        }
    }

    pub(super) fn reset_plugin_page(&mut self) {
        self.plugins_page = PluginsPage::default();
    }

    pub(super) fn leave_plugin_detail(&mut self) -> bool {
        let Some(detail) = self.plugins_page.detail.take() else {
            return false;
        };
        self.commit_text();
        self.page = detail.previous_page;
        self.filter = detail.filter;
        self.scroll = detail.scroll;
        self.rebuild();
        self.focus = self
            .controls
            .iter()
            .position(|c| c.id == detail.opener && c.focusable());
        true
    }

    pub(super) fn plugin_navigation(&mut self, control: &str) -> bool {
        match control {
            BACK => self.leave_plugin_detail(),
            YOURS | DISCOVER | "plugins-find-more" => {
                let tab = if control == YOURS { Tab::Yours } else { Tab::Discover };
                let current = self.plugin_tab();
                self.plugins_page.scroll[current as usize] = self.scroll;
                self.plugins_page.tab = Some(tab);
                self.scroll = self.plugins_page.scroll[tab as usize];
                self.rebuild();
                if control == "plugins-find-more" {
                    self.focus_plugin_control(DISCOVER);
                }
                true
            }
            _ => {
                let Some((prefix, id)) = control.split_once(':') else {
                    return false;
                };
                if !matches!(prefix, "plugin-open" | "store-listing" | "plugin-search") {
                    return false;
                }
                let Some(id) = PluginId::parse(id) else { return false };
                self.plugins_page.detail = Some(Detail {
                    id,
                    previous_page: self.page,
                    filter: std::mem::take(&mut self.filter),
                    scroll: self.scroll,
                    opener: control.to_owned(),
                });
                self.page = PLUGINS;
                self.scroll = 0.;
                self.rebuild();
                self.focus_plugin_control(BACK);
                true
            }
        }
    }

    fn focus_plugin_control(&mut self, id: &str) {
        let position = self.controls.iter().position(|c| c.id == id && c.focusable());
        self.focus_to(position);
    }

    fn plugin_busy(&self) -> bool {
        self.plugin_store.editing.is_some() || self.plugin_store.confirmation.is_some()
    }

    fn plugin_progress(&self, id: PluginId) -> &'static str {
        match self.plugin_store.editing.filter(|(active, _)| *active == id) {
            Some((_, Action::Install)) => "Installing\u{2026}",
            Some((_, Action::Update)) => "Updating\u{2026}",
            Some((_, Action::Remove)) => "Removing\u{2026}",
            None => "",
        }
    }

    fn plugin_status(&self, id: &str, package: Option<&InstalledPackage>) -> String {
        let Some(id) = PluginId::parse(id) else {
            return package
                .and_then(|p| p.status)
                .map_or(String::new(), |status| status.message().into());
        };
        let mut status = String::new();
        if let Some(issue) = package.and_then(|p| p.status).or_else(|| {
            self.config
                .plugins
                .get(id.as_str())
                .copied()
                .unwrap_or(false)
                .then(|| self.plugin_failures.get(&id).copied())
                .flatten()
        }) {
            push_notice(&mut status, issue.message());
        }
        if let Some(error) = self.plugin_store.errors.get(&id) {
            push_notice(&mut status, error);
        }
        status
    }

    fn plugin_prompt(&self, rows: &mut Vec<Control>, id: PluginId, name: &str) {
        let Some(prompt) = self.plugin_store.confirmation.filter(|p| p.id == id) else {
            return;
        };
        let (label, confirm, destructive) = match prompt.action {
            Action::Remove => (format!("Remove {name}?"), "Remove", true),
            action => {
                let author = self.plugin_offer(id).map_or("", |offer| offer.author);
                let confirm = if action == Action::Install { "Add" } else { "Update" };
                (format!("{confirm} {name} by {author}?"), confirm, false)
            }
        };
        rows.push(Control::new(
            &format!("store-prompt:{}", id.as_str()),
            &label,
            "",
            Kind::PluginPrompt,
            true,
        ));
        rows.push(Control::new(
            &format!("store-confirm:{}", id.as_str()),
            confirm,
            "",
            Kind::PluginButton {
                label: confirm,
                width: 72.,
                offset: 0.,
                destructive,
            },
            true,
        ));
        rows.push(button(
            &format!("store-cancel:{}", id.as_str()),
            "Cancel",
            68.,
            80.,
            true,
        ));
    }

    pub(super) fn plugin_rows(&self, rows: &mut Vec<Control>, query: &str) {
        if !query.is_empty() {
            self.plugin_search_rows(rows, query);
            self.ensure_plugin_prompt(rows);
            return;
        }
        if let Some(detail) = &self.plugins_page.detail {
            self.plugin_detail_rows(rows, detail.id);
            self.ensure_plugin_prompt(rows);
            return;
        }
        let tab = self.plugin_tab();
        rows.extend([
            link(YOURS, "Yours", PluginLink::Tab, true).with_selected(tab == Tab::Yours),
            link(DISCOVER, "Discover", PluginLink::Tab, true).with_selected(tab == Tab::Discover),
        ]);
        if tab == Tab::Discover {
            rows.push(Control::new(
                controls::STORE_SEARCH,
                "",
                "",
                Kind::Text(self.store_query.text().into()),
                true,
            ));
        } else if self.plugin_store.updates.len() > 1 {
            rows.push(button(
                "store-update-all",
                "Update all",
                88.,
                0.,
                !self.plugin_busy() && !self.plugin_store.checking_updates,
            ));
        }
        if plugins::disabled() {
            rows.push(heading("plugins-off", "Plugins are off for this run."));
        }
        match tab {
            Tab::Yours => self.installed_rows(rows),
            Tab::Discover => self.discover_rows(rows),
        }
        self.ensure_plugin_prompt(rows);
    }

    fn ensure_plugin_prompt(&self, rows: &mut Vec<Control>) {
        if let Some(prompt) = self.plugin_store.confirmation
            && !rows.iter().any(|c| matches!(c.kind, Kind::PluginPrompt))
        {
            let name = self
                .plugin_offer(prompt.id)
                .map_or(prompt.id.as_str(), |offer| offer.name);
            self.plugin_prompt(rows, prompt.id, name);
        }
    }

    fn installed_rows(&self, rows: &mut Vec<Control>) {
        if let Some(installed) = &self.installed_plugins {
            if installed.is_empty() {
                rows.push(heading("plugins-empty", "No plugins installed."));
                rows.push(link("plugins-find-more", "Discover plugins", PluginLink::Quiet, true));
            }
            for row in plugins::listing(installed, &self.config.plugins, &self.plugin_failures) {
                let parsed = PluginId::parse(row.id);
                let package = installed.get(row.id);
                let mut status = self.plugin_status(row.id, package);
                if package.is_none()
                    && let Some(issue) = row.status
                {
                    push_notice(&mut status, issue.message());
                }
                let progress = parsed.map_or("", |id| self.plugin_progress(id));
                if !progress.is_empty() {
                    push_notice(&mut status, progress);
                }
                let update =
                    progress.is_empty() && parsed.is_some_and(|id| self.plugin_store.updates.contains_key(&id));
                let entry = Entry {
                    id: row.id,
                    name: row.name,
                    description: row.description,
                    package,
                    offer: parsed.and_then(|id| self.plugin_offer(id)),
                };
                rows.push(entry.control(
                    "plugin-open",
                    entry.description,
                    PluginEntry {
                        style: EntryStyle::Installed,
                        status,
                        author: None,
                        state: "",
                        picture: None,
                    },
                    if update { 156. } else { 76. },
                ));
                if let Some(id) = parsed {
                    if update {
                        rows.push(button(
                            &format!("store-update:{}", id.as_str()),
                            "Update",
                            68.,
                            76.,
                            !self.plugin_busy(),
                        ));
                    }
                    rows.push(toggle(id.as_str(), entry.name, row.enabled, progress.is_empty()));
                    self.plugin_prompt(rows, id, entry.name);
                }
            }
        } else {
            rows.push(heading("plugins-scanning", "Looking for installed plugins\u{2026}"));
        }
        rows.push(link("open-plugins", "Open plugins folder", PluginLink::Quiet, true));
    }

    fn discover_rows(&self, rows: &mut Vec<Control>) {
        match &self.plugin_store.browse {
            Browse::Idle | Browse::Loading => {
                rows.push(heading("store-loading", "Loading plugins\u{2026}"));
            }
            Browse::Failed => {
                rows.push(heading("store-offline", "Couldn't load plugins."));
                rows.push(link("store-retry", "Try again", PluginLink::Quiet, true));
            }
            Browse::Ready(index) => {
                let query = self.store_query.text().trim();
                let mut offers = index.search(query);
                offers.sort_by_key(|offer| self.installed_plugin(offer.id).is_some());
                if offers.is_empty() {
                    rows.push(heading(
                        "store-empty",
                        if query.is_empty() {
                            "No plugins available."
                        } else {
                            "No plugins match."
                        },
                    ));
                }
                for offer in offers {
                    let id = offer.id.as_str();
                    let package = self.installed_plugin(offer.id);
                    let entry = Entry {
                        id,
                        name: offer.name,
                        description: offer.description,
                        package,
                        offer: Some(offer),
                    };
                    let mut status = self.plugin_status(id, package);
                    if !offer.compatible {
                        push_notice(&mut status, "Needs a different Wisp version");
                    }
                    let progress = self.plugin_progress(offer.id);
                    let update = self.plugin_store.updates.contains_key(&offer.id);
                    let state = if !progress.is_empty() {
                        progress
                    } else if package.is_some() && !update {
                        "Added"
                    } else {
                        ""
                    };
                    let action = self.store_button(offer, package.is_some(), 12., "browse-update");
                    let trailing = if !state.is_empty() {
                        104.
                    } else if action.is_some() {
                        84.
                    } else {
                        12.
                    };
                    rows.push(entry.control(
                        "store-listing",
                        offer.description,
                        PluginEntry {
                            style: EntryStyle::Card,
                            status,
                            author: (offer.channel == Channel::Unofficial).then(|| offer.author.to_owned()),
                            state,
                            picture: picture(package, Some(offer)),
                        },
                        trailing,
                    ));
                    rows.extend(action);
                    self.plugin_prompt(rows, offer.id, offer.name);
                }
            }
        }
    }

    fn installed_plugin(&self, id: PluginId) -> Option<&InstalledPackage> {
        self.installed_plugins.as_ref()?.get(id.as_str())
    }

    fn store_button(&self, offer: Offer<'_>, installed: bool, offset: f32, update: &str) -> Option<Control> {
        if !offer.compatible || !self.plugin_progress(offer.id).is_empty() {
            return None;
        }
        let (action, label, width) = if self.plugin_store.updates.contains_key(&offer.id) {
            (update, "Update", 64.)
        } else if !installed {
            ("store-install", "Add", 52.)
        } else {
            return None;
        };
        Some(button(
            &format!("{action}:{}", offer.id.as_str()),
            label,
            width,
            offset,
            !self.plugin_busy() && self.installed_plugins.is_some(),
        ))
    }

    fn plugin_detail_rows(&self, rows: &mut Vec<Control>, id: PluginId) {
        rows.push(link(BACK, "\u{2039}  plugins", PluginLink::Quiet, true).with_tooltip("Back to plugins"));
        let package = self.installed_plugin(id);
        let offer = self.plugin_offer(id);
        let name = package
            .map(|p| p.name.as_str())
            .or_else(|| offer.map(|o| o.name))
            .unwrap_or(id.as_str());
        let mut metadata = offer
            .map_or(if id.as_str().ends_with("@wisp") { "Wisp" } else { "" }, |o| o.author)
            .to_owned();
        if let Some(version) = package
            .and_then(|p| p.version.as_deref())
            .or_else(|| offer.map(|o| o.version))
        {
            if !metadata.is_empty() {
                metadata.push_str(" \u{00b7} ");
            }
            metadata.push_str(version);
        }
        let progress = self.plugin_progress(id);
        let mut status = self.plugin_status(id.as_str(), package);
        if package.is_none() && offer.is_some_and(|o| !o.compatible) {
            push_notice(&mut status, "Needs a different Wisp version");
        }
        if package.is_none() && offer.is_none() {
            push_notice(&mut status, "Plugin unavailable");
        }
        let button = offer.and_then(|o| {
            self.store_button(
                o,
                package.is_some(),
                if package.is_some() { 48. } else { 0. },
                "store-update",
            )
        });
        let trailing = if !progress.is_empty() || (button.is_some() && package.is_some()) {
            124.
        } else if button.is_some() || package.is_some() {
            62.
        } else {
            0.
        };
        let entry = Entry {
            id: id.as_str(),
            name,
            description: "",
            package,
            offer,
        };
        rows.push(entry.control(
            "plugin-hero",
            &metadata,
            PluginEntry {
                style: EntryStyle::Detail,
                status,
                author: None,
                state: progress,
                picture: None,
            },
            trailing,
        ));
        rows.extend(button);
        let togglable = package.is_some() || self.config.plugins.contains_key(id.as_str());
        if togglable && progress.is_empty() {
            rows.push(toggle(
                id.as_str(),
                name,
                self.config.plugins.get(id.as_str()).copied().unwrap_or(false),
                true,
            ));
        }
        self.plugin_prompt(rows, id, name);
        rows.push(
            Control::new(
                "plugin-picture",
                name,
                "",
                Kind::PluginPicture(picture(package, offer)),
                true,
            )
            .with_plugin_tile(id.as_str(), image(package, offer)),
        );
        if let Some(package) = package {
            let start = rows.len();
            self.plugin_setting_rows(rows, id, &package.settings, &package.shortcuts, "");
            if !progress.is_empty() {
                for c in &mut rows[start..] {
                    c.enabled = false;
                }
            }
            if let Some(keyword) = &package.launcher_keyword {
                rows.push(Control::new(
                    "plugin-keyword",
                    "Launcher keyword",
                    keyword,
                    Kind::Heading,
                    true,
                ));
            }
        } else if let Some(offer) = offer {
            rows.push(heading("plugin-description", offer.description));
        }
        if offer.is_some_and(|o| o.homepage.is_some()) {
            rows.push(link(
                &format!("store-homepage:{}", id.as_str()),
                "Website",
                PluginLink::Quiet,
                true,
            ));
        }
        if togglable {
            rows.push(link(
                &format!("store-remove:{}", id.as_str()),
                "Remove",
                PluginLink::Danger,
                !self.plugin_busy(),
            ));
        }
    }

    fn plugin_search_rows(&self, rows: &mut Vec<Control>, query: &str) {
        let start = rows.len();
        rows.push(heading("group:installed", "Installed plugins"));
        if let Some(installed) = &self.installed_plugins {
            for (id, package) in installed {
                let Some(parsed) = PluginId::parse(id) else { continue };
                let entry = Entry {
                    id,
                    name: &package.name,
                    description: &package.description,
                    package: Some(package),
                    offer: self.plugin_offer(parsed),
                };
                let details = !package.settings.is_empty() || !package.shortcuts.is_empty();
                let control = toggle(
                    id,
                    entry.name,
                    self.config.plugins.get(id).copied().unwrap_or(false),
                    true,
                )
                .with_official(entry.official())
                .with_plugin_tile(id, image(entry.package, entry.offer));
                let own_match = control.matches(query) || controls::matched(entry.description, query).is_some();
                let settings_match = package
                    .settings
                    .iter()
                    .any(|s| controls::matched(&s.label, query).is_some())
                    || package
                        .shortcuts
                        .iter()
                        .any(|s| controls::matched(&s.name, query).is_some());
                if !own_match && !settings_match {
                    continue;
                }
                let mut hint = entry.description.to_owned();
                let status = self.plugin_status(id, Some(package));
                if !status.is_empty() {
                    push_notice(&mut hint, &status);
                }
                rows.push(
                    Control::new(&control.id, entry.name, &hint, control.kind.clone(), true)
                        .with_plugin_tile(id, image(entry.package, entry.offer))
                        .with_official(entry.official())
                        .reserve_trailing(if details { 178. } else { 100. }),
                );
                rows.push(button(&format!("plugin-search:{id}"), "Details", 58., 46., true));
                if details && !settings_match {
                    rows.push(
                        button(&format!("plugin-expand:{id}"), "Settings", 66., 112., true)
                            .with_tooltip("Settings")
                            .with_selected(self.expanded_plugin_settings.contains(&parsed)),
                    );
                }
                if settings_match || self.expanded_plugin_settings.contains(&parsed) {
                    self.plugin_setting_rows(
                        rows,
                        parsed,
                        &package.settings,
                        &package.shortcuts,
                        if own_match { "" } else { query },
                    );
                }
            }
        }
        let folder = link("open-plugins", "Open plugins folder", PluginLink::Quiet, true);
        if folder.matches(query) {
            rows.push(folder);
        }
        if rows.len() == start + 1 {
            rows.pop();
        }

        let Some(index) = self.plugin_store.ready() else { return };
        let start = rows.len();
        rows.push(heading("group:browse", "Discover plugins"));
        for offer in index.search(query) {
            if self.installed_plugin(offer.id).is_some() {
                continue;
            }
            let id = offer.id.as_str();
            let entry = Entry {
                id,
                name: offer.name,
                description: offer.description,
                package: None,
                offer: Some(offer),
            };
            let mut status = self.plugin_status(id, None);
            if !offer.compatible {
                push_notice(&mut status, "Needs a different Wisp version");
            }
            let progress = self.plugin_progress(offer.id);
            if !progress.is_empty() {
                push_notice(&mut status, progress);
            }
            rows.push(entry.control(
                "store-listing",
                entry.description,
                PluginEntry {
                    style: EntryStyle::Installed,
                    status,
                    author: None,
                    state: "",
                    picture: None,
                },
                if offer.compatible { 92. } else { 24. },
            ));
            rows.extend(self.store_button(offer, false, 26., "browse-update"));
            self.plugin_prompt(rows, offer.id, offer.name);
        }
        if rows.len() == start + 1 {
            rows.pop();
        }
    }
}

pub(super) fn picture_height(r: D2D_RECT_F) -> f32 {
    ((r.right - r.left) / 2.8).clamp(88., 134.)
}

pub(super) fn entry_height(entry: &PluginEntry, width: f32) -> f32 {
    let status = if entry.status.is_empty() {
        0.
    } else {
        18. * entry
            .status
            .lines()
            .map(|line| {
                let capacity = ((width - 68.) / 7.).max(10.);
                (line.chars().count() as f32 / capacity).ceil().max(1.)
            })
            .sum::<f32>()
    };
    let body = match entry.style {
        EntryStyle::Installed => 64.,
        EntryStyle::Detail => 62.,
        EntryStyle::Card => picture_height(rect(0., 0., width, 0.)) + 70.,
    };
    body + status + if entry.author.is_some() { 24. } else { 0. }
}

/// Layout uses the same rectangles for pointer hit testing, keyboard focus and drawing.
pub(super) fn layout(rows: &mut [Control], width: f32, top: f32) -> f32 {
    let inset = if width < 780. { 32. } else { controls::INSET };
    let left = controls::SIDEBAR + inset;
    let right = width - inset;
    let span = right - left;
    let columns = if span >= 552. { 2 } else { 1 };
    let card_width = (span - (columns - 1) as f32 * CARD_GAP) / columns as f32;
    let mut y = top + 6.;
    let mut previous = rect(left, y, right, y);
    let mut action_row = previous;
    let mut tab_bottom = None;
    let mut detail_actions = false;
    let mut card_column = 0;
    let mut card_bottom = y;
    let mut index = 0;
    while index < rows.len() {
        let after_homepage = index > 0 && previous.left == left && rows[index - 1].id.starts_with("store-homepage:");
        let c = &mut rows[index];
        match &c.kind {
            Kind::PluginLink(PluginLink::Tab) => {
                let (x, w) = if c.id == YOURS { (left, 58.) } else { (left + 70., 78.) };
                c.rect = rect(x, y, x + w, y + 40.);
                if c.id == DISCOVER {
                    tab_bottom = Some(y + 40.);
                    y += 52.;
                }
            }
            Kind::Text(_) if c.id == controls::STORE_SEARCH => {
                let bottom = tab_bottom.unwrap_or(y);
                let search_width = (span - 164.).clamp(116., 210.);
                c.rect = rect(right - search_width, bottom - 42., right, bottom - 2.);
            }
            Kind::PluginButton { .. } if c.id == "store-update-all" => {
                let bottom = tab_bottom.unwrap_or(y);
                c.rect = rect(right - 88., bottom - 36., right, bottom - 8.);
            }
            Kind::PluginButton { width, offset, .. } => {
                c.rect = right_field(
                    &rect(
                        action_row.left,
                        action_row.top,
                        action_row.right - offset,
                        action_row.bottom,
                    ),
                    *width,
                    28.,
                );
            }
            Kind::Toggle(_) if c.id.starts_with("plugin:") => {
                let right = action_row.right - if detail_actions { 0. } else { 26. };
                c.rect = right_field(
                    &rect(action_row.left, action_row.top, right, action_row.bottom),
                    42.,
                    34.,
                );
            }
            Kind::PluginEntry(entry) if entry.style == EntryStyle::Card => {
                let x = left + card_column as f32 * (card_width + CARD_GAP);
                let h = entry_height(entry, card_width);
                c.rect = rect(x, y, x + card_width, y + h);
                let actions_top = y + picture_height(c.rect);
                action_row = rect(x, actions_top + 5., x + card_width, actions_top + 39.);
                card_bottom = card_bottom.max(y + h + CARD_GAP);
                card_column += 1;
                if card_column == columns {
                    y = card_bottom;
                    card_column = 0;
                }
            }
            _ => {
                if card_column != 0 {
                    y = card_bottom;
                    card_column = 0;
                }
                match &c.kind {
                    Kind::PluginEntry(entry) => {
                        detail_actions = entry.style == EntryStyle::Detail;
                        let height = entry_height(entry, span);
                        c.rect = rect(left, y, right, y + height);
                        action_row = rect(left, y, right, y + 62.);
                        y += height;
                    }
                    Kind::PluginPicture(_) => {
                        y += 14.;
                        let height = (span / 2.8).clamp(120., 236.);
                        c.rect = rect(left, y, right, y + height);
                        y += height + 10.;
                    }
                    Kind::PluginLink(_) => {
                        let (x, w, pad) = match c.id.as_str() {
                            BACK => (left, 98., 0.),
                            "open-plugins" => (left, 156., 8.),
                            "plugins-find-more" => (left, 134., -14.),
                            "store-retry" => (left, 92., -14.),
                            id if id.starts_with("store-homepage:") => (left, 72., 6.),
                            _ if after_homepage => (left + 80., 72., -34.),
                            _ => (left, 72., 6.),
                        };
                        rows[index].rect = rect(x, y + pad, x + w, y + pad + 34.);
                        y += pad + 34. + if rows[index].id == BACK { 12. } else { 0. };
                    }
                    Kind::PluginPrompt => {
                        let h = if span < 440. || c.label.chars().count() > 55 {
                            64.
                        } else {
                            50.
                        };
                        c.rect = rect(left, y, right, y + h);
                        action_row = c.rect;
                        y += h + 8.;
                    }
                    _ => {
                        // The detail settings use the normal Settings controls and inline actions.
                        let end = rows[index + 1..]
                            .iter()
                            .position(|c| {
                                matches!(
                                    c.kind,
                                    Kind::PluginLink(_)
                                        | Kind::PluginPicture(_)
                                        | Kind::PluginEntry(_)
                                        | Kind::PluginPrompt
                                        | Kind::PluginButton { .. }
                                ) || c.id == controls::STORE_SEARCH
                            })
                            .map_or(rows.len(), |offset| index + 1 + offset);
                        y = controls::layout_at(&mut rows[index..end], left, left, right, y, false);
                        previous = rows[end - 1].rect;
                        index = end;
                        continue;
                    }
                }
                previous = rows[index].rect;
            }
        }
        index += 1;
    }
    y.max(card_bottom) + 20.
}
