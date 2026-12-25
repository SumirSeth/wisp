//! Plugin keyboard shortcuts: declarations, saved keys, and which ones Wisp
//! can register.

use std::collections::BTreeMap;

use super::{Id, manifest};

pub(crate) const SECTION: &str = "plugin-shortcuts";
pub(crate) const MAX_SHORTCUTS: usize = 12;
pub(crate) const MAX_SPEC: usize = 64;

pub(crate) type Values = BTreeMap<String, String>;
pub(crate) type ConfigValues = BTreeMap<String, Values>;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Shortcut {
    pub id: String,
    pub name: String,
    pub default: Option<String>,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Declaration {
    id: String,
    name: String,
    default: Option<String>,
}

pub(super) fn validate(declarations: Vec<Declaration>) -> Result<Vec<Shortcut>, String> {
    if declarations.len() > MAX_SHORTCUTS {
        return Err(format!("a plugin may declare at most {MAX_SHORTCUTS} shortcuts"));
    }
    let mut shortcuts: Vec<Shortcut> = Vec::with_capacity(declarations.len());
    for declaration in declarations {
        let Declaration { id, name, default } = declaration;
        if !wisp_plugin_api::valid_setting_key(&id)
            || shortcuts.iter().any(|shortcut| shortcut.id == id)
            || name.trim().is_empty()
            || !manifest::valid_display_text(&name, 40)
        {
            return Err(format!("invalid plugin shortcut {id:?}"));
        }
        if let Some(default) = &default
            && (default.len() > MAX_SPEC
                || !manifest::valid_display_text(default, MAX_SPEC)
                || crate::hotkey::parse(default).is_err())
        {
            return Err(format!("invalid default for plugin shortcut {id:?}"));
        }
        shortcuts.push(Shortcut { id, name, default });
    }
    Ok(shortcuts)
}

pub(crate) fn read_config<'de, D: serde::Deserializer<'de>>(input: D) -> Result<ConfigValues, D::Error> {
    use serde::Deserialize;
    let mut plugins = ConfigValues::new();
    if let toml::Value::Table(table) = toml::Value::deserialize(input)? {
        for (id, entry) in table {
            if Id::parse(&id).is_none() {
                continue;
            }
            let toml::Value::Table(table) = entry else { continue };
            let values = table
                .into_iter()
                .filter_map(|(key, value)| {
                    if !wisp_plugin_api::valid_setting_key(&key) {
                        return None;
                    }
                    let spec = value.as_str()?;
                    (!spec.is_empty() && spec.len() <= MAX_SPEC && manifest::valid_display_text(spec, MAX_SPEC))
                        .then(|| (key, spec.to_owned()))
                })
                .collect();
            plugins.insert(id, values);
        }
    }
    Ok(plugins)
}

/// One declared shortcut with the key it would use and why it cannot.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Assigned {
    pub plugin: Id,
    pub enabled: bool,
    /// The shortcut's index in its manifest, as the protocol sends it.
    pub index: u8,
    pub id: String,
    pub name: String,
    pub spec: String,
    pub problem: Option<String>,
}

