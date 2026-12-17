//! The tray flyout's list presenter, which the tray-list plugin selects.

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Presenter {
    #[default]
    Grid,
    List {
        max_width: Option<u16>,
    },
}

impl Presenter {
    pub(super) fn is_list(self) -> bool {
        matches!(self, Self::List { .. })
    }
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
}
