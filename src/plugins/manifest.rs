use super::Id;
use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};

const MAX_MANIFEST: u64 = 4096;

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
struct Manifest {
    id: String,
    api: String,
    extension: Extension,
    executable: Option<String>,
    presentation: Option<String>,
    max_width: Option<u16>,
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "kebab-case")]
enum Extension {
    DockSection,
    TrayFlyout,
    DockApps,
}

/// What an enabled package adds. Only a dock section runs a process; the
/// others choose how Wisp draws parts it already has.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Contribution {
    DockSection { executable: String },
    TrayList,
    LabelledIcons { max_width: Option<u16> },
}

fn parse(text: &str, expected: Id) -> Result<Contribution, String> {
    let manifest: Manifest = toml::from_str(text).map_err(|error| error.message().to_owned())?;
    if Id::parse(&manifest.id) != Some(expected) {
        return Err("plugin ID must match its folder".into());
    }
    if manifest.api != wisp_plugin_api::API {
        return Err("unsupported plugin API version".into());
    }
    let Manifest {
        extension,
        executable,
        presentation,
        max_width,
        ..
    } = manifest;
    match (extension, executable, presentation.as_deref(), max_width) {
        (Extension::DockSection, Some(executable), None, None) => {
            check_executable(&executable)?;
            Ok(Contribution::DockSection { executable })
        }
        (Extension::TrayFlyout, None, Some("list"), None) => Ok(Contribution::TrayList),
        (Extension::DockApps, None, Some("labelled"), max_width) => Ok(Contribution::LabelledIcons { max_width }),
        (Extension::DockSection, ..) => Err("a dock section needs only an executable".into()),
        (Extension::TrayFlyout, ..) => Err("a tray flyout needs only presentation = \"list\"".into()),
        (Extension::DockApps, ..) => Err("dock apps need presentation = \"labelled\" and an optional max-width".into()),
    }
}

fn check_executable(executable: &str) -> Result<(), String> {
    let stem = executable.strip_suffix(".exe").unwrap_or_default();
    let reserved = ["con", "prn", "aux", "nul", "com", "lpt"];
    if stem.is_empty()
        || stem.len() > 64
        || !stem
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
        || reserved[..4].iter().any(|name| stem.eq_ignore_ascii_case(name))
        || (stem.len() == 4
            && reserved[4..].iter().any(|name| stem[..3].eq_ignore_ascii_case(name))
            && stem.as_bytes()[3].is_ascii_digit())
    {
        return Err("executable must be a regular .exe filename in the plugin folder".into());
    }
    Ok(())
}

// Reject redirected package directories and files. The data directory itself
// may live behind a junction, so resolve its path before checking descendants.
fn child(parent: &Path, name: &str, directory: bool) -> Result<PathBuf, String> {
    let path = parent.join(name);
    let attrs = fs::symlink_metadata(&path).map_err(|error| error.to_string())?;
    use std::os::windows::fs::MetadataExt;
    use windows::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
    if attrs.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0
        || if directory { !attrs.is_dir() } else { !attrs.is_file() }
    {
        return Err(format!("invalid plugin path: {}", path.display()));
    }
    Ok(path)
}

fn read(data: &Path, id: Id) -> Result<(PathBuf, Contribution), String> {
    let root = fs::canonicalize(data).map_err(|error| error.to_string())?;
    let plugins = child(&root, "plugins", true)?;
    let folder = child(&plugins, id.as_str(), true)?;
    let path = child(&folder, "plugin.toml", false)?;
    let mut text = String::new();
    File::open(path)
        .and_then(|file| file.take(MAX_MANIFEST + 1).read_to_string(&mut text))
        .map_err(|error| error.to_string())?;
    if text.len() as u64 > MAX_MANIFEST {
        return Err("plugin manifest is too large".into());
    }
    Ok((folder, parse(&text, id)?))
}

pub(crate) fn contribution(data: &Path, id: Id) -> Result<Contribution, String> {
    read(data, id).map(|(_, contribution)| contribution)
}

pub(super) fn executable(data: &Path, id: Id) -> Result<PathBuf, String> {
    match read(data, id)? {
        (folder, Contribution::DockSection { executable }) => child(&folder, &executable, false),
        _ => Err("plugin has no executable".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_package_identity_api_extension_and_entry_point() {
        let id = Id::parse("media@wisp").unwrap();
        let valid = "id = 'media@wisp'\napi = '0.1'\nextension = 'dock-section'\nexecutable = 'wisp-media.exe'";
        assert_eq!(
            parse(valid, id),
            Ok(Contribution::DockSection {
                executable: "wisp-media.exe".into()
            })
        );
        for (from, to) in [
            ("media@wisp", "media@other"),
            ("0.1", "0.2"),
            ("dock-section", "dock-apps"),
            ("dock-section", "tray-flyout"),
            ("wisp-media.exe", "sub/wisp-media.exe"),
            ("wisp-media.exe", "C:\\wisp-media.exe"),
            ("wisp-media.exe", "../wisp-media.exe"),
            ("wisp-media.exe", "COM1.exe"),
        ] {
            assert!(parse(&valid.replace(from, to), id).is_err(), "{to}");
        }
        assert!(parse(&format!("{valid}\nextra = true"), id).is_err());
        assert!(parse(&format!("{valid}\npresentation = 'list'"), id).is_err());
    }

    #[test]
    fn presenters_declare_a_presentation_and_no_process() {
        let tray = Id::parse("tray-list@wisp").unwrap();
        let list = "id = 'tray-list@wisp'\napi = '0.1'\nextension = 'tray-flyout'\npresentation = 'list'";
        assert_eq!(parse(list, tray), Ok(Contribution::TrayList));
        assert!(parse(&list.replace("'list'", "'grid'"), tray).is_err());
        assert!(parse(&format!("{list}\nexecutable = 'x.exe'"), tray).is_err());
        assert!(parse(&format!("{list}\nmax-width = 100"), tray).is_err());

        let apps = Id::parse("labelled-icons@wisp").unwrap();
        let labelled = "id = 'labelled-icons@wisp'\napi = '0.1'\nextension = 'dock-apps'\npresentation = 'labelled'";
        assert_eq!(
            parse(labelled, apps),
            Ok(Contribution::LabelledIcons { max_width: None })
        );
        assert_eq!(
            parse(&format!("{labelled}\nmax-width = 140"), apps),
            Ok(Contribution::LabelledIcons { max_width: Some(140) })
        );
        assert!(parse(&format!("{labelled}\nexecutable = 'x.exe'"), apps).is_err());
        assert!(parse(&format!("{labelled}\nmax-width = -1"), apps).is_err());
    }
}
