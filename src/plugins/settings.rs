use super::secret;
use std::collections::BTreeMap;
use wisp_plugin_api::{self as api, MAX_SETTING_TEXT, MAX_SETTINGS};

pub(crate) const SECTION: &str = "plugin-settings";
pub(crate) type Values = BTreeMap<String, Value>;
pub(crate) type ConfigValues = BTreeMap<String, Values>;

#[derive(Clone, Debug, PartialEq, Eq, serde::Deserialize)]
#[serde(untagged)]
pub(crate) enum Value {
    Toggle(bool),
    Number(i64),
    Text(String),
}

impl Value {
    pub(crate) fn read(b: Option<bool>, n: Option<i64>, s: Option<&str>) -> Option<Self> {
        b.map(Self::Toggle)
            .or_else(|| n.map(Self::Number))
            .or_else(|| s.filter(|s| valid_config_text(s)).map(|s| Self::Text(s.into())))
    }
}

impl From<&Value> for toml_edit::Value {
    fn from(value: &Value) -> Self {
        match value {
            Value::Toggle(value) => (*value).into(),
            Value::Number(value) => (*value).into(),
            Value::Text(value) => value.as_str().into(),
        }
    }
}

pub(crate) fn read_config<'de, D: serde::Deserializer<'de>>(input: D) -> Result<ConfigValues, D::Error> {
    use serde::Deserialize;
    let mut plugins = ConfigValues::new();
    if let toml::Value::Table(table) = toml::Value::deserialize(input)? {
        for (id, entry) in table {
            if super::Id::parse(&id).is_none() {
                continue;
            }
            let toml::Value::Table(table) = entry else { continue };
            let values = table
                .into_iter()
                .filter_map(|(key, value)| {
                    if !api::valid_setting_key(&key) {
                        return None;
                    }
                    Value::read(
                        value.as_bool(),
                        value.as_integer(),
                        value.as_str().filter(|text| valid_config_text(text)),
                    )
                    .map(|value| (key, value))
                })
                .collect();
            plugins.insert(id, values);
        }
    }
    Ok(plugins)
}

#[derive(Clone, Debug)]
pub(crate) struct Setting {
    pub key: String,
    pub label: String,
    pub kind: Kind,
    pub default: Value,
}

#[derive(Clone, Debug)]
pub(crate) enum Kind {
    Toggle,
    Number {
        min: i64,
        max: i64,
        step: i64,
        unit: String,
    },
    Choice(Vec<Choice>),
    Text {
        max_length: usize,
    },
    Slider {
        min: i64,
        max: i64,
        step: i64,
        unit: String,
    },
    Color,
    Path {
        folder: bool,
    },
    Secret,
}

#[derive(Clone, Debug, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Choice {
    pub value: String,
    pub label: String,
}

impl Setting {
    pub(crate) fn accepts(&self, value: &Value) -> bool {
        match (&self.kind, value) {
            (Kind::Toggle, Value::Toggle(_)) => true,
            (Kind::Number { min, max, .. } | Kind::Slider { min, max, .. }, Value::Number(value)) => {
                (min..=max).contains(&value)
            }
            (Kind::Choice(choices), Value::Text(value)) => choices.iter().any(|c| c.value == *value),
            (Kind::Text { max_length }, Value::Text(value)) => {
                value.len() <= *max_length && api::valid_setting_text(value)
            }
            (Kind::Color, Value::Text(value)) => value.is_empty() || valid_color(value),
            (Kind::Path { .. }, Value::Text(value)) => {
                value.len() <= MAX_SETTING_TEXT && api::valid_setting_text(value)
            }
            (Kind::Secret, Value::Text(value)) => value.is_empty() || secret::stored(value),
            _ => false,
        }
    }

    pub(crate) fn value<'a>(&'a self, saved: Option<&'a Values>) -> &'a Value {
        saved
            .and_then(|values| values.get(&self.key))
            .filter(|value| self.accepts(value))
            .unwrap_or(&self.default)
    }

    /// The value the companion sees. Secrets are decrypted here and nowhere
    /// else; a value that cannot be decrypted falls back to empty.
    pub(crate) fn wire(&self, saved: Option<&Values>) -> Option<api::SettingValue> {
        Some(match (&self.kind, self.value(saved)) {
            (Kind::Color, Value::Text(text)) => api::SettingValue::color(text).ok()?,
            (Kind::Path { .. }, Value::Text(text)) => api::SettingValue::path(text).ok()?,
            (Kind::Secret, Value::Text(text)) => {
                let plain = if text.is_empty() {
                    String::new()
                } else {
                    secret::unprotect(text).unwrap_or_default()
                };
                api::SettingValue::secret(&plain)
                    .unwrap_or_else(|_| api::SettingValue::secret("").expect("an empty secret is valid"))
            }
            (_, Value::Toggle(value)) => api::SettingValue::Toggle(*value),
            (_, Value::Number(value)) => api::SettingValue::Number(*value),
            (_, Value::Text(value)) => api::SettingValue::text(value).ok()?,
        })
    }
}

