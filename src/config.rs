//! TOML config in `%APPDATA%\wisp\config.toml`.

use std::path::PathBuf;
use std::time::SystemTime;

use serde::Deserialize;

use crate::util;

use crate::config_write as write;

/// Created once `window_list` moved from "multiple" to previews, so a later
/// choice of "multiple" stays.
const PREVIEWS_MARKER: &str = "window-list-previews";
const TRANSPARENCY_MARKER: &str = "transparency-70";

/// Settings reads the same defaults.
pub const DEFAULT_CONFIG: &str = include_str!("default-config.toml");
/// Values for missing keys that differ from the default config. Settings
/// reads the same file.
pub const MISSING_KEYS: &str = include_str!("config-0.3.toml");

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Theme {
    System,
    Dark,
    Light,
}

impl Theme {
    /// The value in config.toml.
    pub fn name(self) -> &'static str {
        match self {
            Self::System => "system",
            Self::Dark => "dark",
            Self::Light => "light",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Backdrop {
    Acrylic,
    Mica,
    Solid,
}

impl Backdrop {
    /// The value in config.toml.
    pub fn name(self) -> &'static str {
        match self {
            Self::Acrylic => "acrylic",
            Self::Mica => "mica",
            Self::Solid => "solid",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Position {
    #[serde(alias = "top")]
    Center,
    /// The query box sits at the bottom of the screen, where the dock is.
    Bottom,
}

impl Position {
    /// The value in config.toml.
    pub fn name(self) -> &'static str {
        match self {
            Self::Center => "center",
            Self::Bottom => "bottom",
        }
    }
}

/// When hovering an app shows its window list.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum WindowListMode {
    Multiple,
    Always,
    #[default]
    Thumbnails,
    Off,
}

impl WindowListMode {
    /// The value in config.toml.
    pub fn name(self) -> &'static str {
        match self {
            Self::Multiple => "multiple",
            Self::Always => "always",
            Self::Thumbnails => "thumbnails",
            Self::Off => "off",
        }
    }
}

/// The one model of config.toml: the launcher runs on it and Settings shows
/// and edits it. Keys missing from the user's file take their value from
/// `config-0.3.toml`, then from the default config, so an old config means
/// the same to both.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Config {
    pub check_for_updates: bool,
    pub hide_taskbar: bool,
    pub dock: bool,
    pub dock_autohide: bool,
    pub dock_hotkey: String,
    pub dock_over_fullscreen: bool,
    /// The gap between the dock and its edge, 0 to 24 DIPs.
    pub dock_margin: u32,
    pub dock_dodge_windows: bool,
    pub dock_search_button: bool,
    pub dock_icon_size: usize,
    pub dock_order: Vec<String>,
    #[serde(default)]
    pub plugins: std::collections::BTreeMap<String, bool>,
    #[serde(
        default,
        rename = "plugin-settings",
        deserialize_with = "crate::plugins::settings::read_config"
    )]
    pub plugin_settings: crate::plugins::settings::ConfigValues,
    #[serde(
        default,
        rename = "plugin-shortcuts",
        deserialize_with = "crate::plugins::shortcuts::read_config"
    )]
    pub plugin_shortcuts: crate::plugins::shortcuts::ConfigValues,
    pub dock_status_group: Vec<String>,
    pub dock_status_icons: Vec<String>,
    /// `#RRGGBB` or `#RRGGBBAA`, or empty for the theme's colors.
    pub dock_color: String,
    /// `"pointer"`, `"main"`, or a screen's ID from Settings.
    pub dock_screen: String,
    /// `#RRGGBB` for selection, matches and switches, or empty for the Windows accent.
    pub highlight_color: String,
    /// How much of the acrylic or mica backdrop shows through, 0 to 100.
    pub transparency: u32,
    /// `"bottom"`, `"left"`, or `"right"`: the screen edge the dock sits on.
    pub dock_edge: String,
    /// Cities whose time the clock's card shows, such as "Tokyo".
    pub clock_zones: Vec<String>,
    pub hotkey: String,
    pub win_key: bool,
    pub win_number_keys: bool,
    pub max_results: usize,
    pub theme: Theme,
    pub backdrop: Backdrop,
    pub position: Position,
    pub show_recent: bool,
    pub clear_search: bool,
    pub search_url: String,
    pub file_search: bool,
    pub file_search_exclude: Vec<String>,
    pub file_search_everything: bool,
    pub window_list: WindowListMode,
    /// Your own bangs, in Kagi's format. They win over the built-in ones.
    #[serde(default)]
    pub bangs: Vec<crate::bangs::Bang>,
}