/// Resolves every declared shortcut. Enabled shortcuts that come first keep a
/// key; later ones and ones Wisp already uses report why they cannot.
pub(crate) fn assign<'a>(
    packages: impl IntoIterator<Item = (Id, &'a [Shortcut])>,
    enabled: &BTreeMap<String, bool>,
    saved: &ConfigValues,
    wisp: &[&str],
    win_number_keys: bool,
) -> Vec<Assigned> {
    let mut taken: Vec<(crate::hotkey::Hotkey, String)> = Vec::new();
    for spec in wisp {
        if let Ok(hotkey) = crate::hotkey::parse(spec) {
            taken.push((hotkey, "Wisp".into()));
        }
    }
    let mut assigned = Vec::new();
    for (plugin, shortcuts) in packages {
        let on = enabled.get(plugin.as_str()).copied().unwrap_or(false);
        for (index, shortcut) in shortcuts.iter().enumerate() {
            let spec = saved
                .get(plugin.as_str())
                .and_then(|values| values.get(&shortcut.id))
                .cloned()
                .or_else(|| shortcut.default.clone())
                .unwrap_or_default();
            let mut problem = None;
            if !spec.is_empty() {
                match crate::hotkey::parse(&spec) {
                    Ok(hotkey) => {
                        if win_number_keys && crate::hotkey::opens_dock_app(&hotkey) {
                            problem = Some("Win+number opens dock apps.".to_owned());
                        } else if let Some((_, owner)) = taken.iter().find(|(taken, _)| *taken == hotkey) {
                            problem = Some(format!("Already used by {owner}."));
                        } else if on {
                            taken.push((hotkey, plugin.as_str().to_owned()));
                        }
                    }
                    Err(_) => problem = Some("Not a valid shortcut.".to_owned()),
                }
            }
            assigned.push(Assigned {
                plugin,
                enabled: on,
                index: index as u8,
                id: shortcut.id.clone(),
                name: shortcut.name.clone(),
                spec,
                problem,
            });
        }
    }
    assigned
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id(text: &str) -> Id {
        Id::parse(text).unwrap()
    }

    const SHORTCUTS: &str = r#"
[[shortcut]]
id = "start-stop"
name = "Start or stop"

[[shortcut]]
id = "reset"
name = "Reset"
default = "Win+Alt+R"
"#;

    #[test]
    fn declares_bounded_shortcuts() {
        let text = format!(
            "id = 'timer@wisp'\napi = '0.1'\nextension = 'dock-section'\nexecutable = 'timer.exe'\n{SHORTCUTS}"
        );
        let package = manifest::parse(&text, id("timer@wisp")).unwrap();
        assert_eq!(
            package.shortcuts,
            [
                Shortcut {
                    id: "start-stop".into(),
                    name: "Start or stop".into(),
                    default: None
                },
                Shortcut {
                    id: "reset".into(),
                    name: "Reset".into(),
                    default: Some("Win+Alt+R".into())
                },
            ]
        );
        for (from, to) in [
            ("start-stop", "Start"),
            ("start-stop", ""),
            ("Start or stop", ""),
            ("Start or stop", "abcdefghijklmnopqrstuvwxyzabcdefghijklmno"),
            ("Win+Alt+R", "Win+Alt+Nope"),
            ("Win+Alt+R", "Alt"),
        ] {
            assert!(
                manifest::parse(&text.replace(from, to), id("timer@wisp")).is_err(),
                "{to}"
            );
        }
    }

    #[test]
    fn saved_keys_are_bounded_and_typed() {
        #[derive(serde::Deserialize)]
        struct Config {
            #[serde(default, rename = "plugin-shortcuts", deserialize_with = "read_config")]
            shortcuts: ConfigValues,
        }
        let parsed: Config = toml::from_str(
            r#"
[plugin-shortcuts]
"bad id" = { a = "Alt+A" }
[plugin-shortcuts."timer@wisp"]
start-stop = "Win+Alt+T"
"bad key" = "Alt+B"
empty = ""
huge = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
number = 4
"#,
        )
        .unwrap();
        assert_eq!(parsed.shortcuts.len(), 1);
        assert_eq!(
            parsed.shortcuts["timer@wisp"],
            Values::from([("start-stop".into(), "Win+Alt+T".into())])
        );
        assert!(toml::from_str::<Config>("plugin-shortcuts = 4").is_ok());
    }

    #[test]
    fn assigned_keys_skip_wisp_and_earlier_plugins() {
        let timer = id("timer@wisp");
        let media = id("media@wisp");
        let timer_shortcuts = [
            Shortcut {
                id: "start-stop".into(),
                name: "Start or stop".into(),
                default: Some("Win+Alt+T".into()),
            },
            Shortcut {
                id: "reset".into(),
                name: "Reset".into(),
                default: Some("Win+Alt+R".into()),
            },
        ];
        let media_shortcuts = [Shortcut {
            id: "play".into(),
            name: "Play".into(),
            default: Some("Win+Alt+T".into()),
        }];
        let saved = ConfigValues::from([(
            "timer@wisp".into(),
            Values::from([("start-stop".into(), "Alt+Space".into())]),
        )]);
        let enabled = BTreeMap::from([("timer@wisp".into(), true), ("media@wisp".into(), true)]);
        let assigned = assign(
            [(timer, &timer_shortcuts[..]), (media, &media_shortcuts[..])],
            &enabled,
            &saved,
            &["Alt+Space", "Win+3"],
            true,
        );
        assert_eq!(assigned[0].spec, "Alt+Space");
        assert_eq!(assigned[0].problem.as_deref(), Some("Already used by Wisp."));
        assert_eq!(assigned[1].spec, "Win+Alt+R");
        assert_eq!(assigned[1].problem, None);
        assert_eq!(assigned[2].spec, "Win+Alt+T");
        assert_eq!(assigned[2].problem, None);
        let assigned = assign(
            [(timer, &timer_shortcuts[..]), (media, &media_shortcuts[..])],
            &enabled,
            &ConfigValues::from([("media@wisp".into(), Values::from([("play".into(), "Win+3".into())]))]),
            &["Alt+Space"],
            true,
        );
        assert_eq!(assigned[2].problem.as_deref(), Some("Win+number opens dock apps."));
        let assigned = assign(
            [(timer, &timer_shortcuts[..]), (media, &media_shortcuts[..])],
            &BTreeMap::from([("timer@wisp".into(), false), ("media@wisp".into(), true)]),
            &ConfigValues::new(),
            &[],
            false,
        );
        assert_eq!(assigned[0].problem, None);
        assert_eq!(assigned[2].problem, None);
    }
}