/// Config text may hold DPAPI ciphertext, which is longer than a wire value.
/// Each setting kind bounds its own value after this.
fn valid_config_text(text: &str) -> bool {
    text.len() <= secret::MAX_STORED
        && !text
            .chars()
            .any(|c| c.is_control() || matches!(c, '\u{2028}' | '\u{2029}'))
}

fn valid_color(value: &str) -> bool {
    value.len() == 7 && value.starts_with('#') && value[1..].bytes().all(|byte| byte.is_ascii_hexdigit())
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
pub(super) struct Declaration {
    key: String,
    label: String,
    #[serde(rename = "type")]
    kind: Type,
    default: Value,
    min: Option<i64>,
    max: Option<i64>,
    step: Option<i64>,
    unit: Option<String>,
    choices: Option<Vec<Choice>>,
    max_length: Option<usize>,
    folder: Option<bool>,
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "lowercase")]
enum Type {
    Toggle,
    Number,
    Choice,
    Text,
    Slider,
    Color,
    Path,
    Secret,
}

pub(super) fn validate(declarations: Vec<Declaration>) -> Result<Vec<Setting>, String> {
    if declarations.len() > MAX_SETTINGS {
        return Err(format!("a plugin may declare at most {MAX_SETTINGS} settings"));
    }
    let mut settings: Vec<Setting> = Vec::with_capacity(declarations.len());
    for declaration in declarations {
        let Declaration {
            key,
            label,
            kind,
            default,
            min,
            max,
            step,
            unit,
            choices,
            max_length,
            folder,
        } = declaration;
        let invalid = || format!("invalid plugin setting {key:?}");
        let is_label = |s: &str| !s.trim().is_empty() && super::manifest::valid_display_text(s, 40);
        if !api::valid_setting_key(&key) || settings.iter().any(|setting| setting.key == key) || !is_label(&label) {
            return Err(invalid());
        }
        if (!matches!(kind, Type::Number | Type::Slider)
            && (min.is_some() || max.is_some() || step.is_some() || unit.is_some()))
            || (!matches!(kind, Type::Choice) && choices.is_some())
            || (!matches!(kind, Type::Text) && max_length.is_some())
            || (!matches!(kind, Type::Path) && folder.is_some())
        {
            return Err(invalid());
        }
        let kind = match kind {
            Type::Toggle => Kind::Toggle,
            Type::Number => {
                let (Some(min), Some(max)) = (min, max) else {
                    return Err(invalid());
                };
                let step = step.unwrap_or(1);
                let unit = unit.unwrap_or_default();
                if min > max || step <= 0 || !super::manifest::valid_display_text(&unit, 16) {
                    return Err(invalid());
                }
                Kind::Number { min, max, step, unit }
            }
            Type::Choice => {
                let choices = choices.ok_or_else(invalid)?;
                if !(2..=8).contains(&choices.len())
                    || choices.iter().enumerate().any(|(i, choice)| {
                        choice.value.is_empty()
                            || !api::valid_setting_text(&choice.value)
                            || !is_label(&choice.label)
                            || choices[..i].iter().any(|item| item.value == choice.value)
                    })
                {
                    return Err(invalid());
                }
                Kind::Choice(choices)
            }
            Type::Text => {
                let max_length = max_length.filter(|n| *n <= MAX_SETTING_TEXT).ok_or_else(invalid)?;
                Kind::Text { max_length }
            }
            Type::Slider => {
                let (Some(min), Some(max)) = (min, max) else {
                    return Err(invalid());
                };
                let step = step.unwrap_or(1);
                let unit = unit.unwrap_or_default();
                if min > max || step <= 0 || !super::manifest::valid_display_text(&unit, 16) {
                    return Err(invalid());
                }
                Kind::Slider { min, max, step, unit }
            }
            Type::Color => Kind::Color,
            Type::Path => Kind::Path {
                folder: folder.unwrap_or(false),
            },
            Type::Secret => Kind::Secret,
        };
        let setting = Setting {
            key,
            label,
            kind,
            default,
        };
        if !setting.accepts(&setting.default) {
            return Err(format!("invalid default for plugin setting {:?}", setting.key));
        }
        settings.push(setting);
    }
    Ok(settings)
}

pub(super) fn snapshot(settings: &[Setting], saved: Option<&Values>) -> Option<api::Settings> {
    if settings.is_empty() {
        return None;
    }
    let mut snapshot = api::Settings::default();
    for setting in settings {
        let value = setting.wire(saved).expect("validated setting declarations");
        snapshot
            .push(&setting.key, value)
            .expect("validated setting declarations");
    }
    Some(snapshot)
}