impl Default for Config {
    fn default() -> Self {
        Self::parse(DEFAULT_CONFIG).expect("valid default config")
    }
}

/// Why config.toml could not be used.
#[derive(Debug)]
pub struct ReadError {
    pub message: String,
    /// The file is locked for a moment, so reading it again later may work.
    pub retry: bool,
}

impl Config {
    /// The dock's color, or `None` for the theme's colors.
    pub fn dock_tint(&self) -> Option<crate::theme::Tint> {
        crate::theme::Tint::parse(&self.dock_color)
    }

    /// The chosen highlight as `0xRRGGBB`, or `None` for the Windows accent.
    /// Any opacity in the value is ignored: highlights are always opaque.
    pub fn highlight(&self) -> Option<u32> {
        crate::theme::Tint::parse(&self.highlight_color).map(|tint| tint.rgb)
    }

    pub fn path() -> PathBuf {
        util::data_dir().join("config.toml")
    }

    /// Asked each time the launcher opens, so it only reads the file's time
    /// and leaves creating the folder to `path`.
    pub fn modified() -> Option<SystemTime> {
        std::fs::metadata(util::data_path().join("config.toml"))
            .and_then(|m| m.modified())
            .ok()
    }

    /// Creates the default config on first run. Returns defaults and an error
    /// if the file cannot be read or parsed.
    pub fn load() -> (Config, Option<String>) {
        Self::read().unwrap_or_else(|error| (Config::default(), Some(error.message)))
    }

    /// Reads the config, creating the default one on first run. `Err` means
    /// the file cannot be read or parsed. A warning comes with a config that
    /// is usable, where one value fell back to its default.
    pub fn read() -> Result<(Config, Option<String>), ReadError> {
        Self::read_at(&Self::path())
    }

