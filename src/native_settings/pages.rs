use super::*;
const PRESETS: [&str; 9] = [
    "#000000FF",
    "#0F172ABF",
    "#1E3A8ABF",
    "#0F766EBF",
    "#166534BF",
    "#6B21A8BF",
    "#9F1239BF",
    "#B45309BF",
    "#475569BF",
];
fn append_notice(text: &mut String, notice: &str) {
    if !text.is_empty() {
        text.push('\n');
    }
    text.push_str(notice);
}

fn plugin_button(action: &str, id: PluginId, label: &'static str, width: f32, offset: f32, enabled: bool) -> Control {
    Control::new(
        &format!("{action}:{}", id.as_str()),
        "",
        "",
        Kind::PluginButton {
            label,
            icon: None,
            width,
            offset,
            destructive: false,
        },
        enabled,
    )
}

fn plugin_prompt(rows: &mut Vec<Control>, id: PluginId, text: &str, confirm: &'static str, destructive: bool) {
    rows.push(Control::new(
        &format!("store-prompt:{}", id.as_str()),
        text,
        "",
        Kind::PluginPrompt,
        true,
    ));
    rows.push(Control::new(
        &format!("store-confirm:{}", id.as_str()),
        "",
        "",
        Kind::PluginButton {
            label: confirm,
            icon: None,
            width: 72.,
            offset: 0.,
            destructive,
        },
        true,
    ));
    rows.push(plugin_button("store-cancel", id, "Cancel", 68., 80., true));
}

impl Settings {
    pub(super) fn page_rows(&self, page: usize, rows: &mut Vec<Control>) {
        if let Some(step) = self.welcome {
            self.welcome_rows(rows, step);
            return;
        }
        match page {
            GENERAL => self.general_rows(rows),
            DOCK => self.dock_rows(rows),
            LAUNCHER => self.launcher_rows(rows),
            APPEARANCE => self.appearance_rows(rows),
            ABOUT => self.about_rows(rows),
            _ => {}
        }
    }

    fn welcome_rows(&self, rows: &mut Vec<Control>, step: usize) {
        let edge_name = crate::dock::logic::Edge::parse(&self.config.dock_edge).name();
        let mut add =
            |id: &str, label: &str, hint: &str, kind: Kind| rows.push(Control::new(id, label, hint, kind, true));
        if step == 0 {
            add(
                "intro",
                &format!(
                    "Move the pointer to the {edge_name} edge of the screen to see the dock. Press the shortcut, type a few letters of an app or file, and press Enter."
                ),
                "",
                Kind::Heading,
            );
        }
        if step < 2 {
            self.shortcut_rows(rows, true);
        } else {
            add("autostart", "Start with Windows", "", Kind::Toggle(self.autostart));
            add(
                "tray-hint",
                "To change settings later, right-click the Wisp icon in the notification area and select Settings. With the dock, the icon is behind the \u{2304} button.",
                "",
                Kind::Heading,
            );
        }
        if step > 0 {
            rows.push(Control::new("back", "", "", Kind::Button("Back".into()), true));
        }
        rows.push(Control::new(
            "next",
            "",
            "",
            Kind::Button(if step == 2 { "Done" } else { "Next" }.into()),
            self.error.is_none(),
        ));
    }

    fn shortcut_rows(&self, rows: &mut Vec<Control>, welcome: bool) {
        let c = &self.config;
        let mut add_enabled = |id: &str, label: &str, hint: &str, kind, enabled| {
            rows.push(Control::new(id, label, hint, kind, enabled));
        };
        add_enabled(
            "win_key",
            "Use Win key",
            "Tap Win alone to open Wisp instead of Start.",
            Kind::Toggle(c.win_key),
            true,
        );
        add_enabled(
            "hotkey",
            "Shortcut",
            if c.win_key && !welcome {
                "Turn off Use Win key to choose a shortcut."
            } else {
                ""
            },
            Kind::Text(c.hotkey.clone()),
            !c.win_key,
        );
        add_enabled(
            "record",
            "",
            "",
            Kind::Button(
                if self.recording.as_deref() == Some("hotkey") {
                    "Press a shortcut..."
                } else {
                    "Record"
                }
                .into(),
            ),
            !c.win_key,
        );
        if !c.win_key && system::has_shortcut_conflict(&c.hotkey, self.conflict) {
            add_enabled(
                "warning",
                "PowerToys Run also uses Alt+Space.",
                "Choose another shortcut or turn off PowerToys Run.",
                Kind::Heading,
                true,
            );
        }
    }

    fn general_rows(&self, rows: &mut Vec<Control>) {
        rows.push(Control::new("group:shortcut", "shortcut", "", Kind::Heading, true));
        self.shortcut_rows(rows, false);
        let c = &self.config;
        let mut add_enabled = |id: &str, label: &str, hint: &str, kind, enabled| {
            rows.push(Control::new(id, label, hint, kind, enabled));
        };
        add_enabled("group:startup", "startup", "", Kind::Heading, true);
        add_enabled(
            "autostart",
            "Start with Windows",
            "",
            Kind::Toggle(self.autostart),
            true,
        );
        add_enabled("group:updates", "updates", "", Kind::Heading, true);
        add_enabled(
            "check_for_updates",
            "Check automatically",
            if crate::channel::NIGHTLY {
                "Nightly builds skip checks."
            } else {
                "Daily, except on metered connections."
            },
            Kind::Toggle(c.check_for_updates),
            true,
        );
        self.update_rows(rows);
        rows.push(Control::new("group:config", "config", "", Kind::Heading, true));
        self.config_rows(rows);
    }

