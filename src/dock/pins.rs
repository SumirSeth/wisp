//! Apps pinned to the dock, kept in dock order in the channel's data folder.

use std::{io::Write, path::Path};

use serde::{Deserialize, Serialize};

#[derive(Clone, Serialize, Deserialize)]
pub struct Pin {
    pub id: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
}

impl Pin {
    pub(super) fn from_file(file: String) -> Option<Self> {
        use crate::launch::has_extension;
        let path = Path::new(&file);
        if !(has_extension(&file, "lnk") || has_extension(&file, "exe")) || !path.is_file() {
            return None;
        }
        let name = path.file_stem()?.to_str()?.to_owned();
        Some(Self {
            id: file.clone(),
            name,
            path: Some(file),
        })
    }

    pub(crate) fn matches(&self, id: &str, path: Option<&str>) -> bool {
        self.id.eq_ignore_ascii_case(id)
            || crate::launch::shortcut_file(&self.id, self.path.as_deref())
                .zip(crate::launch::shortcut_file(id, path))
                .is_some_and(|(a, b)| a.eq_ignore_ascii_case(b))
    }
}

#[derive(Default, Serialize, Deserialize)]
struct File {
    #[serde(default)]
    pin: Vec<Pin>,
}

fn parse(text: &str) -> Vec<Pin> {
    let Ok(file) = toml::from_str::<File>(text) else {
        return Vec::new();
    };
    let mut pins: Vec<Pin> = Vec::with_capacity(file.pin.len());
    for pin in file.pin {
        if !pin.id.trim().is_empty() && !pins.iter().any(|old| old.id.eq_ignore_ascii_case(&pin.id)) {
            pins.push(pin);
        }
    }
    pins
}

fn render<'a>(apps: impl IntoIterator<Item = &'a Pin>) -> Option<String> {
    let file = File {
        pin: apps.into_iter().cloned().collect(),
    };
    toml::to_string(&file).ok()
}

/// Sets a pin without moving existing pins or adding the same shortcut twice.
pub fn set(pins: &mut Vec<Pin>, app: Pin, pinned: bool) {
    if !pinned {
        pins.retain(|pin| !pin.matches(&app.id, app.path.as_deref()));
    } else if !pins.iter().any(|pin| pin.matches(&app.id, app.path.as_deref())) {
        pins.push(app);
    }
}

/// The pinned apps, in dock order. A missing or unreadable file pins nothing.
pub fn load(path: &Path) -> Vec<Pin> {
    std::fs::read_to_string(path)
        .map(|text| parse(&text))
        .unwrap_or_default()
}

/// Saves the pins. The file is written aside first so a crash keeps the old one.
pub fn save<'a>(path: &Path, apps: impl IntoIterator<Item = &'a Pin>) -> std::io::Result<()> {
    let text = render(apps).ok_or_else(|| std::io::Error::other("Cannot save dock pins."))?;
    let parent = path
        .parent()
        .ok_or_else(|| std::io::Error::other("Cannot find the pins folder."))?;
    std::fs::create_dir_all(parent)?;
    let tmp = path.with_extension("toml.tmp");
    let mut file = std::fs::File::create(&tmp)?;
    file.write_all(text.as_bytes())?;
    file.sync_all()?;
    drop(file);
    std::fs::rename(&tmp, path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn setting_a_pin_preserves_order_and_matches_case_insensitively() {
        let pin = |id: &str| Pin {
            id: id.into(),
            name: id.into(),
            path: None,
        };
        let mut pins = vec![pin("One"), pin("Two")];
        set(&mut pins, pin("ONE"), true);
        assert_eq!(pins.iter().map(|p| p.id.as_str()).collect::<Vec<_>>(), ["One", "Two"]);
        set(&mut pins, pin("Three"), true);
        set(&mut pins, pin("one"), false);
        set(&mut pins, pin("missing"), false);
        assert_eq!(pins.iter().map(|p| p.id.as_str()).collect::<Vec<_>>(), ["Two", "Three"]);
    }

    #[test]
    fn pins_keep_their_order_through_the_file() {
        let apps = [
            Pin {
                name: "Notepad".into(),
                id: r"C:\Windows\notepad.exe".into(),
                path: Some(r"C:\Windows\notepad.exe".into()),
            },
            Pin {
                name: "Store app".into(),
                id: "Package!App".into(),
                path: None,
            },
        ];
        let rendered = render(&apps).unwrap();
        let document: toml::Value = toml::from_str(&rendered).unwrap();
        assert_eq!(document["pin"][0]["id"].as_str(), Some(r"C:\Windows\notepad.exe"));
        assert_eq!(document["pin"][1]["id"].as_str(), Some("Package!App"));
        let loaded = parse(
            r"[[pin]]
id = 'C:\Windows\notepad.exe'
name = 'Notepad'
path = 'C:\Windows\notepad.exe'
[[pin]]
id = 'Package!App'
name = 'Store app'
",
        );
        assert_eq!(loaded.len(), 2);
        assert_eq!(
            (loaded[0].id.as_str(), loaded[0].path.as_deref()),
            (apps[0].id.as_str(), apps[0].path.as_deref())
        );
        assert_eq!(
            (loaded[1].name.as_str(), loaded[1].path.as_deref()),
            ("Store app", None)
        );
    }

    #[test]
    fn different_shortcuts_keep_separate_slots_in_the_existing_format() {
        let dir = tempfile::tempdir().unwrap();
        let make_pin = |name| {
            let path = dir.path().join(name);
            std::fs::write(&path, []).unwrap();
            Pin::from_file(path.to_str().unwrap().into()).unwrap()
        };
        let work = make_pin("Work profile.LNK");
        let home = make_pin("Home profile.lnk");
        let indexed_work = Pin {
            id: "Indexed.Work".into(),
            ..work.clone()
        };
        let mut pins = vec![work.clone(), home.clone()];
        set(&mut pins, indexed_work.clone(), true);
        let text = render(&pins).unwrap();
        let loaded = parse(&text);
        assert_eq!(loaded.len(), 2);
        assert_eq!(loaded[0].name, "Work profile");
        assert_eq!(loaded[0].path, work.path);
        assert_eq!(loaded[1].path, home.path);
        set(&mut pins, indexed_work, false);
        assert_eq!(pins.len(), 1);
        assert_eq!(pins[0].id, home.id);
    }

    #[test]
    fn saves_and_replaces_pins_in_a_temporary_folder() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("dock-pins.toml");
        assert!(load(&path).is_empty());
        let pins = [Pin {
            id: "Package!App".into(),
            name: "Store".into(),
            path: None,
        }];
        save(&path, &pins).unwrap();
        assert_eq!(load(&path)[0].id, pins[0].id);
        save(&path, &[]).unwrap();
        assert!(load(&path).is_empty());
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
        std::fs::write(&path, "invalid = [").unwrap();
        assert!(load(&path).is_empty());
    }

    #[test]
    fn a_broken_file_pins_nothing() {
        assert!(parse("pin = 3").is_empty());
        assert!(parse("").is_empty());
        assert_eq!(
            parse("[[pin]]\nid = 'app'\nname = 'A'\n[[pin]]\nid = 'APP'\nname = 'B'\n").len(),
            1
        );
    }
}