    fn read_at(path: &std::path::Path) -> Result<(Config, Option<String>), ReadError> {
        let text = match std::fs::read_to_string(path) {
            Ok(text) => text,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                let _ = std::fs::write(path, DEFAULT_CONFIG);
                DEFAULT_CONFIG.to_string()
            }
            // Preserve unreadable files, including locked files and invalid UTF-8.
            Err(e) => {
                return Err(ReadError {
                    message: format!("config.toml: {e}"),
                    // ERROR_SHARING_VIOLATION or ERROR_LOCK_VIOLATION: another program is saving it.
                    retry: matches!(e.raw_os_error(), Some(32 | 33)),
                });
            }
        };
        let mut config = Self::parse(&text).map_err(|error| ReadError {
            message: format!("config.toml: {error}"),
            retry: false,
        })?;
        let warnings: Vec<String> = [
            config.drop_unusable_color(),
            config.drop_unusable_edge(),
            crate::bangs::drop_unusable(&mut config.bangs),
        ]
        .into_iter()
        .flatten()
        .collect();
        let warning = (!warnings.is_empty()).then(|| warnings.join("\n"));
        Ok((config, warning))
    }

    /// Clears a `dock_color` that is not a color, which returns the dock to
    /// the theme's colors, and says what was wrong with it.
    fn drop_unusable_color(&mut self) -> Option<String> {
        let problem = unusable_color("dock_color", &self.dock_color)?;
        self.dock_color.clear();
        Some(format!("config.toml: {problem} Using the theme's colors."))
    }

    fn drop_unusable_edge(&mut self) -> Option<String> {
        use crate::dock::logic::Edge;
        Edge::try_parse(&self.dock_edge).is_none().then(|| {
            let value = std::mem::replace(&mut self.dock_edge, Edge::Bottom.name().to_owned());
            format!("config.toml: dock_edge \"{value}\" must be bottom, left or right. Using bottom.")
        })
    }

    /// Reads a config, taking each missing key from `config-0.3.toml` or the
    /// default config, and brings its numbers into range. The error names
    /// the line or the key at fault.
    pub(crate) fn parse(text: &str) -> Result<Config, String> {
        let user: toml::Table = toml::from_str(text).map_err(|error| match error.span() {
            Some(span) => {
                let line = text[..span.start.min(text.len())].matches('\n').count() + 1;
                format!("line {line}: {}", error.message())
            }
            None => error.message().to_owned(),
        })?;
        let mut table = fallbacks().clone();
        table.extend(user);
        let names = table
            .get("dock_order")
            .and_then(toml::Value::as_array)
            .map(|values| values.iter().filter_map(toml::Value::as_str).collect::<Vec<_>>())
            .unwrap_or_default();
        let order = crate::dock::logic::section_order(names);
        table.insert(
            "dock_order".into(),
            toml::Value::Array(
                order
                    .iter()
                    .map(|section| toml::Value::String(section.name().into()))
                    .collect(),
            ),
        );
        let mut config: Config = table.try_into().map_err(|error: toml::de::Error| {
            let message = error.message();
            match faulty_key(text) {
                Some(key) => format!("{key}: {message}"),
                None => message.to_owned(),
            }
        })?;
        config.max_results = config.max_results.clamp(1, 20);
        config.dock_icon_size = config.dock_icon_size.clamp(24, 40);
        config.dock_margin = config.dock_margin.min(24);
        config.transparency = config.transparency.min(100);
        let placement = crate::dock::logic::StatusPlacement::new(&config.dock_status_group, &config.dock_status_icons);
        config.dock_status_group = placement.names(true);
        config.dock_status_icons = placement.names(false);
        Ok(config)
    }

    /// Reads a config for Settings to edit: as the launcher reads it, except
    /// that a color it cannot use is an error. The launcher falls back to the
    /// theme and says so; Settings shows the error until the file is fixed.
    pub fn parse_strict(text: &str) -> Result<Config, String> {
        let mut config = Self::parse(text)?;
        let colors = [
            ("dock_color", &config.dock_color),
            ("highlight_color", &config.highlight_color),
        ];
        if let Some(problem) = colors.into_iter().find_map(|(key, color)| unusable_color(key, color)) {
            return Err(problem);
        }
        config.drop_unusable_edge();
        Ok(config)
    }

    /// Moves a config still on an old default to the new one: the window
    /// list from "multiple" to previews, and transparency from 60 to 70. Each
    /// runs once per install, so choosing the old value again sticks.
    pub fn adopt_defaults() -> Result<(), String> {
        let (path, data) = (Self::path(), util::data_dir());
        Self::adopt_previews_at(&path, &data.join(PREVIEWS_MARKER))?;
        Self::adopt_transparency_at(&path, &data.join(TRANSPARENCY_MARKER))
    }

    fn adopt_previews_at(path: &std::path::Path, marker: &std::path::Path) -> Result<(), String> {
        Self::adopt_at(
            path,
            marker,
            "window_list",
            |v| v.as_str() == Some("multiple"),
            "thumbnails".into(),
        )
    }

    fn adopt_transparency_at(path: &std::path::Path, marker: &std::path::Path) -> Result<(), String> {
        Self::adopt_at(path, marker, "transparency", |v| v.as_integer() == Some(60), 70.into())
    }

    /// Replaces `key` when `is_old` holds, keeping comments, then leaves
    /// `marker` so it never runs again.
    fn adopt_at(
        path: &std::path::Path,
        marker: &std::path::Path,
        key: &str,
        is_old: impl Fn(&toml_edit::Item) -> bool,
        new: toml_edit::Value,
    ) -> Result<(), String> {
        if marker.exists() {
            return Ok(());
        }
        match std::fs::read_to_string(path) {
            Ok(text) => {
                let mut doc: toml_edit::DocumentMut =
                    text.parse().map_err(|error: toml_edit::TomlError| error.to_string())?;
                if doc.get(key).is_some_and(&is_old) {
                    write::replace(doc.as_table_mut(), key, new);
                    write::save(path, &doc)?;
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(format!("Cannot read config.toml: {error}")),
        }
        std::fs::write(marker, "").map_err(|error| error.to_string())
    }

    /// Rereads the user's file and edits only the row order, preserving comments.
    pub fn save_order(names: &[&str]) -> Result<(), String> {
        Self::write_order(&Self::path(), names)
    }

    fn write_order(path: &std::path::Path, names: &[&str]) -> Result<(), String> {
        let text = match std::fs::read_to_string(path) {
            Ok(text) => text,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => DEFAULT_CONFIG.into(),
            Err(error) => return Err(format!("Cannot read config.toml: {error}")),
        };
        Self::parse(&text)?;
        let mut doc: toml_edit::DocumentMut = text.parse().map_err(|error: toml_edit::TomlError| error.to_string())?;
        let order = crate::dock::logic::section_order(names.iter().copied());
        let array: toml_edit::Array = order.iter().map(|section| section.name()).collect();
        write::replace(doc.as_table_mut(), "dock_order", array.into());
        write::save(path, &doc)
    }
}

/// The default config under the values for keys missing from an old one.
/// Parsed once: every load starts from the same two files.
fn fallbacks() -> &'static toml::Table {
    static FALLBACKS: std::sync::OnceLock<toml::Table> = std::sync::OnceLock::new();
    FALLBACKS.get_or_init(|| {
        let mut table: toml::Table = toml::from_str(DEFAULT_CONFIG).expect("valid default config");
        table.extend(toml::from_str::<toml::Table>(MISSING_KEYS).expect("valid missing keys"));
        table
    })
}

