//! Read the latest config before each edit, then replace it atomically.

use std::{path::PathBuf, sync::Mutex};

static EDIT: Mutex<()> = Mutex::new(());

use toml_edit::{DocumentMut, Item, Table, Value};

use crate::config::{Config, DEFAULT_CONFIG};
use crate::config_write as write;

fn choice(value: &str, choices: &[&str], key: &str) -> Result<(), String> {
    if choices.contains(&value) {
        Ok(())
    } else {
        Err(format!("{key} must be {}.", choices.join(", ")))
    }
}

/// Accepts an empty color (the theme's) or `#RRGGBB` / `#RRGGBBAA`, as the launcher reads it.
pub fn validate_color(value: &str) -> Result<(), String> {
    if crate::config::is_color(value) {
        Ok(())
    } else {
        Err("Use a color like #1E3A8A, or #1E3A8AC0 to set its opacity.".into())
    }
}

pub fn validate_url(value: &str) -> Result<(), String> {
    if value.contains("{query}") {
        Ok(())
    } else {
        Err("Add {query} where the search text should go.".into())
    }
}

pub struct Store {
    pub path: PathBuf,
}

impl Store {
    pub fn new(path: PathBuf) -> Self {
        Self { path }
    }

    /// The file's text, or the default config's before the file exists.
    fn text(&self) -> Result<String, String> {
        match std::fs::read_to_string(&self.path) {
            Ok(text) => Ok(text),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(DEFAULT_CONFIG.to_owned()),
            Err(error) => Err(format!("Cannot read config.toml: {error}")),
        }
    }

    pub fn load(&self) -> Result<Config, String> {
        parse(&self.text()?)
    }

    /// Create the default file only when no config exists.
    #[cfg(test)]
    pub fn ensure_exists(&self) -> Result<(), String> {
        if self.path.exists() {
            return Ok(());
        }
        let parent = self.path.parent().ok_or("The config path has no folder.")?;
        std::fs::create_dir_all(parent).map_err(|error| error.to_string())?;
        let mut file = tempfile::NamedTempFile::new_in(parent).map_err(|error| error.to_string())?;
        std::io::Write::write_all(&mut file, DEFAULT_CONFIG.as_bytes())
            .and_then(|()| file.as_file().sync_all())
            .map_err(|error| error.to_string())?;
        match file.persist_noclobber(&self.path) {
            Ok(_) => Ok(()),
            Err(error) if error.error.kind() == std::io::ErrorKind::AlreadyExists => Ok(()),
            Err(error) => Err(format!("Cannot create config.toml: {}", error.error)),
        }
    }

    pub fn set(&self, key: &str, value: Value) -> Result<Config, String> {
        validate_edit(key, &value)?;
        let _edit = EDIT.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let text = self.text()?;
        // Refuse to replace a config the launcher cannot read.
        let current = parse(&text)?;
        if let Some(clash) = value.as_str().and_then(|text| shortcut_clash(key, text, &current)) {
            return Err(clash);
        }
        if key == "win_number_keys"
            && value.as_bool() == Some(true)
            && crate::hotkey::dock_clash(&current.dock_hotkey, &current.hotkey, true).is_some()
        {
            return Err(format!(
                "The dock lock shortcut {} would open a dock app. Change it first.",
                current.dock_hotkey.trim()
            ));
        }
        let mut doc: DocumentMut = text
            .parse()
            .map_err(|error| format!("Cannot parse config.toml: {error}"))?;
        // A status shows in the group or as its own icon, never both.
        let other = match key {
            "dock_status_group" => Some(("dock_status_icons", current.dock_status_icons)),
            "dock_status_icons" => Some(("dock_status_group", current.dock_status_group)),
            _ => None,
        };
        if let Some((other_key, other)) = other {
            let next = value.as_array().expect("validated list");
            let remaining: toml_edit::Array = other
                .iter()
                .filter(|name| !next.iter().any(|v| v.as_str() == Some(name.as_str())))
                .map(String::as_str)
                .collect();
            write::replace(doc.as_table_mut(), other_key, remaining.into());
        }
        write::replace(doc.as_table_mut(), key, value);
        self.save_document(&doc)
    }