    pub(super) fn config_rows(&self, rows: &mut Vec<Control>) {
        rows.push(Control::new(
            "open-config",
            "Config file",
            &self.store.path.display().to_string(),
            Kind::Button("Open".into()),
            true,
        ));
        if self.error.is_some() {
            rows.push(Control::new(
                "reload",
                "",
                "",
                Kind::Button("Reload config".into()),
                true,
            ));
        }
    }

    fn dock_rows(&self, rows: &mut Vec<Control>) {
        let c = &self.config;
        let edge = crate::dock::logic::Edge::parse(&c.dock_edge);
        let mut add_enabled = |id: &str, label: &str, hint: &str, kind, enabled| {
            rows.push(Control::new(id, label, hint, kind, enabled));
        };
        add_enabled("group:where", "position", "", Kind::Heading, true);
        add_enabled("dock", "Show the dock", "", Kind::Toggle(c.dock), true);
        let edge_choices = [("bottom", "Bottom"), ("left", "Left"), ("right", "Right")];
        let edge_selected = edge_choices
            .iter()
            .position(|(value, _)| *value == edge.name())
            .unwrap_or(0);
        add_enabled(
            "dock_edge",
            "Edge",
            "",
            Kind::Select {
                choices: edge_choices
                    .into_iter()
                    .map(|(value, label)| (value.into(), label.into()))
                    .collect(),
                selected: edge_selected,
            },
            c.dock,
        );
        let mut screens = vec![
            ("pointer".into(), "Follow the pointer".into()),
            ("main".into(), "Main screen".into()),
        ];
        screens.extend(crate::screens::list().into_iter().map(|s| (s.id, s.name)));
        if !c.dock_screen.is_empty() && !screens.iter().any(|(v, _)| v.eq_ignore_ascii_case(&c.dock_screen)) {
            screens.push((c.dock_screen.clone(), "A screen that isn't connected".into()));
        }
        let selected = screens
            .iter()
            .position(|(v, _)| v.eq_ignore_ascii_case(&c.dock_screen))
            .unwrap_or(0);
        add_enabled(
            "dock_screen",
            "Screen",
            if !c.dock_autohide && matches!(c.dock_screen.as_str(), "" | "pointer") {
                "Uses the main screen when the dock stays visible."
            } else {
                ""
            },
            Kind::Select {
                choices: screens,
                selected,
            },
            c.dock,
        );
        add_enabled(
            "hide_taskbar",
            "Hide the taskbar",
            "It comes back when Wisp quits.",
            Kind::Toggle(c.hide_taskbar),
            true,
        );
        add_enabled("group:when", "visibility", "", Kind::Heading, true);
        add_enabled(
            "dock_autohide",
            "Keep the dock visible",
            "Windows won't cover the dock.",
            Kind::Toggle(!c.dock_autohide),
            c.dock,
        );
        add_enabled(
            "dock_dodge_windows",
            "Hide only when windows overlap",
            "",
            Kind::Toggle(c.dock_dodge_windows),
            c.dock && c.dock_autohide,
        );
        add_enabled(
            "dock_over_fullscreen",
            "Show over fullscreen apps",
            "",
            Kind::Toggle(c.dock_over_fullscreen),
            c.dock,
        );
        add_enabled(
            "dock_hotkey",
            "Dock lock shortcut",
            "Press again to unlock. Leave blank to turn off.",
            Kind::Text(c.dock_hotkey.clone()),
            c.dock,
        );
        add_enabled(
            "record_dock",
            "",
            "",
            Kind::Button(
                if self.recording.as_deref() == Some("dock_hotkey") {
                    "Press a shortcut..."
                } else {
                    "Record"
                }
                .into(),
            ),
            c.dock,
        );
        add_enabled("group:apps", "apps", "", Kind::Heading, true);
        add_enabled(
            "dock_search_button",
            "Search button",
            "",
            Kind::Toggle(c.dock_search_button),
            c.dock,
        );
        let choices = vec![
            ("thumbnails".into(), "Previews".into()),
            ("multiple".into(), "Titles, for multiple windows".into()),
            ("always".into(), "Titles, always".into()),
            ("off".into(), "Off".into()),
        ];
        let selected = choices.iter().position(|(v, _)| v == c.window_list.name()).unwrap_or(0);
        add_enabled(
            "window_list",
            "App window list",
            "Shown when you hover an app.",
            Kind::Select { choices, selected },
            c.dock,
        );
        add_enabled(
            "win_number_keys",
            "Win+number opens dock apps",
            "Add Shift to open a new window.",
            Kind::Toggle(c.win_number_keys),
            c.dock,
        );
        let pins = crate::dock::pins::load(&self.store.path.with_file_name("dock-pins.toml")).len();
        add_enabled(
            "unpin",
            "Pinned apps",
            &format!("{pins} pinned"),
            Kind::Button("Unpin all".into()),
            c.dock && pins > 0,
        );
        add_enabled("group:status", "status", "", Kind::Heading, true);
        add_enabled(
            "group-status",
            "Group status icons",
            "",
            Kind::Toggle(!c.dock_status_group.is_empty()),
            c.dock && (!c.dock_status_group.is_empty() || !c.dock_status_icons.is_empty()),
        );
        for (name, title) in [
            ("sound", "Sound"),
            ("battery", "Battery"),
            ("wifi", "Wi-Fi"),
            ("bluetooth", "Bluetooth"),
        ] {
            let selected = if c.dock_status_group.iter().any(|s| s == name) {
                0
            } else if c.dock_status_icons.iter().any(|s| s == name) {
                1
            } else {
                2
            };
            add_enabled(
                &format!("status:{name}"),
                title,
                "",
                Kind::Select {
                    choices: vec![
                        ("group".into(), "In group".into()),
                        ("icon".into(), "Own icon".into()),
                        ("hidden".into(), "Hidden".into()),
                    ],
                    selected,
                },
                c.dock,
            );
        }
    }