/// The first of the user's keys whose value the config cannot take, found by
/// trying each one alone. Only runs once a config has failed to load.
fn faulty_key(text: &str) -> Option<String> {
    let user: toml::Table = toml::from_str(text).ok()?;
    user.into_iter()
        .find(|(key, value)| {
            let mut table = fallbacks().clone();
            table.insert(key.clone(), value.clone());
            table.try_into::<Config>().is_err()
        })
        .map(|(key, _)| key)
}

/// Whether `value` is empty, for the theme's color, or `#RRGGBB` / `#RRGGBBAA`.
pub fn is_color(value: &str) -> bool {
    value.trim().is_empty() || crate::theme::Tint::parse(value).is_some()
}

/// What is wrong with the color under `key`, if anything.
fn unusable_color(key: &str, value: &str) -> Option<String> {
    (!is_color(value)).then(|| format!("{key} \"{value}\" must look like #1E3A8A or #1E3A8AC0."))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_invalid_config_is_reported_once_and_not_retried() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(&path, "hotkey = [").unwrap();
        let error = Config::read_at(&path).unwrap_err();
        assert!(!error.retry);
        assert!(error.message.starts_with("config.toml: "));
    }

    #[test]
    fn update_flag_survives_an_unusable_dock_color() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        for enabled in [false, true] {
            std::fs::write(
                &path,
                format!("dock_color = 'invalid'\ncheck_for_updates = {enabled}\n"),
            )
            .unwrap();
            let (config, warning) = Config::read_at(&path).unwrap();
            assert_eq!(config.check_for_updates, enabled);
            assert!(warning.is_some());
        }
    }

    #[test]
    fn clearing_the_search_is_opt_in() {
        assert!(!Config::parse("").unwrap().clear_search);
        assert!(Config::parse("clear_search = true").unwrap().clear_search);
    }

    #[test]
    fn fullscreen_reveal_is_opt_in() {
        assert!(!Config::parse("").unwrap().dock_over_fullscreen);
        assert!(
            Config::parse("dock_over_fullscreen = true")
                .unwrap()
                .dock_over_fullscreen
        );
    }

    #[test]
    fn dock_lock_shortcut_is_opt_in() {
        assert_eq!(Config::parse("").unwrap().dock_hotkey, "");
        assert_eq!(
            Config::parse("dock_hotkey = \"Alt+Shift+D\"").unwrap().dock_hotkey,
            "Alt+Shift+D"
        );
    }

    #[test]
    fn window_dodging_is_opt_in_and_keeps_autohide_compatible() {
        assert!(!Config::parse("").unwrap().dock_dodge_windows);
        let config = Config::parse("dock_autohide = false\ndock_dodge_windows = true").unwrap();
        assert!(!config.dock_autohide);
        assert!(config.dock_dodge_windows);
    }

    #[test]
    fn order_defaults_normalizes_and_preserves_other_config_edits() {
        let default = [
            "launcher",
            "apps",
            "tray",
            "status",
            "sound",
            "battery",
            "wifi",
            "bluetooth",
            "clock",
        ];
        assert_eq!(Config::parse("").unwrap().dock_order, default);
        assert_eq!(
            Config::parse("dock_order = ['clock', 'unknown', 'clock', 'apps']")
                .unwrap()
                .dock_order,
            [
                "launcher",
                "clock",
                "apps",
                "tray",
                "status",
                "sound",
                "battery",
                "wifi",
                "bluetooth"
            ]
        );
        assert_eq!(Config::parse("dock_order = 3").unwrap().dock_order, default);
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let text = "# My config\nhotkey = 'Ctrl+Space' # Keep me\ndock_order = ['clock', 'apps'] # My row\n[extra]\nvalue = 42\n";
        std::fs::write(&path, text).unwrap();
        Config::write_order(&path, &["status", "clock"]).unwrap();
        let saved = std::fs::read_to_string(&path).unwrap();
        assert!(saved.contains("hotkey = 'Ctrl+Space' # Keep me"));
        assert!(saved.contains("# My row"));
        assert!(saved.contains("[extra]\nvalue = 42"));
        assert_eq!(
            Config::parse(&saved).unwrap().dock_order,
            [
                "launcher",
                "apps",
                "tray",
                "status",
                "sound",
                "battery",
                "wifi",
                "bluetooth",
                "clock"
            ]
        );
        std::fs::write(&path, "hotkey = [").unwrap();
        assert!(Config::write_order(&path, &["apps"]).is_err());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "hotkey = [");
    }

    #[test]
    fn configs_with_removed_settings_still_load() {
        let config = Config::parse("dock = true\ndock_apps = ['old.app']").unwrap();
        assert!(config.dock);
        assert_eq!(config.window_list, super::WindowListMode::Thumbnails);
    }

    #[test]
    fn window_list_modes_deserialize_and_older_config_defaults_to_previews() {
        for (value, expected) in [
            ("multiple", super::WindowListMode::Multiple),
            ("always", super::WindowListMode::Always),
            ("thumbnails", super::WindowListMode::Thumbnails),
            ("off", super::WindowListMode::Off),
        ] {
            let config = Config::parse(&format!("window_list = '{value}'")).unwrap();
            assert_eq!(config.window_list, expected);
        }
    }

    #[test]
    fn the_old_default_transparency_moves_to_70_once() {
        let dir = tempfile::tempdir().unwrap();
        let (path, marker) = (dir.path().join("config.toml"), dir.path().join("marker"));
        std::fs::write(
            &path,
            "# mine
transparency = 60 # glass
",
        )
        .unwrap();
        Config::adopt_transparency_at(&path, &marker).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("# mine") && text.contains("transparency = 70"), "{text}");
        assert_eq!(Config::parse(&text).unwrap().transparency, 70);
        // Choosing 60 again afterwards sticks, and other values are left alone.
        std::fs::write(
            &path,
            "transparency = 60
",
        )
        .unwrap();
        Config::adopt_transparency_at(&path, &marker).unwrap();
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "transparency = 60
"
        );
        let other = dir.path().join("other.toml");
        std::fs::write(
            &other,
            "transparency = 40
",
        )
        .unwrap();
        Config::adopt_transparency_at(&other, &dir.path().join("marker2")).unwrap();
        assert_eq!(
            std::fs::read_to_string(&other).unwrap(),
            "transparency = 40
"
        );
        assert_eq!(Config::parse("").unwrap().transparency, 70);
    }

    #[test]
    fn the_old_default_window_list_moves_to_previews_once() {
        let dir = tempfile::tempdir().unwrap();
        let (path, marker) = (dir.path().join("config.toml"), dir.path().join("marker"));
        std::fs::write(
            &path,
            "# mine
window_list = \"multiple\" # titles
",
        )
        .unwrap();
        Config::adopt_previews_at(&path, &marker).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("# mine") && text.contains("window_list = \"thumbnails\""));
        // Choosing titles again afterwards sticks.
        std::fs::write(
            &path,
            "window_list = \"multiple\"
",
        )
        .unwrap();
        Config::adopt_previews_at(&path, &marker).unwrap();
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "window_list = \"multiple\"
"
        );
        // Other choices are left alone.
        let other = dir.path().join("other.toml");
        std::fs::write(
            &other,
            "window_list = \"off\"
",
        )
        .unwrap();
        Config::adopt_previews_at(&other, &dir.path().join("marker2")).unwrap();
        assert_eq!(
            std::fs::read_to_string(&other).unwrap(),
            "window_list = \"off\"
"
        );
    }

    #[test]
    fn missing_keys_keep_a_config_from_before_the_dock() {
        // A Wisp 0.3 config has none of the dock's keys and keeps the taskbar.
        let config = Config::parse("hotkey = \"Ctrl+Space\"").unwrap();
        assert_eq!((config.hotkey.as_str(), config.max_results), ("Ctrl+Space", 8));
        assert!(!config.dock && !config.hide_taskbar);
        assert!(!config.win_key);
        assert_eq!(config.position, Position::Center);
        // A new config has them all.
        let default = Config::default();
        assert!(default.dock && default.hide_taskbar);
        assert_eq!(default.dock_icon_size, 32);
        assert_eq!(default.dock_tint(), None);
        assert_eq!(config.dock_color, "");
        assert_eq!(default.position, Position::Bottom);
        assert!(Config::parse("dock = \"yes\"").is_err());
    }

    #[test]
    fn win_key_is_opt_in_and_requires_a_boolean() {
        assert!(!Config::default().win_key);
        assert!(Config::parse("win_key = true").unwrap().win_key);
        assert!(Config::parse("win_key = 'true'").is_err());
    }

    #[test]
    fn win_number_keys_are_on_unless_turned_off() {
        assert!(Config::default().win_number_keys);
        // Configs written before the setting existed get it on too.
        assert!(Config::parse("hotkey = \"Alt+Space\"").unwrap().win_number_keys);
        assert!(!Config::parse("win_number_keys = false").unwrap().win_number_keys);
    }

    #[test]
    fn an_unknown_dock_edge_warns_and_preserves_other_settings() {
        let mut config = Config::parse("dock_edge = 'top'\nmax_results = 5").unwrap();
        assert!(config.drop_unusable_edge().unwrap().contains("top"));
        assert_eq!(config.dock_edge, "bottom");
        assert_eq!(config.max_results, 5);
    }

    #[test]
    fn bangs_from_the_config_load_in_kagis_format() {
        assert!(Config::parse("").unwrap().bangs.is_empty());
        let config = Config::parse(
            "max_results = 5\n\n[[bangs]]\nt = \"rs\"\nts = [\"rust\"]\ns = \"Docs.rs\"\nd = \"docs.rs\"\nu = \"https://docs.rs/releases/search?query={{{s}}}\"\nfmt = [\"url_encode_placeholder\"]\n\n[[bangs]]\nt = \"x\"\n",
        )
        .unwrap();
        assert_eq!(config.max_results, 5);
        assert_eq!(config.bangs.len(), 2);
        assert_eq!(config.bangs[0].ts, ["rust"]);
        assert_eq!(config.bangs[1].u, "");
        assert!(Config::parse("bangs = 3").is_err());
    }

    #[test]
    fn an_unusable_dock_color_falls_back_to_the_theme() {
        for bad in ["#12345", "blue"] {
            let mut config = Config::parse(&format!("dock_color = '{bad}'\nmax_results = 5")).unwrap();
            assert!(config.drop_unusable_color().unwrap().contains(bad));
            // The rest of the config still applies.
            assert_eq!((config.dock_tint(), config.max_results), (None, 5));
        }
        let mut config = Config::parse("dock_color = '#1E3A8AC0'").unwrap();
        assert_eq!(config.drop_unusable_color(), None);
        assert!(config.dock_tint().is_some());
    }
}