    /// Shows the dock in place of the Windows taskbar, or only the launcher.
    pub fn set_layout(&self, dock: bool) -> Result<Config, String> {
        let _edit = EDIT.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let text = self.text()?;
        parse(&text)?;
        let mut doc: DocumentMut = text
            .parse()
            .map_err(|error| format!("Cannot parse config.toml: {error}"))?;
        write::replace(doc.as_table_mut(), "dock", dock.into());
        write::replace(doc.as_table_mut(), "hide_taskbar", dock.into());
        self.save_document(&doc)
    }

    pub fn set_plugin(&self, id: &str, enabled: bool) -> Result<Config, String> {
        self.edit_plugin(id, Some(enabled), false).map(|(config, _)| config)
    }

    pub fn disable_plugin_if_enabled(&self, id: &str) -> Result<bool, String> {
        self.edit_plugin(id, Some(false), true).map(|(_, changed)| changed)
    }

    pub fn remove_plugin(&self, id: &str) -> Result<(), String> {
        self.edit_plugin(id, None, false).map(|_| ())
    }

    pub(crate) fn set_plugin_setting(
        &self,
        id: crate::plugins::Id,
        setting: &crate::plugins::settings::Setting,
        value: crate::plugins::settings::Value,
    ) -> Result<Config, String> {
        if !setting.accepts(&value) {
            return Err(format!("Enter a valid value for {}.", setting.label));
        }
        self.edit_plugin_settings(
            id,
            &[setting.key.as_str()],
            (value != setting.default).then_some(&value),
        )
    }

    pub(crate) fn reset_plugin_settings(
        &self,
        id: crate::plugins::Id,
        settings: &[crate::plugins::settings::Setting],
    ) -> Result<Config, String> {
        let keys: Vec<_> = settings.iter().map(|setting| setting.key.as_str()).collect();
        self.edit_plugin_settings(id, &keys, None)
    }

    fn edit_plugin_settings(
        &self,
        id: crate::plugins::Id,
        keys: &[&str],
        value: Option<&crate::plugins::settings::Value>,
    ) -> Result<Config, String> {
        self.edit_plugin_values(
            crate::plugins::settings::SECTION,
            id,
            keys,
            value.map(|value| value.into()),
        )
    }

    pub(crate) fn set_plugin_shortcut(
        &self,
        id: crate::plugins::Id,
        shortcut: &str,
        spec: &str,
    ) -> Result<Config, String> {
        if !wisp_plugin_api::valid_setting_key(shortcut)
            || spec.len() > crate::plugins::shortcuts::MAX_SPEC
            || (!spec.is_empty() && crate::hotkey::parse(spec).is_err())
        {
            return Err("Not a valid shortcut.".into());
        }
        self.edit_plugin_values(
            crate::plugins::shortcuts::SECTION,
            id,
            &[shortcut],
            (!spec.is_empty()).then(|| spec.into()),
        )
    }

    pub(crate) fn reset_plugin_shortcuts(
        &self,
        id: crate::plugins::Id,
        shortcuts: &[crate::plugins::shortcuts::Shortcut],
    ) -> Result<Config, String> {
        let keys: Vec<_> = shortcuts.iter().map(|shortcut| shortcut.id.as_str()).collect();
        self.edit_plugin_values(crate::plugins::shortcuts::SECTION, id, &keys, None)
    }

    fn edit_plugin_values(
        &self,
        section: &str,
        id: crate::plugins::Id,
        keys: &[&str],
        value: Option<toml_edit::Value>,
    ) -> Result<Config, String> {
        let _edit = EDIT.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let text = self.text()?;
        let config = parse(&text)?;
        let mut doc: DocumentMut = text
            .parse()
            .map_err(|error| format!("Cannot parse config.toml: {error}"))?;

        if let Some(value) = value {
            let section = edit_table(doc.as_table_mut(), section);
            let plugin = edit_table(section, id.as_str());
            write::replace(plugin, keys[0], value);
        } else if let Some(plugin) = doc
            .get_mut(section)
            .and_then(Item::as_table_like_mut)
            .and_then(|section| section.get_mut(id.as_str()))
            .and_then(Item::as_table_like_mut)
        {
            let mut changed = false;
            for key in keys {
                changed |= plugin.remove(key).is_some();
            }
            if !changed {
                return Ok(config);
            }
        } else {
            return Ok(config);
        }
        self.save_document(&doc)
    }

