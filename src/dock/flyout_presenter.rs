//! Resolves the declarative contribution until the shared plugin host owns
//! package loading. The dock only needs the selected presenter.

use std::path::Path;

use serde::Deserialize;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum Presenter {
    #[default]
    Grid,
    List,
}

const ID: &str = "tray-list";

#[derive(Deserialize)]
struct EnabledPlugins {
    enabled: Vec<String>,
}

#[derive(Deserialize)]
struct Manifest {
    id: String,
    api_version: String,
    contributes: Contributions,
}

#[derive(Deserialize)]
struct Contributions {
    tray_flyout: Presenter,
}

pub(super) fn load(data: &Path) -> Presenter {
    let read = |path| std::fs::read_to_string(path).ok();
    let resolve = || {
        let enabled: EnabledPlugins = toml::from_str(&read(data.join("plugins.toml"))?).ok()?;
        if !enabled.enabled.iter().any(|id| id == ID) {
            return None;
        }
        let manifest: Manifest = toml::from_str(&read(data.join("plugins").join(ID).join("plugin.toml"))?).ok()?;
        (manifest.id == ID && manifest.api_version == "0.1").then_some(manifest.contributes.tray_flyout)
    };
    resolve().unwrap_or_default()
}

pub(super) fn shared_app(name: &str) -> bool {
    [
        "Windows Explorer",
        "explorer",
        "Application Frame Host",
        "applicationframehost",
        "Runtime Broker",
        "runtimebroker",
        "Shell Infrastructure Host",
        "sihost",
        "Host Process for Windows Services",
        "svchost",
        "rundll32",
        "dllhost",
    ]
    .iter()
    .any(|host| name.eq_ignore_ascii_case(host))
}

pub(super) fn label(app_name: Option<&str>, tooltip: &str, shared_owner: bool) -> String {
    let app = app_name.map(clean_label).filter(|name| !name.is_empty());
    if let Some(name) = &app
        && !shared_owner
        && !shared_app(name)
    {
        return name.clone();
    }
    let tip = clean_label(tooltip);
    if !tip.is_empty() {
        return tip;
    }
    app.unwrap_or_else(|| "Application".into())
}

fn clean_label(text: &str) -> String {
    let mut name = text.split_whitespace().collect::<Vec<_>>().join(" ");
    while let Some((prefix, suffix)) = name.rsplit_once('.') {
        let prefix = prefix.trim_end();
        if prefix.is_empty() || !["root", "app", "runner"].iter().any(|s| suffix.eq_ignore_ascii_case(s)) {
            break;
        }
        name.truncate(prefix.len());
    }
    name
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn labels_prefer_friendly_names_except_for_shared_owners() {
        assert_eq!(
            label(Some("  Example\r\n App.Root.RUNNER "), "tooltip", false),
            "Example App"
        );
        assert_eq!(
            label(Some("Windows Explorer"), " Network\n connected.App ", false),
            "Network connected"
        );
        assert_eq!(label(Some("Shell Utilities"), "Network", true), "Network");
        assert_eq!(label(Some("Windows Explorer"), "", true), "Windows Explorer");
    }

    #[test]
    fn labels_fall_back_to_tooltip_then_application() {
        assert_eq!(label(None, "  Mail\tSync  ", false), "Mail Sync");
        assert_eq!(label(Some("  "), "\r\n ", false), "Application");
        assert_eq!(label(None, ".App", false), ".App");
    }

    #[test]
    fn only_an_enabled_compatible_manifest_selects_list() {
        let dir = tempfile::tempdir().unwrap();
        let package = dir.path().join("plugins").join(ID);
        std::fs::create_dir_all(&package).unwrap();
        let manifest = package.join("plugin.toml");
        let config = dir.path().join("plugins.toml");
        let valid = "id = \"tray-list\"\napi_version = \"0.1\"\n[contributes]\ntray_flyout = \"list\"\n";
        std::fs::write(&manifest, valid).unwrap();
        assert_eq!(load(dir.path()), Presenter::Grid);
        std::fs::write(&config, "enabled = [\"tray-list\"]").unwrap();
        assert_eq!(load(dir.path()), Presenter::List);
        std::fs::write(&manifest, valid.replace("0.1", "1.0")).unwrap();
        assert_eq!(load(dir.path()), Presenter::Grid);
    }
}