    fn appearance_rows(&self, rows: &mut Vec<Control>) {
        let c = &self.config;
        let mut add = |id: &str, label: &str, hint: &str, kind: Kind, enabled| {
            rows.push(Control::new(id, label, hint, kind, enabled))
        };
        add("group:theme", "theme", "", Kind::Heading, true);
        for (id, label, hint, values, current) in [
            (
                "theme",
                "Theme",
                "",
                vec![("system", "System"), ("dark", "Dark"), ("light", "Light")],
                c.theme.name(),
            ),
            (
                "backdrop",
                "Backdrop",
                "",
                vec![("acrylic", "Acrylic"), ("mica", "Mica"), ("solid", "Solid")],
                c.backdrop.name(),
            ),
        ] {
            let selected = values.iter().position(|(v, _)| *v == current).unwrap_or(0);
            add(
                id,
                label,
                hint,
                Kind::Select {
                    choices: values.into_iter().map(|(v, l)| (v.into(), l.into())).collect(),
                    selected,
                },
                true,
            );
        }
        add(
            "transparency",
            "Transparency",
            "Applies to Acrylic and Mica.",
            Kind::Slider {
                value: i64::from(c.transparency),
                min: 0,
                max: 100,
            },
            c.backdrop != Backdrop::Solid,
        );
        add("group:color", "color", "", Kind::Heading, true);
        // The Windows accent, a few named colors, and a color set in config.toml.
        let mut choices: Vec<(String, String)> = std::iter::once(("", "Windows accent"))
            .chain(HIGHLIGHTS.iter().copied())
            .map(|(value, label)| (value.into(), label.into()))
            .collect();
        let current = c.highlight_color.trim().to_uppercase();
        if !current.is_empty() && !choices.iter().any(|(value, _)| *value == current) {
            choices.push((current.clone(), format!("Custom {current}")));
        }
        let selected = choices.iter().position(|(value, _)| *value == current).unwrap_or(0);
        add(
            "highlight_color",
            "Highlight color",
            "Selections and matches in the launcher.",
            Kind::Select { choices, selected },
            true,
        );
        let tint_on = !c.dock_color.is_empty();
        add(
            "custom-color",
            "Tint dock and launcher",
            "",
            Kind::Toggle(tint_on),
            true,
        );
        let color = self.shown_color();
        add(
            "preset",
            "Dock color",
            "",
            Kind::Select {
                choices: PRESETS.iter().map(|s| (s.to_string(), s.to_string())).collect(),
                selected: if c.dock_color.is_empty() && self.pending_color.is_none() {
                    PRESETS.len()
                } else {
                    PRESETS
                        .iter()
                        .position(|s| s.eq_ignore_ascii_case(color))
                        .unwrap_or(PRESETS.len())
                },
            },
            tint_on,
        );
        add(
            "picker",
            "Custom color",
            "Opacity applies to Acrylic.",
            Kind::Button(color.into()),
            tint_on,
        );
        if tint_on && self.picker {
            add("dock_color_hex", "Hex", "", Kind::Text(color.into()), true);
            for ((id, label), value) in [
                ("red", "Red"),
                ("green", "Green"),
                ("blue", "Blue"),
                ("alpha", "Opacity"),
            ]
            .into_iter()
            .zip(rgba(color))
            {
                add(
                    id,
                    label,
                    "",
                    Kind::Text(value.to_string()),
                    id != "alpha" || c.backdrop == Backdrop::Acrylic,
                );
            }
        }
        add("group:spacing", "size", "", Kind::Heading, true);
        add(
            "dock_icon_size",
            "App icon size",
            "",
            Kind::Slider {
                value: c.dock_icon_size as i64,
                min: 24,
                max: 40,
            },
            c.dock,
        );
        add(
            "dock_margin",
            "Dock margin",
            "",
            Kind::Slider {
                value: i64::from(c.dock_margin),
                min: 0,
                max: 24,
            },
            c.dock,
        );
    }