    fn edit_plugin(&self, id: &str, value: Option<bool>, only_enabled: bool) -> Result<(Config, bool), String> {
        let _edit = EDIT.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let text = self.text()?;
        let config = parse(&text)?;
        let current = config.plugins.get(id).copied();
        if value.is_some() && (current == value || (only_enabled && current != Some(true))) {
            return Ok((config, false));
        }
        let mut doc: DocumentMut = text
            .parse()
            .map_err(|error| format!("Cannot parse config.toml: {error}"))?;
        if let Some(enabled) = value {
            let plugins = edit_table(doc.as_table_mut(), "plugins");
            write::replace(plugins, id, enabled.into());
        } else {
            let mut changed = false;
            for key in [
                "plugins",
                crate::plugins::settings::SECTION,
                crate::plugins::shortcuts::SECTION,
            ] {
                if let Some(table) = doc.get_mut(key).and_then(Item::as_table_like_mut) {
                    changed |= table.remove(id).is_some();
                }
            }
            if !changed {
                return Ok((config, false));
            }
        }
        self.save_document(&doc).map(|config| (config, true))
    }

    fn save_document(&self, doc: &DocumentMut) -> Result<Config, String> {
        let config = parse(&doc.to_string())?;
        write::save(&self.path, doc)?;
        Ok(config)
    }
}

fn edit_table<'a>(table: &'a mut dyn toml_edit::TableLike, key: &str) -> &'a mut dyn toml_edit::TableLike {
    if !table.get(key).is_some_and(Item::is_table_like) {
        let mut child = Table::new();
        child.set_implicit(key == crate::plugins::settings::SECTION);
        table.insert(key, Item::Table(child));
    }
    table
        .get_mut(key)
        .and_then(Item::as_table_like_mut)
        .expect("created a table")
}

/// Whether a new launcher or dock lock shortcut `text` for `key` would clash
/// with the other one in `config`.
pub fn shortcut_clash(key: &str, text: &str, config: &Config) -> Option<String> {
    match key {
        "dock_hotkey" => crate::hotkey::dock_clash(text, &config.hotkey, config.win_number_keys),
        "hotkey" => crate::hotkey::dock_clash(&config.dock_hotkey, text, false)
            .map(|_| format!("{} is already the dock lock shortcut. Choose another.", text.trim())),
        _ => None,
    }
}

fn parse(text: &str) -> Result<Config, String> {
    Config::parse_strict(text).map_err(|error| format!("config.toml: {error}"))
}

fn validate_edit(key: &str, value: &Value) -> Result<(), String> {
    match key {
        "dock_status_group" | "dock_status_icons" => {
            let values = value.as_array().ok_or("Choose a list of status names.")?;
            let mut seen = Vec::new();
            for value in values {
                let name = value.as_str().ok_or("Status names must be text.")?;
                choice(name, &["sound", "battery", "wifi", "bluetooth"], key)?;
                if seen.contains(&name) {
                    return Err("Each status name must appear only once.".into());
                }
                seen.push(name);
            }
        }
        "hotkey" => {
            crate::hotkey::parse(value.as_str().ok_or("Shortcut must be text.")?)?;
        }
        "dock_hotkey" => {
            let spec = value.as_str().ok_or("Shortcut must be text.")?;
            if !spec.trim().is_empty() {
                crate::hotkey::parse(spec)?;
            }
        }
        "win_key" | "win_number_keys" if !value.is_bool() => return Err(format!("{key} must be true or false.")),
        "win_key" | "win_number_keys" => {}
        "search_url" => validate_url(value.as_str().ok_or("Search URL must be text.")?)?,
        "max_results" if !value.as_integer().is_some_and(|value| (1..=20).contains(&value)) => {
            return Err("Choose between 1 and 20 results.".into());
        }
        "position" if !matches!(value.as_str(), Some("center" | "bottom")) => {
            return Err("position must be center or bottom.".into());
        }
        "dock_color" => validate_color(value.as_str().ok_or("Dock color must be text.")?)?,
        "highlight_color" => validate_color(value.as_str().ok_or("Highlight color must be text.")?)?,
        "dock_screen" if !value.is_str() => return Err("dock_screen must be text.".into()),
        "dock_edge" if value.as_str().and_then(crate::dock::logic::Edge::try_parse).is_none() => {
            return Err("dock_edge must be bottom, left or right.".into());
        }
        "dock_icon_size" if !value.as_integer().is_some_and(|size| (24..=40).contains(&size)) => {
            return Err("Choose an app icon size between 24 and 40 DIP.".into());
        }
        "transparency" if !value.as_integer().is_some_and(|t| (0..=100).contains(&t)) => {
            return Err("Choose a transparency between 0 and 100.".into());
        }
        "dock_margin" if !value.as_integer().is_some_and(|gap| (0..=24).contains(&gap)) => {
            return Err("Choose a gap between 0 and 24 DIP.".into());
        }
        "check_for_updates"
        | "theme"
        | "backdrop"
        | "max_results"
        | "show_recent"
        | "clear_search"
        | "file_search"
        | "file_search_exclude"
        | "file_search_everything"
        | "position"
        | "dock"
        | "dock_dodge_windows"
        | "dock_over_fullscreen"
        | "dock_autohide"
        | "dock_search_button"
        | "dock_margin"
        | "transparency"
        | "dock_icon_size"
        | "dock_screen"
        | "dock_edge"
        | "hide_taskbar" => {}
        "window_list" if !matches!(value.as_str(), Some("always" | "multiple" | "thumbnails" | "off")) => {
            return Err("window_list must be always, multiple, thumbnails or off.".into());
        }
        "window_list" => {}
        _ => return Err(format!("Unknown setting: {key}")),
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{Backdrop, Position, Theme, WindowListMode};

    /// A config as Wisp 0.3 wrote it, with a launcher position and a key
    /// that later versions dropped.
    const OLD_CONFIG: &str = "# Wisp config.
hotkey = \"Ctrl+Space\"
max_results = 6
theme = \"dark\"
backdrop = \"mica\"
position = \"top\"
show_recent = false
search_url = \"https://duckduckgo.com/?q={query}\"
file_search = true
file_search_exclude = [\"node_modules\"]
dock_apps = [\"old.app\"]
";

    #[test]
    fn an_old_config_loads_the_same_for_the_launcher_and_settings_and_survives_an_edit() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::new(dir.path().join("config.toml"));
        std::fs::write(&store.path, OLD_CONFIG).unwrap();
        let config = store.load().unwrap();
        // One model: Settings shows what the launcher runs on.
        assert_eq!(config, Config::parse(OLD_CONFIG).unwrap());
        assert_eq!(
            (
                config.hotkey.as_str(),
                config.max_results,
                config.theme,
                config.backdrop
            ),
            ("Ctrl+Space", 6, Theme::Dark, Backdrop::Mica)
        );
        // "top" was the centered launcher's name.
        assert_eq!(config.position, Position::Center);
        assert!(!config.show_recent && config.file_search);
        assert_eq!(config.file_search_exclude, ["node_modules"]);
        // Keys from later versions keep the taskbar and take today's defaults.
        assert!(!config.dock && !config.hide_taskbar && config.win_number_keys);
        assert_eq!(
            (config.dock_icon_size, config.transparency, config.window_list),
            (32, 70, WindowListMode::Thumbnails)
        );
        // An edit changes its own key and leaves the rest of the file as it was.
        let edited = store.set("max_results", 9.into()).unwrap();
        assert_eq!(
            edited,
            Config {
                max_results: 9,
                ..config
            }
        );
        assert_eq!(
            std::fs::read_to_string(&store.path).unwrap(),
            OLD_CONFIG.replace("max_results = 6", "max_results = 9")
        );
    }

    #[test]
    fn errors_name_the_line_or_key_at_fault() {
        assert!(parse("hotkey = 'Alt+Space'\ntheme = [").unwrap_err().contains("line 2"));
        for (text, key) in [
            ("theme = 'blue'", "theme: "),
            ("hotkey = 'Alt+Space'\nshow_recent = 'yes'", "show_recent: "),
            ("file_search_exclude = [42]", "file_search_exclude: "),
            ("dock_color = 'blue'", "dock_color \"blue\""),
            ("highlight_color = '#12'", "highlight_color \"#12\""),
        ] {
            let error = parse(text).unwrap_err();
            assert!(error.starts_with("config.toml: ") && error.contains(key), "{error}");
        }
    }

    #[test]
    fn window_dodging_round_trips_without_changing_autohide() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::new(dir.path().join("config.toml"));
        let config = store.load().unwrap();
        assert!(config.dock_dodge_windows);
        store.set("dock_dodge_windows", false.into()).unwrap();
        let updated = store.load().unwrap();
        assert!(!updated.dock_dodge_windows);
        assert_eq!(updated.dock_autohide, config.dock_autohide);
    }

    #[test]
    fn status_lists_validate_normalize_and_move_atomically() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::new(dir.path().join("config.toml"));
        std::fs::write(&store.path, "# keep me\ndock_status_group = ['wifi', 'sound', 'sound', 'bad']\ndock_status_icons = ['wifi', 'battery']\n").unwrap();
        let config = store.load().unwrap();
        assert_eq!(config.dock_status_group, ["sound", "wifi"]);
        assert_eq!(config.dock_status_icons, ["battery"]);
        for invalid in [
            Value::from(3),
            Value::Array(["bad"].into_iter().collect()),
            Value::Array(["sound", "sound"].into_iter().collect()),
            Value::Array([Value::from(3)].into_iter().collect()),
        ] {
            assert!(store.set("dock_status_icons", invalid).is_err());
        }
        let config = store
            .set(
                "dock_status_icons",
                Value::Array(["sound", "battery"].into_iter().collect()),
            )
            .unwrap();
        assert_eq!(config.dock_status_group, ["wifi"]);
        assert_eq!(config.dock_status_icons, ["sound", "battery"]);
        let config = store
            .set(
                "dock_status_group",
                Value::Array(["sound", "battery", "wifi"].into_iter().collect()),
            )
            .unwrap();
        assert!(config.dock_status_icons.is_empty());
        assert_eq!(config.dock_status_group, ["sound", "battery", "wifi"]);
        assert!(std::fs::read_to_string(&store.path).unwrap().contains("# keep me"));
        let old = parse("").unwrap();
        assert_eq!(old.dock_status_group, ["sound", "battery", "wifi", "bluetooth"]);
        assert!(old.dock_status_icons.is_empty());
    }

    #[test]
    fn defaults_match_launcher() {
        let config = Config::default();
        assert_eq!(config.hotkey, "Alt+Space");
        assert_eq!(config.max_results, 8);
        assert_eq!(config.theme, Theme::System);
        assert_eq!(config.backdrop, Backdrop::Acrylic);
        assert!(config.show_recent && config.file_search);
        assert_eq!(config.file_search_exclude.len(), 14);
        assert_eq!(config.position, Position::Bottom);
        assert!(config.dock && config.dock_autohide && config.hide_taskbar);
        assert!(config.dock_search_button);
        assert_eq!(config.dock_icon_size, 32);
        // A config from Wisp 0.3 has no dock keys and keeps the taskbar, as in the launcher.
        let old = parse("hotkey = 'Alt+Space'").unwrap();
        assert!(!old.dock && !old.hide_taskbar);
        assert_eq!(old.position, Position::Center);
        assert_eq!(old.max_results, config.max_results);
        assert_eq!(config.window_list, WindowListMode::Thumbnails);
        assert_eq!(parse(DEFAULT_CONFIG).unwrap(), config);
    }

    #[test]
    fn preserves_comments_unknown_keys_and_latest_external_changes() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::new(dir.path().join("config.toml"));
        std::fs::write(
            &store.path,
            "# User note\nhotkey = 'Alt+Space' # Keep this\ncustom = 42\n",
        )
        .unwrap();
        store.set("hotkey", "Ctrl+F12".into()).unwrap();
        let saved = std::fs::read_to_string(&store.path).unwrap();
        assert!(saved.contains("# User note"));
        assert!(saved.contains("# Keep this"));
        assert!(saved.contains("custom = 42"));
        std::fs::write(&store.path, saved.replace("custom = 42", "custom = 99")).unwrap();
        store.set("show_recent", false.into()).unwrap();
        assert!(std::fs::read_to_string(&store.path).unwrap().contains("custom = 99"));
        assert!(!store.load().unwrap().show_recent);
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    #[test]
    fn plugin_settings_write_overrides_preserve_comments_and_remove_with_the_plugin() {
        use crate::plugins::{Id, installed, settings::Value};
        let dir = tempfile::tempdir().unwrap();
        let id = Id::parse("labelled-icons@wisp").unwrap();
        let path = dir.path().join("plugins").join(id.as_str());
        std::fs::create_dir_all(&path).unwrap();
        std::fs::write(
            path.join("plugin.toml"),
            include_str!("../tests/fixtures/plugins/labelled-icons@wisp/plugin.toml"),
        )
        .unwrap();
        let packages = installed(dir.path());
        let settings = &packages[id.as_str()].settings;
        let width = &settings[0];
        let store = Store::new(dir.path().join("config.toml"));
        let initial = r#"# Keep
[plugin-settings."labelled-icons@wisp"] # Width preferences
max-width = 150 # Keep the note
future-setting = true
[plugin-settings."other@wisp"]
enabled = true
"#;
        std::fs::write(&store.path, initial).unwrap();

        store.set_plugin_setting(id, width, Value::Number(170)).unwrap();
        let saved = std::fs::read_to_string(&store.path).unwrap();
        assert!(saved.contains("max-width = 170 # Keep the note"));
        assert!(saved.contains("# Width preferences"));
        assert!(store.set_plugin_setting(id, width, Value::Number(177)).is_err());
        assert_eq!(std::fs::read_to_string(&store.path).unwrap(), saved);
        store.set_plugin_setting(id, width, width.default.clone()).unwrap();
        let saved = std::fs::read_to_string(&store.path).unwrap();
        assert!(!saved.contains("max-width"));
        assert!(saved.contains("future-setting = true"));

        store.set_plugin_setting(id, width, Value::Number(170)).unwrap();
        store.reset_plugin_settings(id, settings).unwrap();
        assert!(!std::fs::read_to_string(&store.path).unwrap().contains("max-width"));
        store.remove_plugin(id.as_str()).unwrap();
        let saved = std::fs::read_to_string(&store.path).unwrap();
        assert!(!saved.contains(id.as_str()));
        assert!(saved.contains(r#"[plugin-settings."other@wisp"]"#));

        std::fs::write(
            &store.path,
            "# Empty
",
        )
        .unwrap();
        store.set_plugin_setting(id, width, width.default.clone()).unwrap();
        assert_eq!(
            std::fs::read_to_string(&store.path).unwrap(),
            "# Empty
"
        );
        store.set_plugin_setting(id, width, Value::Number(166)).unwrap();
        assert!(
            std::fs::read_to_string(&store.path)
                .unwrap()
                .contains(r#"[plugin-settings."labelled-icons@wisp"]"#)
        );

        std::fs::write(
            &store.path,
            "plugin-settings = { 'labelled-icons@wisp' = { max-width = 150 } } # Inline
",
        )
        .unwrap();
        store.set_plugin_setting(id, width, Value::Number(168)).unwrap();
        let saved = std::fs::read_to_string(&store.path).unwrap();
        assert!(saved.contains("max-width = 168") && saved.contains("# Inline"));
    }

    #[test]
    fn plugin_shortcuts_write_reset_and_remove_with_the_plugin() {
        use crate::plugins::{Id, shortcuts::Shortcut};
        let dir = tempfile::tempdir().unwrap();
        let id = Id::parse("timer@wisp").unwrap();
        let store = Store::new(dir.path().join("config.toml"));
        std::fs::write(
            &store.path,
            "# Keep\n[plugin-shortcuts.\"timer@wisp\"] # Keys\nstart-stop = \"Alt+T\" # Note\nother = \"Alt+O\"\n",
        )
        .unwrap();
        store.set_plugin_shortcut(id, "start-stop", "Win+Alt+T").unwrap();
        let saved = std::fs::read_to_string(&store.path).unwrap();
        assert!(saved.contains("Win+Alt+T") && saved.contains("# Note") && saved.contains("# Keep"));
        assert!(store.set_plugin_shortcut(id, "start-stop", "Alt+Nope").is_err());
        assert_eq!(std::fs::read_to_string(&store.path).unwrap(), saved);
        let shortcuts = [Shortcut {
            id: "start-stop".into(),
            name: "Start or stop".into(),
            default: None,
        }];
        store.reset_plugin_shortcuts(id, &shortcuts).unwrap();
        let saved = std::fs::read_to_string(&store.path).unwrap();
        assert!(!saved.contains("start-stop") && saved.contains("other = \"Alt+O\""));
        store.set_plugin_shortcut(id, "start-stop", "Win+Alt+T").unwrap();
        store.remove_plugin(id.as_str()).unwrap();
        assert!(!std::fs::read_to_string(&store.path).unwrap().contains(id.as_str()));
    }

    #[test]
    fn plugin_toggle_keeps_comments_and_other_plugins() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::new(dir.path().join("config.toml"));
        std::fs::write(
            &store.path,
            "# Keep this\n[plugins] # Plugin settings\n'media@wisp' = false # Media controls\n'other@wisp' = true\n",
        )
        .unwrap();
        assert!(store.set_plugin("media@wisp", true).unwrap().plugins["media@wisp"]);
        assert!(!store.set_plugin("media@wisp", false).unwrap().plugins["media@wisp"]);
        assert!(store.set_plugin("tray-list@wisp", true).unwrap().plugins["other@wisp"]);
        let saved = std::fs::read_to_string(&store.path).unwrap();
        assert!(saved.contains("# Keep this\n[plugins] # Plugin settings"));
        assert!(saved.contains("'media@wisp' = false # Media controls"));
        assert!(saved.contains("\"tray-list@wisp\" = true"));

        std::fs::write(&store.path, "plugins = { 'other@wisp' = true } # Keep inline\n").unwrap();
        let config = store.set_plugin("media@wisp", true).unwrap();
        assert!(config.plugins["media@wisp"] && config.plugins["other@wisp"]);
        assert!(std::fs::read_to_string(&store.path).unwrap().contains("# Keep inline"));

        std::fs::write(&store.path, "# No table yet\n").unwrap();
        assert!(store.set_plugin("media@wisp", true).unwrap().plugins["media@wisp"]);
        assert!(std::fs::read_to_string(&store.path).unwrap().contains("[plugins]"));
    }

    #[test]
    fn never_overwrites_broken_or_unreadable_config() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::new(dir.path().join("config.toml"));
        for text in [
            "theme = [",
            "show_recent = 'yes'",
            "theme = 'blue'",
            "file_search_exclude = [42]",
        ] {
            std::fs::write(&store.path, text).unwrap();
            assert!(store.load().is_err());
            assert!(store.set("hotkey", "Ctrl+Space".into()).is_err());
            assert_eq!(std::fs::read_to_string(&store.path).unwrap(), text);
        }
        std::fs::write(&store.path, [0xff, 0xfe]).unwrap();
        assert!(store.set("hotkey", "Ctrl+Space".into()).is_err());
        assert_eq!(std::fs::read(&store.path).unwrap(), [0xff, 0xfe]);
    }

    #[test]
    fn keeps_comments_inside_folder_arrays() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::new(dir.path().join("config.toml"));
        std::fs::write(
            &store.path,
            "file_search_exclude = [\n  # Keep generated files out\n  'target',\n  # Keep this note too\n]\n",
        )
        .unwrap();
        let array: toml_edit::Array = ["target", "build"].into_iter().collect();
        store.set("file_search_exclude", Value::Array(array)).unwrap();
        let saved = std::fs::read_to_string(&store.path).unwrap();
        assert!(saved.contains("# Keep generated files out"));
        assert!(saved.contains("'target'"));
        assert!(saved.contains("# Keep this note too"));
        assert_eq!(store.load().unwrap().file_search_exclude, ["target", "build"]);
    }

    #[test]
    fn creates_defaults_without_replacing_an_existing_file() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::new(dir.path().join("nested/config.toml"));
        store.ensure_exists().unwrap();
        assert_eq!(std::fs::read_to_string(&store.path).unwrap(), DEFAULT_CONFIG);
        std::fs::write(&store.path, "# Keep my file").unwrap();
        store.ensure_exists().unwrap();
        assert_eq!(std::fs::read_to_string(&store.path).unwrap(), "# Keep my file");
    }

    #[test]
    fn validates_edits_before_writing() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::new(dir.path().join("config.toml"));
        for (key, value) in [
            ("hotkey", Value::from("Ctrl")),
            ("dock_hotkey", Value::from("Ctrl")),
            ("search_url", "https://example.com".into()),
            ("max_results", 0.into()),
            ("max_results", 21.into()),
            ("theme", "blue".into()),
            ("window_list", "sometimes".into()),
            ("dock_icon_size", 23.into()),
            ("dock_icon_size", 41.into()),
            ("dock_color", "blue".into()),
            ("dock_color", "#12345".into()),
            ("unknown", true.into()),
        ] {
            assert!(store.set(key, value).is_err(), "{key}");
        }
        assert!(!store.path.exists());
        assert_eq!(
            store.set("window_list", "thumbnails".into()).unwrap().window_list,
            WindowListMode::Thumbnails
        );
        assert!(validate_url("https://example.com/?q={query}").is_ok());
        assert!(validate_url("https://example.com/?q={QUERY}").is_err());
        assert_eq!(store.set("max_results", 20.into()).unwrap().max_results, 20);
        assert_eq!(store.set("dock_icon_size", 40.into()).unwrap().dock_icon_size, 40);
        assert_eq!(
            store.set("dock_color", "#1E3A8AC0".into()).unwrap().dock_color,
            "#1E3A8AC0"
        );
        assert_eq!(store.set("dock_color", "".into()).unwrap().dock_color, "");
    }

    #[test]
    fn matches_launcher_result_clamping_and_rejects_negative_numbers() {
        for (value, expected) in [(0, 1), (30, 20), (5, 5)] {
            assert_eq!(parse(&format!("max_results = {value}")).unwrap().max_results, expected);
        }
        // Sizes and counts are unsigned, so a negative one is an error.
        assert!(parse("max_results = -1").unwrap_err().contains("max_results"));
        assert!(parse("dock_icon_size = -1").unwrap_err().contains("dock_icon_size"));
    }

    #[test]
    fn clamps_app_icon_size_to_supported_range() {
        for (value, expected) in [(0, 24), (24, 24), (32, 32), (40, 40), (100, 40)] {
            assert_eq!(
                parse(&format!("dock_icon_size = {value}")).unwrap().dock_icon_size,
                expected
            );
        }
    }

    #[test]
    fn win_key_round_trips_without_changing_the_shortcut() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::new(dir.path().join("config.toml"));
        std::fs::write(&store.path, "# keep me\nhotkey = 'Ctrl+F12'\n").unwrap();
        assert!(!store.load().unwrap().win_key);
        let enabled = store.set("win_key", true.into()).unwrap();
        assert!(enabled.win_key);
        assert_eq!(enabled.hotkey, "Ctrl+F12");
        assert!(!store.set("win_key", false.into()).unwrap().win_key);
        assert!(store.set("win_key", "true".into()).is_err());
        assert!(std::fs::read_to_string(&store.path).unwrap().contains("# keep me"));
    }

    #[test]
    fn dock_margin_round_trips() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::new(dir.path().join("config.toml"));
        std::fs::write(&store.path, "# keep me\n").unwrap();
        let config = store.load().unwrap();
        assert_eq!(config.dock_margin, 9);
        assert_eq!(store.set("dock_margin", 0.into()).unwrap().dock_margin, 0);
        assert!(store.set("dock_margin", 25.into()).is_err());
        assert!(store.set("dock_margin", (-1).into()).is_err());
        assert!(std::fs::read_to_string(&store.path).unwrap().contains("# keep me"));
        assert_eq!(parse("dock_margin = 90").unwrap().dock_margin, 24);
    }

    #[test]
    fn dock_edge_round_trips_and_validates() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::new(dir.path().join("config.toml"));
        std::fs::write(&store.path, "# keep me\n").unwrap();
        assert_eq!(store.load().unwrap().dock_edge, "bottom");
        assert_eq!(store.set("dock_edge", "left".into()).unwrap().dock_edge, "left");
        assert_eq!(store.set("dock_edge", "right".into()).unwrap().dock_edge, "right");
        assert!(store.set("dock_edge", "top".into()).is_err());
        assert!(std::fs::read_to_string(&store.path).unwrap().contains("# keep me"));
        assert_eq!(parse("dock_edge = 'top'").unwrap().dock_edge, "bottom");
        assert_eq!(crate::dock::logic::Edge::try_parse("  ToP "), None);
        std::fs::write(&store.path, "dock_edge = 'top'\n").unwrap();
        assert_eq!(store.set("dock_edge", " LEFT ".into()).unwrap().dock_edge, " LEFT ");
    }

    #[test]
    fn dock_search_button_round_trips() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::new(dir.path().join("config.toml"));
        std::fs::write(
            &store.path,
            "# keep me
hotkey = 'Ctrl+F12'
",
        )
        .unwrap();
        assert!(store.load().unwrap().dock_search_button);
        assert!(
            !store
                .set("dock_search_button", false.into())
                .unwrap()
                .dock_search_button
        );
        assert!(store.set("dock_search_button", true.into()).unwrap().dock_search_button);
        assert!(std::fs::read_to_string(&store.path).unwrap().contains("# keep me"));
    }
}