    fn launcher_rows(&self, rows: &mut Vec<Control>) {
        let c = &self.config;
        let edge = crate::dock::logic::Edge::parse(&c.dock_edge);
        let mut add = |id: &str, label: &str, hint: &str, kind: Kind, enabled| {
            rows.push(Control::new(id, label, hint, kind, enabled))
        };
        add("group:results", "results", "", Kind::Heading, true);
        add(
            "max_results",
            "Visible results",
            "",
            Kind::Slider {
                value: c.max_results as i64,
                min: 1,
                max: 20,
            },
            true,
        );
        add(
            "show_recent",
            "Recent apps",
            "Shown before you type.",
            Kind::Toggle(c.show_recent),
            true,
        );
        add(
            "clear_search",
            "Clear search after opening",
            "",
            Kind::Toggle(c.clear_search),
            true,
        );
        add("group:placement", "position", "", Kind::Heading, true);
        add(
            "position",
            "Launcher at the bottom",
            "",
            Kind::Toggle(c.position == Position::Bottom),
            !c.dock || !edge.vertical(),
        );
        add("group:web", "web", "", Kind::Heading, true);
        add(
            "search_url",
            "Web search URL",
            "Use {query} for the search text.",
            Kind::Text(c.search_url.clone()),
            true,
        );
        add("group:files", "files", "", Kind::Heading, true);
        add("file_search", "File search", "", Kind::Toggle(c.file_search), true);
        add(
            "file_search_everything",
            "Use Everything",
            "Search every drive while Everything runs.",
            Kind::Toggle(c.file_search_everything),
            c.file_search,
        );
        add(
            "folder",
            "Skipped folders",
            "Folders starting with a dot are always skipped.",
            Kind::Text(self.folder.clone()),
            c.file_search,
        );
        add("add-folder", "", "", Kind::Button("Add".into()), c.file_search);
        for (i, name) in c.file_search_exclude.iter().enumerate() {
            add(
                &format!("remove:{i}"),
                name,
                "",
                Kind::Button("Remove".into()),
                c.file_search,
            );
        }
    }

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
                .indented()
                .with_unit(unit)
                .reserve_trailing(trailing),
            );
            match &setting.kind {
                SettingKind::Path { .. } => rows.push(
                    Control::new(
                        &format!("plugin-path:{}:{}", id.as_str(), setting.key),
                        "",
                        "",
                        Kind::Button("Browse".into()),
                        true,
                    )
                    .indented(),
                ),
                SettingKind::Secret if matches!(value, Value::Text(text) if !text.is_empty()) => rows.push(
                    Control::new(
                        &format!("plugin-secret-clear:{}:{}", id.as_str(), setting.key),
                        "",
                        "",
                        Kind::Button("Clear".into()),
                        true,
                    )
                    .indented(),
                ),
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
                Control::new(&target, &shortcut.name, &hint, Kind::Text(spec.to_owned()), true)
                    .indented()
                    .reserve_trailing(126.),
            );
            let recording = self.recording.as_deref() == Some(target.as_str());
            rows.push(
                Control::new(
                    &format!("plugin-shortcut-record:{}:{}", id.as_str(), shortcut.id),
                    "",
                    "",
                    Kind::Button(if recording { "Press a shortcut..." } else { "Record" }.into()),
                    true,
                )
                .indented(),
            );
        }
        if modified || shortcuts_modified {
            rows.push(
                Control::new(
                    &format!("plugin-reset:{}", id.as_str()),
                    "",
                    "",
                    Kind::Button("Reset".into()),
                    true,
                )
                .indented(),
            );
        }
    }

    pub(super) fn plugin_rows(&self, rows: &mut Vec<Control>, query: &str) {
        use plugin_store::{Action, Browse};

        let installed_start = rows.len();
        let on_page = self.page == PLUGINS;
        let heading = if on_page { "Installed" } else { "Installed plugins" };
        rows.push(Control::new("group:installed", heading, "", Kind::Heading, true));
        if plugins::disabled() && query.is_empty() {
            rows.push(Control::new(
                "plugins-off",
                "Plugins are off for this run.",
                "",
                Kind::Heading,
                true,
            ));
        }
        let busy = self.plugin_store.editing.is_some();
        if on_page && query.is_empty() && self.plugin_store.updates.len() > 1 {
            rows.push(Control::new(
                "store-update-all",
                "",
                "",
                Kind::Button("Update all".into()),
                !busy && !self.plugin_store.checking_updates && self.plugin_store.confirmation.is_none(),
            ));
        }
        if let Some(installed) = &self.installed_plugins {
            let listing = plugins::listing(installed, &self.config.plugins, &self.plugin_failures);
            if listing.is_empty() && query.is_empty() {
                rows.push(Control::new(
                    "plugins-empty",
                    "No plugins installed.",
                    "",
                    Kind::Heading,
                    true,
                ));
            }
            for row in listing {
                let mut hint = row.description.to_owned();
                if let Some(status) = row.status {
                    append_notice(&mut hint, status.message());
                }
                let id = PluginId::parse(row.id);
                // Match against the regular row even while its actions and text change.
                let toggle_id = format!("plugin:{}", row.id);
                let package = installed.get(row.id);
                let offer = id.and_then(|id| self.plugin_offer(id));
                let version =
                    package.and_then(|package| package.version.as_deref().or(offer.map(|offer| offer.version)));
                let image = package
                    .and_then(|package| package.icon.clone())
                    .map(controls::PluginImage::Installed);
                let toggle = Control::new(&toggle_id, row.name, &hint, Kind::Toggle(row.enabled), true)
                    .with_plugin_tile(row.id, image.clone())
                    .with_plugin_version(version);
                let settings = package.map_or(&[][..], |package| package.settings.as_slice());
                let shortcuts = package.map_or(&[][..], |package| package.shortcuts.as_slice());
                let setting_matches = !query.is_empty()
                    && (settings
                        .iter()
                        .any(|setting| controls::matched(&setting.label, query).is_some())
                        || shortcuts
                            .iter()
                            .any(|shortcut| controls::matched(&shortcut.name, query).is_some()));
                let row_matches = query.is_empty() || toggle.matches(query);
                if !row_matches && !setting_matches {
                    continue;
                }
                let Some(id) = id else {
                    rows.push(toggle);
                    continue;
                };
                if let Some((_, action)) = self.plugin_store.editing.filter(|(active, _)| *active == id) {
                    let progress = match action {
                        Action::Update => "Updating…",
                        Action::Remove => "Removing…",
                        Action::Install => "Installing…",
                    };
                    rows.push(
                        Control::new(&toggle_id, row.name, progress, Kind::Heading, true)
                            .with_official(row.id.ends_with("@wisp"))
                            .with_plugin_tile(row.id, image)
                            .with_plugin_version(version),
                    );
                    continue;
                }
                if let Some(prompt) = self
                    .plugin_store
                    .confirmation
                    .filter(|prompt| prompt.id == id && !prompt.in_browse)
                {
                    match prompt.action {
                        Action::Remove => {
                            plugin_prompt(rows, id, &format!("Remove {}?", row.name), "Remove", true);
                            continue;
                        }
                        Action::Update if let Some(offer) = offer => {
                            plugin_prompt(
                                rows,
                                id,
                                &format!("Made by {}, not checked by Wisp. Update?", offer.author),
                                "Update",
                                false,
                            );
                            continue;
                        }
                        _ => {}
                    }
                }
                let update = self.plugin_store.updates.get(&id);
                if let Some(version) = update {
                    hint = format!("Version {version} available");
                    if let Some(status) = row.status {
                        append_notice(&mut hint, status.message());
                    }
                }
                if let Some(error) = self.plugin_store.errors.get(&id) {
                    append_notice(&mut hint, error);
                }
                let gear = (!settings.is_empty() || !shortcuts.is_empty()) && !setting_matches;
                let expanded = self.expanded_plugin_settings.contains(&id);
                let website = offer.is_some_and(|offer| offer.homepage.is_some());
                let mut offset = if gear { 118. } else { 82. };
                let trailing = offset + 10. + if update.is_some() { 72. } else { 0. } + if website { 36. } else { 0. };
                rows.push(
                    Control::new(&toggle_id, row.name, &hint, Kind::Toggle(row.enabled), true)
                        .reserve_trailing(trailing)
                        .with_official(row.id.ends_with("@wisp"))
                        .with_plugin_tile(row.id, image)
                        .with_plugin_version(version),
                );
                if update.is_some() {
                    rows.push(plugin_button("store-update", id, "Update", 64., offset, !busy));
                    offset += 72.;
                }
                rows.push(
                    Control::new(
                        &format!("store-remove:{}", id.as_str()),
                        "",
                        "",
                        Kind::PluginButton {
                            label: "",
                            icon: Some(controls::TRASH),
                            width: 28.,
                            offset: 46.,
                            destructive: false,
                        },
                        !busy,
                    )
                    .with_tooltip("Remove"),
                );
                if gear {
                    rows.push(
                        Control::new(
                            &format!("plugin-expand:{}", id.as_str()),
                            "",
                            "",
                            Kind::PluginButton {
                                label: "",
                                icon: Some(controls::GEAR),
                                width: 28.,
                                offset: 82.,
                                destructive: false,
                            },
                            !busy,
                        )
                        .with_tooltip("Settings")
                        .with_selected(expanded),
                    );
                }
                if website {
                    rows.push(
                        Control::new(
                            &format!("installed-homepage:{}", id.as_str()),
                            "",
                            "",
                            Kind::PluginButton {
                                label: "Website",
                                icon: Some("\u{e774}"),
                                width: 28.,
                                offset,
                                destructive: false,
                            },
                            true,
                        )
                        .with_tooltip("Website"),
                    );
                }
                if expanded || setting_matches {
                    let query = if row_matches { "" } else { query };
                    self.plugin_setting_rows(rows, id, settings, shortcuts, query);
                }
            }
        } else if query.is_empty() {
            rows.push(Control::new(
                "plugins-scanning",
                "Looking for installed plugins…",
                "",
                Kind::Heading,
                true,
            ));
        }
        let folder = Control::new("open-plugins", "", "", Kind::Button("Open plugins folder".into()), true);
        if query.is_empty() || folder.matches(query) {
            rows.push(folder);
        }
        if rows.len() == installed_start + 1 {
            rows.pop();
        }

        let browse_start = rows.len();
        let heading = if on_page { "Browse" } else { "Browse plugins" };
        rows.push(Control::new("group:browse", heading, "", Kind::Heading, true));
        let local_search = on_page && query.is_empty();
        let browse_query = if local_search {
            rows.push(Control::new(
                controls::STORE_SEARCH,
                "",
                "",
                Kind::Text(self.store_query.text().into()),
                true,
            ));
            self.store_query.text().trim()
        } else {
            query
        };
        let listings_start = rows.len();
        match &self.plugin_store.browse {
            Browse::Idle | Browse::Loading if query.is_empty() => rows.push(Control::new(
                "store-loading",
                "Loading plugins…",
                "",
                Kind::Heading,
                true,
            )),
            Browse::Failed if query.is_empty() || self.page == PLUGINS => rows.push(Control::new(
                "store-retry",
                "Couldn't load plugins.",
                "",
                Kind::Button("Try again".into()),
                true,
            )),
            Browse::Ready(index) => {
                for row in index.search(browse_query) {
                    let id = row.id;
                    if let Some(prompt) = self
                        .plugin_store
                        .confirmation
                        .filter(|prompt| prompt.id == id && prompt.in_browse)
                    {
                        let label = if prompt.action == Action::Update {
                            "Update"
                        } else {
                            "Install"
                        };
                        plugin_prompt(
                            rows,
                            id,
                            &format!("Made by {}, not checked by Wisp. {label}?", row.author),
                            label,
                            false,
                        );
                        continue;
                    }
                    let package = self
                        .installed_plugins
                        .as_ref()
                        .and_then(|packages| packages.get(id.as_str()));
                    let installed = package.is_some();
                    let displayed_version = package
                        .and_then(|package| package.version.as_deref())
                        .unwrap_or(row.version);
                    let editing = self.plugin_store.editing.filter(|(active, _)| *active == id);
                    let badge = match editing {
                        Some((_, Action::Install)) => "Installing…",
                        Some((_, Action::Remove)) => "Removing…",
                        Some((_, Action::Update)) => "Updating…",
                        None if installed && !self.plugin_store.updates.contains_key(&id) => "Installed",
                        None => "",
                    };
                    let version = self.plugin_store.updates.get(&id);
                    let mut status = if !installed && !row.compatible {
                        "Needs a different Wisp version".to_owned()
                    } else {
                        String::new()
                    };
                    if let Some(error) = self.plugin_store.errors.get(&id) {
                        append_notice(&mut status, error);
                    }
                    let can_install = !installed && row.compatible && self.installed_plugins.is_some();
                    let can_update = installed && version.is_some();
                    let website = row.homepage.is_some();
                    let edit_button = (can_install || can_update) && editing.is_none();
                    let buttons = if edit_button { 72. } else { 0. } + if website { 82. } else { 0. };
                    let badge_width = if badge.is_empty() { 0. } else { 110. };
                    let available = version.map(|version| format!("Version {version} available"));
                    let description = available.as_deref().unwrap_or(row.description);
                    rows.push(
                        Control::new(
                            &format!("store-listing:{}", id.as_str()),
                            row.name,
                            description,
                            Kind::PluginListing {
                                author: row.author.into(),
                                unofficial: row.channel == crate::plugins::store::Channel::Unofficial,
                                status,
                                badge,
                                badge_offset: buttons,
                            },
                            true,
                        )
                        .reserve_trailing(buttons + badge_width)
                        .with_official(row.channel == crate::plugins::store::Channel::Official)
                        .with_plugin_tile(id.as_str(), row.icon.cloned().map(controls::PluginImage::Store))
                        .with_plugin_version(Some(displayed_version)),
                    );
                    if website {
                        rows.push(plugin_button(
                            "store-homepage",
                            id,
                            "Website",
                            74.,
                            if edit_button { 72. } else { 0. },
                            true,
                        ));
                    }
                    if edit_button {
                        let (action, label) = if can_update {
                            ("browse-update", "Update")
                        } else {
                            ("store-install", "Install")
                        };
                        rows.push(plugin_button(action, id, label, 64., 0., !busy));
                    }
                }
            }
            _ => {}
        }
        if rows.len() == listings_start {
            if query.is_empty() {
                rows.push(Control::new(
                    "store-empty",
                    if browse_query.is_empty() {
                        "No plugins to browse."
                    } else {
                        "No plugins match."
                    },
                    "",
                    Kind::Heading,
                    true,
                ));
            } else {
                rows.truncate(browse_start);
            }
        }
    }

    fn about_rows(&self, rows: &mut Vec<Control>) {
        let mut add =
            |id: &str, label: &str, hint: &str, kind: Kind| rows.push(Control::new(id, label, hint, kind, true));
        add("group:project", "project", "", Kind::Heading);
        let version = format!("Version {}", env!("CARGO_PKG_VERSION"));
        add("version", "Wisp", &version, Kind::Heading);
        add(
            "source",
            "Source code",
            "github.com/SumirSeth/wisp",
            Kind::Button("Open".into()),
        );
        // Also under General, beside the automatic check.
        self.update_status_rows(rows);
    }

    fn update_rows(&self, rows: &mut Vec<Control>) {
        self.update_status_rows(rows);
        if !self.preview && crate::install::standalone::can_install() {
            rows.push(Control::new(
                "install",
                "Install Wisp",
                "Adds Wisp to the Start menu and Settings → Apps.",
                Kind::Button("Install".into()),
                true,
            ));
        }
    }

    fn update_status_rows(&self, rows: &mut Vec<Control>) {
        let mut add = |id, label, hint: &str, kind| rows.push(Control::new(id, label, hint, kind, true));
        let (status, label) = match &self.updates {
            Updates::Idle => ("".into(), "Check for updates"),
            Updates::Checking => ("Checking for updates...".into(), "Checking..."),
            Updates::Latest => (
                if crate::channel::NIGHTLY {
                    "Nightly builds skip checks."
                } else {
                    "Up to date."
                }
                .into(),
                "Check again",
            ),
            Updates::Available(release) => (
                format!("Wisp {} is available.", release.version()),
                "Install and restart",
            ),
            Updates::Installing => ("Installing and restarting...".into(), "Installing..."),
            Updates::Failed(error) => (error.clone(), "Try again"),
        };
        // Package-manager installs update through their manager.
        let status = match crate::install::current_manager() {
            Some(manager) if status.is_empty() => manager.instruction().to_string(),
            _ => status,
        };
        let status = match self.update_notice.status(crate::util::now_secs()) {
            Some(last) if status.is_empty() => last,
            Some(last) => format!("{status} {last}"),
            None => status,
        };
        add("update-action", "Update status", &status, Kind::Button(label.into()));
        if matches!(self.updates, Updates::Available(_)) {
            add("release-notes", "", "", Kind::Link("What's new".into()));
        }
    }
    pub(super) fn shown_color(&self) -> &str {
        self.pending_color
            .as_deref()
            .unwrap_or(if self.config.dock_color.is_empty() {
                &self.color
            } else {
                &self.config.dock_color
            })
    }
    pub(super) fn cancel_color(&mut self) {
        self.pending_color = None;
        if !self.hwnd.is_invalid() {
            unsafe {
                let _ = KillTimer(Some(self.hwnd), super::COLOR_TIMER);
            }
        }
    }
    pub(super) fn flush_color(&mut self) {
        let value = self.pending_color.take();
        self.cancel_color();
        if let Some(value) = value
            && value != self.config.dock_color
        {
            self.save("dock_color", value.into());
        }
    }
    fn queue_color(&mut self, value: String) {
        self.color = value.clone();
        self.pending_color = Some(value);
        if !self.hwnd.is_invalid() {
            unsafe {
                SetTimer(Some(self.hwnd), super::COLOR_TIMER, 250, None);
            }
        }
        self.rebuild();
    }
    pub(super) fn edit_color(&mut self, text: &str, channel: Option<&str>) {
        let mut color = rgba(self.shown_color());
        if let Some(channel) = channel {
            let Ok(value) = text.parse::<u8>() else {
                self.error = Some("Enter a whole number from 0 to 255.".into());
                self.rebuild();
                return;
            };
            color[match channel {
                "red" => 0,
                "green" => 1,
                "blue" => 2,
                _ => 3,
            }] = value;
        } else {
            if text.is_empty() || crate::settings_config::validate_color(text).is_err() {
                self.error = Some("Use #RRGGBB or #RRGGBBAA.".into());
                self.rebuild();
                return;
            }
            let alpha = color[3];
            color = rgba(text);
            if text.trim().len() == 7 {
                color[3] = alpha;
            }
        }
        self.error = None;
        self.queue_color(format!(
            "#{:02X}{:02X}{:02X}{:02X}",
            color[0], color[1], color[2], color[3]
        ));
    }
    pub(super) fn add_folder(&mut self, text: &str) {
        let name = text.trim();
        if name.is_empty() || name.contains(['/', '\\']) {
            self.error = Some("Enter a folder name, such as node_modules.".into());
        } else if self
            .config
            .file_search_exclude
            .iter()
            .any(|s| s.eq_ignore_ascii_case(name))
        {
            self.error = Some("This folder name is already in the list.".into());
        } else {
            let mut folders = self.config.file_search_exclude.clone();
            folders.push(name.into());
            self.folder.clear();
            if self
                .focus
                .and_then(|i| self.controls.get(i))
                .is_some_and(|c| c.id == "folder")
            {
                self.editor = Editor::default();
            }
            self.save(
                "file_search_exclude",
                toml_edit::Value::Array(folders.iter().map(String::as_str).collect()),
            );
        }
        self.rebuild();
    }
    pub(super) fn page_action(&mut self, c: &Control, delta: i64, popup: bool, choice: Option<usize>) -> bool {
        if let Some(index) = c.id.strip_prefix("remove:").and_then(|s| s.parse::<usize>().ok()) {
            let mut folders = self.config.file_search_exclude.clone();
            if index < folders.len() {
                folders.remove(index);
                self.save(
                    "file_search_exclude",
                    toml_edit::Value::Array(folders.iter().map(String::as_str).collect()),
                );
            }
            return true;
        }
        match c.id.as_str() {
            "picker" => {
                self.picker = !self.picker;
            }
            "custom-color" => {
                if !self.config.dock_color.is_empty() {
                    self.color = self.shown_color().into();
                }
                self.cancel_color();
                self.save(
                    "dock_color",
                    if self.config.dock_color.is_empty() {
                        self.color.clone()
                    } else {
                        String::new()
                    }
                    .into(),
                );
            }
            "preset" => {
                if let Kind::Select { choices, selected } = &c.kind
                    && let Some(i) = self.choose(&c.rect, choices, *selected, delta, popup, choice)
                {
                    self.queue_color(choices[i].0.clone());
                }
            }
            "add-folder" => {
                self.add_folder(&self.folder.clone());
            }
            "update-action" => {
                if matches!(self.updates, Updates::Available(_)) {
                    self.install_update();
                } else if !self.preview {
                    self.check_updates();
                }
            }
            "install" => {
                if let Err(error) = crate::install::standalone::install_from_settings() {
                    crate::util::error_box(&error);
                }
            }
            "source" | "release-notes" => {
                let url = if c.id == "source" {
                    "https://github.com/SumirSeth/wisp"
                } else {
                    "https://github.com/SumirSeth/wisp/releases/latest"
                };
                if let Err(error) = system::open_link(self.hwnd, url) {
                    self.error = Some(error);
                    self.rebuild();
                }
            }
            "back" | "next" => {
                self.recording = None;
                if c.id == "next" && self.welcome == Some(2) {
                    unsafe {
                        let _ = PostMessageW(Some(self.hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
                    }
                } else {
                    if c.id == "next"
                        && !self.config.win_key
                        && let Err(error) = self.store.set("hotkey", self.config.hotkey.clone().into())
                    {
                        // Say why the step stays, rather than ignore the click.
                        self.error = Some(error);
                        self.rebuild();
                        return true;
                    }
                    self.welcome = self.welcome.map(|s| {
                        if c.id == "back" {
                            s.saturating_sub(1)
                        } else {
                            (s + 1).min(2)
                        }
                    });
                    self.conflict = system::powertoys_run_enabled().unwrap_or(false);
                    self.scroll = 0.;
                    self.focus = None;
                }
            }
            _ => return false,
        }
        self.rebuild();
        true
    }
    pub(super) fn text_changed(&mut self) {
        if self.focus == Some(0) {
            self.filter_changed();
            return;
        }
        let id = self
            .focus
            .and_then(|i| self.controls.get(i))
            .map(|c| c.id.clone())
            .unwrap_or_default();
        if id == controls::STORE_SEARCH {
            self.layout_rows();
            return;
        }
        let text = self.editor.text().to_owned();
        match id.as_str() {
            "hotkey" => {
                self.error = crate::hotkey::parse(&text)
                    .err()
                    .or_else(|| crate::settings_config::shortcut_clash(&id, &text, &self.config));
            }
            "dock_hotkey" => {
                self.error = (!text.trim().is_empty())
                    .then(|| crate::hotkey::parse(&text).err())
                    .flatten()
                    .or_else(|| crate::settings_config::shortcut_clash(&id, &text, &self.config));
            }
            // Checked as it is typed, and saved when the field is left.
            "search_url" => self.error = crate::settings_config::validate_url(&text).err(),
            "dock_color_hex" | "red" | "green" | "blue" | "alpha" if !text.is_empty() => {
                self.edit_color(&text, if id == "dock_color_hex" { None } else { Some(&id) });
            }
            _ => {}
        }
        self.rebuild();
    }
    pub(super) fn hit(&self, lp: LPARAM) -> Option<usize> {
        let (x, y) = self.pointer(lp);
        self.controls.iter().enumerate().rposition(|(i, c)| {
            let yy = y + if i >= SIDEBAR_COUNT { self.scroll } else { 0. };
            c.focusable()
                && !matches!(c.kind, Kind::PluginListing { .. })
                && (i < SIDEBAR_COUNT || y >= controls::HEADER)
                && controls::contains(c.rect, x, yy)
                && !c.badge_rect.is_some_and(|r| controls::contains(r, x, yy))
        })
    }

    pub(super) fn pointer(&self, lp: LPARAM) -> (f32, f32) {
        let scale = self.dpi() as f32 / 96.;
        let x = (lp.0 as u16 as i16) as f32 / scale;
        let y = ((lp.0 >> 16) as u16 as i16) as f32 / scale;
        (x, y)
    }
}
pub(super) fn rgba(text: &str) -> [u8; 4] {
    let hex = text.trim().trim_start_matches('#');
    let mut result = [0, 0, 0, 255];
    for (i, value) in result.iter_mut().enumerate() {
        if let Some(part) = hex.get(i * 2..i * 2 + 2) {
            *value = u8::from_str_radix(part, 16).unwrap_or(0);
        }
    }
    result
}

/// Highlight colors offered in Settings, dark enough for text on the light theme.
const HIGHLIGHTS: [(&str, &str); 8] = [
    ("#73559C", "Violet"),
    ("#0F6CBD", "Blue"),
    ("#0E7C86", "Teal"),
    ("#107C41", "Green"),
    ("#C4511F", "Orange"),
    ("#C42B1C", "Red"),
    ("#B4178E", "Pink"),
    ("#5F5F6B", "Graphite"),
];
