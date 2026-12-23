use super::{
    Id, LauncherPlugin, Status, icon,
    settings::{self, Declaration, Setting},
    shortcuts::{self, Shortcut},
};
use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Arc;

const MAX_MANIFEST: u64 = 32 * 1024;
/// The most apps one plugin may open.
pub(super) const MAX_OPEN: usize = 4;

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
struct Manifest {
    id: String,
    api: String,
    name: Option<String>,
    description: Option<String>,
    version: Option<String>,
    extension: Extension,
    executable: Option<String>,
    icon: Option<toml::Value>,
    presentation: Option<String>,
    max_width: Option<u16>,
    #[serde(default, rename = "setting")]
    settings: Vec<Declaration>,
    #[serde(default, rename = "shortcut")]
    shortcuts: Vec<shortcuts::Declaration>,
    #[serde(default, rename = "section")]
    sections: Vec<SectionDeclaration>,
    #[serde(default, rename = "tile")]
    tiles: Vec<TileDeclaration>,
    #[serde(default, rename = "open")]
    open: Vec<OpenDeclaration>,
    launcher: Option<LauncherDeclaration>,
    clock: Option<ClockDeclaration>,
}

/// An app a plugin may ask Wisp to open: a name for menus and a target.
#[derive(Debug, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct OpenDeclaration {
    name: String,
    target: String,
}

/// A validated open app. `target` is ready to launch: a full System32 path or
/// an `ms-settings:` URI.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct OpenApp {
    pub(crate) name: String,
    pub(crate) target: String,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct ClockDeclaration {}

/// The optional `[launcher]` table: what a plugin offers to the launcher.
#[derive(Debug, serde::Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
pub(super) struct LauncherDeclaration {
    name: String,
    keyword: Option<String>,
    #[serde(default)]
    global: bool,
}

#[derive(Debug, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct SectionDeclaration {
    pub(super) id: String,
    pub(super) name: String,
}

#[derive(Debug, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct TileDeclaration {
    pub(super) id: String,
    pub(super) name: String,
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

pub(super) struct Package {
    pub(super) settings: Vec<Setting>,
    pub(super) shortcuts: Vec<Shortcut>,
    name: Option<String>,
    description: Option<String>,
    version: Option<String>,
    icon: Option<String>,
    pub(super) contribution: Result<Contribution, String>,
    pub(super) launcher: Option<LauncherPlugin>,
    clock: bool,
    /// Whether the companion declares a dock section, Now tile or clock and
    /// so must publish a first view. A launcher-only companion need not.
    pub(super) expects_view: bool,
    compatible: bool,
    sections: Vec<SectionDeclaration>,
    tiles: Vec<TileDeclaration>,
    /// Apps this plugin may ask the host to open, by declaration index.
    pub(super) open: Vec<OpenApp>,
}

pub(super) fn parse(text: &str, expected: Id) -> Result<Package, String> {
    let mut manifest: Manifest = toml::from_str(text).map_err(|error| error.message().to_owned())?;
    if Id::parse(&manifest.id) != Some(expected) {
        return Err("plugin ID must match its folder".into());
    }
    for (field, value, max) in [
        ("name", &manifest.name, 40),
        ("description", &manifest.description, 120),
    ] {
        if value.as_ref().is_some_and(|value| !valid_display_text(value, max)) {
            return Err(format!(
                "plugin {field} must be single-line text of at most {max} bytes"
            ));
        }
    }
    let name = manifest.name.take().filter(|name| !name.trim().is_empty());
    let description = manifest.description.take();
    let version = manifest.version.take();
    if let Some(version) = &version {
        validate_version(version)?;
    }
    let icon = manifest.icon.take().and_then(|value| {
        let name = value.as_str()?;
        let (stem, extension) = name.rsplit_once('.')?;
        (extension.eq_ignore_ascii_case("png") && valid_package_stem(stem)).then(|| name.to_owned())
    });
    let settings = settings::validate(std::mem::take(&mut manifest.settings))?;
    let shortcuts = shortcuts::validate(std::mem::take(&mut manifest.shortcuts))?;
    let compatible = manifest.api == wisp_plugin_api::API;
    let mut sections = std::mem::take(&mut manifest.sections);
    let mut tiles = std::mem::take(&mut manifest.tiles);
    let open = validate_open(std::mem::take(&mut manifest.open))?;
    let launcher = std::mem::take(&mut manifest.launcher);
    let mut parsed_launcher = None;
    let clock = manifest.clock.is_some();
    // A section list is defaulted for executable plugins below, so decide
    // from what the manifest actually declares. Only launcher-only companions
    // may skip the first view; every other plugin keeps the startup timeout.
    let declares_view = !sections.is_empty() || !tiles.is_empty() || clock;
    let expects_view = !(launcher.is_some() && !declares_view);
    let contribution = if compatible {
        validate_sections(&mut sections, &manifest, name.as_deref().unwrap_or(expected.as_str()))
            .and_then(|()| validate_tiles(&mut tiles, &manifest))
            .and_then(|()| parse_contribution(manifest))
            .and_then(|contribution| {
                if clock && !matches!(contribution, Contribution::DockSection { .. }) {
                    return Err("only executable plugins can declare a clock".into());
                }
                parsed_launcher = launcher_of(launcher, &contribution, expected)?;
                Ok(contribution)
            })
    } else {
        Err("unsupported plugin API version".into())
    };
    Ok(Package {
        settings,
        shortcuts,
        name,
        description,
        version,
        icon,
        contribution,
        launcher: parsed_launcher,
        clock,
        expects_view,
        compatible,
        sections,
        tiles,
        open,
    })
}

/// Validates the `[[open]]` table. A target is a bare System32 executable name
/// or an `ms-settings:` URI, never a path, arguments or another scheme.
fn validate_open(open: Vec<OpenDeclaration>) -> Result<Vec<OpenApp>, String> {
    if open.len() > MAX_OPEN {
        return Err(format!("a plugin can declare at most {MAX_OPEN} open apps"));
    }
    open.into_iter()
        .map(|declaration| {
            if declaration.name.trim().is_empty() || !valid_display_text(&declaration.name, 40) {
                return Err("open app names must be single-line text of at most 40 bytes".into());
            }
            Ok(OpenApp {
                name: declaration.name,
                target: open_target(&declaration.target)?,
            })
        })
        .collect()
}

fn open_target(target: &str) -> Result<String, String> {
    if let Some(uri) = target.strip_prefix("ms-settings:") {
        let valid = !uri.is_empty() && target.len() <= 256 && target.bytes().all(|byte| byte.is_ascii_graphic());
        return if valid {
            Ok(target.to_owned())
        } else {
            Err("open target must be an ms-settings: URI without spaces or control characters".into())
        };
    }
    let stem = target
        .get(..target.len().saturating_sub(4))
        .filter(|_| target.to_ascii_lowercase().ends_with(".exe"))
        .filter(|stem| !stem.is_empty());
    let Some(stem) = stem else {
        return Err("open target must be a bare .exe name in System32 or an ms-settings: URI".into());
    };
    let bare = target.len() <= 64
        && stem
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'));
    if !bare {
        return Err("open target must be a bare .exe name without a path or arguments".into());
    }
    let path = crate::launch::system_tool(&format!("System32\\{target}"));
    if !Path::new(&path).is_file() {
        return Err(format!("open target {target} does not exist in System32"));
    }
    Ok(path)
}

fn validate_tiles(tiles: &mut Vec<TileDeclaration>, manifest: &Manifest) -> Result<(), String> {
    if !matches!(manifest.extension, Extension::DockSection) {
        return if tiles.is_empty() {
            Ok(())
        } else {
            Err("only executable plugins can declare Now tiles".into())
        };
    }
    if tiles.len() > wisp_plugin_api::MAX_TILES {
        return Err("too many Now tiles".into());
    }
    let mut ids = std::collections::BTreeSet::new();
    for tile in tiles {
        if !wisp_plugin_api::valid_tile_id(&tile.id) || !ids.insert(&tile.id) {
            return Err("invalid or duplicate Now tile ID".into());
        }
        if tile.name.trim().is_empty() || !valid_display_text(&tile.name, 40) {
            return Err("Now tile names must be single-line text of at most 40 bytes".into());
        }
    }
    Ok(())
}

/// Only an executable plugin can answer launcher queries.
fn launcher_of(
    launcher: Option<LauncherDeclaration>,
    contribution: &Contribution,
    id: Id,
) -> Result<Option<LauncherPlugin>, String> {
    let Some(launcher) = launcher else {
        return Ok(None);
    };
    if !matches!(contribution, Contribution::DockSection { .. }) {
        return Err("only an executable plugin can offer launcher results".into());
    }
    let LauncherDeclaration { name, keyword, global } = launcher;
    if name.trim().is_empty() || !valid_display_text(&name, 40) {
        return Err("launcher name must be single-line text of at most 40 bytes".into());
    }
    if let Some(keyword) = &keyword {
        let valid = !keyword.is_empty()
            && keyword.len() <= 16
            && keyword
                .bytes()
                .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-');
        if !valid {
            return Err("launcher keyword must be lowercase letters, digits or hyphens".into());
        }
    }
    if keyword.is_none() && !global {
        return Err("launcher needs a keyword or global = true".into());
    }
    Ok(Some(LauncherPlugin {
        id,
        name,
        keyword,
        global,
    }))
}

fn validate_sections(sections: &mut Vec<SectionDeclaration>, manifest: &Manifest, name: &str) -> Result<(), String> {
    if !matches!(manifest.extension, Extension::DockSection) {
        return if sections.is_empty() {
            Ok(())
        } else {
            Err("only executable plugins can declare dock sections".into())
        };
    }
    if sections.is_empty() {
        sections.push(SectionDeclaration {
            id: "main".into(),
            name: name.into(),
        });
        return Ok(());
    }
    if sections.len() > wisp_plugin_api::MAX_SECTIONS {
        return Err("too many dock sections".into());
    }
    let mut ids = std::collections::BTreeSet::new();
    for section in sections {
        if !wisp_plugin_api::valid_section_id(&section.id) || !ids.insert(&section.id) {
            return Err("invalid or duplicate dock section ID".into());
        }
        if section.name.trim().is_empty() || !valid_display_text(&section.name, 40) {
            return Err("dock section names must be single-line text of at most 40 bytes".into());
        }
    }
    Ok(())
}

pub(super) fn valid_display_text(value: &str, max: usize) -> bool {
    value.len() <= max
        && !value
            .chars()
            .any(|c| c.is_control() || matches!(c, '\u{2028}' | '\u{2029}'))
}

fn parse_contribution(manifest: Manifest) -> Result<Contribution, String> {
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
    if executable.strip_suffix(".exe").is_some_and(valid_package_stem) {
        Ok(())
    } else {
        Err("executable must be a regular .exe filename in the plugin folder".into())
    }
}

fn valid_package_stem(stem: &str) -> bool {
    let reserved = ["con", "prn", "aux", "nul", "com", "lpt"];
    !stem.is_empty()
        && stem.len() <= 64
        && stem
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
        && !reserved[..4].iter().any(|name| stem.eq_ignore_ascii_case(name))
        && !(stem.len() == 4
            && reserved[4..].iter().any(|name| stem[..3].eq_ignore_ascii_case(name))
            && stem.as_bytes()[3].is_ascii_digit())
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

pub(super) fn plugins_dir(data: &Path) -> Result<PathBuf, String> {
    let root = fs::canonicalize(data).map_err(|error| error.to_string())?;
    child(&root, "plugins", true)
}

fn read(data: &Path, id: Id) -> Result<(PathBuf, Package), String> {
    read_from_plugins_dir(&plugins_dir(data)?, id)
}

fn read_from_plugins_dir(plugins: &Path, id: Id) -> Result<(PathBuf, Package), String> {
    let folder = child(plugins, id.as_str(), true)?;
    let path = child(&folder, "plugin.toml", false)?;
    let package = read_manifest(&path, id)?;
    Ok((folder, package))
}

fn read_manifest(path: &Path, id: Id) -> Result<Package, String> {
    let file = File::open(path).map_err(|error| error.to_string())?;
    parse(&read_manifest_text(file)?, id)
}

fn read_manifest_text(file: impl Read) -> Result<String, String> {
    let mut text = String::new();
    file.take(MAX_MANIFEST + 1)
        .read_to_string(&mut text)
        .map_err(|error| error.to_string())?;
    if text.len() as u64 > MAX_MANIFEST {
        return Err("plugin manifest is too large".into());
    }
    Ok(text)
}

pub(super) fn version_number(text: &str) -> Option<[u64; 3]> {
    // Three u64 components occupy at most 62 bytes including separators.
    if text.len() > 62 {
        return None;
    }
    let mut number = [0; 3];
    for (index, part) in text.split('.').enumerate() {
        if !part.bytes().all(|byte| byte.is_ascii_digit()) {
            return None;
        }
        *number.get_mut(index)? = part.parse().ok()?;
    }
    Some(number)
}

fn validate_version(text: &str) -> Result<[u64; 3], String> {
    version_number(text).ok_or_else(|| "plugin version must contain one to three dot-separated unsigned numbers".into())
}

pub(super) fn read_version(file: impl Read) -> Result<Option<[u64; 3]>, String> {
    #[derive(serde::Deserialize)]
    struct VersionField {
        version: Option<String>,
    }
    let declaration: VersionField =
        toml::from_str(&read_manifest_text(file)?).map_err(|error| error.message().to_owned())?;
    declaration.version.as_deref().map(validate_version).transpose()
}

pub(super) fn validate_for_install(path: &Path, id: Id) -> Result<Option<[u64; 3]>, String> {
    let package = read_manifest(path, id)?;
    package.contribution?;
    Ok(package.version.as_deref().and_then(version_number))
}

pub(super) fn package(data: &Path, id: Id) -> Result<Package, String> {
    read(data, id).map(|(_, package)| package)
}

pub(super) struct Executable {
    pub path: PathBuf,
    pub name: String,
    pub settings: Vec<Setting>,
    pub shortcuts: Vec<Shortcut>,
    pub sections: Vec<SectionDeclaration>,
    pub tiles: Vec<TileDeclaration>,
    pub clock: bool,
    pub expects_view: bool,
}

pub(super) fn executable(plugins: &Path, id: Id) -> Result<Executable, String> {
    let (folder, package) = read_from_plugins_dir(plugins, id)?;
    let path = match package.contribution? {
        Contribution::DockSection { executable } => child(&folder, &executable, false)?,
        _ => return Err("plugin has no executable".into()),
    };
    Ok(Executable {
        path,
        name: package.name.unwrap_or_else(|| id.as_str().to_string()),
        settings: package.settings,
        shortcuts: package.shortcuts,
        sections: package.sections,
        tiles: package.tiles,
        clock: package.clock,
        expects_view: package.expects_view,
    })
}

pub(crate) fn create_plugins_dir(data: &Path) -> Result<PathBuf, String> {
    fs::create_dir_all(data).map_err(|error| error.to_string())?;
    let root = fs::canonicalize(data).map_err(|error| error.to_string())?;
    create_child_dir(&root, "plugins")
}

pub(super) const PLUGIN_DATA: &str = "plugin-data";

pub(super) fn create_plugin_data(data: &Path, id: Id) -> Result<PathBuf, String> {
    let root = fs::canonicalize(data).map_err(|error| error.to_string())?;
    let plugins = create_child_dir(&root, PLUGIN_DATA)?;
    let folder = create_child_dir(&plugins, id.as_str())?;
    let canonical = fs::canonicalize(&folder).map_err(|error| error.to_string())?;
    if canonical != folder {
        return Err(format!("invalid plugin data path: {}", folder.display()));
    }
    Ok(canonical)
}

fn create_child_dir(parent: &Path, name: &str) -> Result<PathBuf, String> {
    match fs::create_dir(parent.join(name)) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(error) => return Err(error.to_string()),
    }
    child(parent, name, true)
}

pub(crate) struct InstalledPackage {
    pub settings: Vec<Setting>,
    pub shortcuts: Vec<Shortcut>,
    pub name: String,
    pub description: String,
    pub version: Option<String>,
    pub launcher_keyword: Option<String>,
    pub icon: Option<Arc<crate::indexer::IconPixels>>,
    pub preview: Option<super::store::IconSource>,
    pub status: Option<Status>,
}

pub(crate) fn installed(data: &Path) -> BTreeMap<String, InstalledPackage> {
    let mut packages = BTreeMap::new();
    let Ok(root) = plugins_dir(data) else {
        return packages;
    };
    let Ok(entries) = fs::read_dir(&root) else {
        return packages;
    };
    for entry in entries.flatten() {
        // Check the folder before looking for any files inside it.
        let Ok(id) = entry.file_name().into_string() else {
            continue;
        };
        let Ok(folder) = child(&root, &id, true) else {
            continue;
        };
        let manifest = folder.join("plugin.toml");
        if fs::symlink_metadata(&manifest).is_err_and(|error| error.kind() == std::io::ErrorKind::NotFound) {
            continue;
        }
        let package = Id::parse(&id)
            .ok_or_else(|| "invalid plugin ID".into())
            .and_then(|id| read_manifest(&child(&folder, "plugin.toml", false)?, id));
        let mut row = InstalledPackage {
            settings: Vec::new(),
            shortcuts: Vec::new(),
            name: id.clone(),
            description: String::new(),
            version: None,
            launcher_keyword: None,
            icon: None,
            preview: None,
            status: Some(Status::InvalidPackage),
        };
        if let Ok(package) = package {
            row.launcher_keyword = package.launcher.and_then(|launcher| launcher.keyword);
            row.name = package.name.unwrap_or_else(|| id.clone());
            row.description = package.description.unwrap_or_default();
            row.version = package.version;
            row.icon = package
                .icon
                .and_then(|name| child(&folder, &name, false).ok())
                .and_then(|path| icon::read(&path).ok())
                .and_then(|bytes| icon::decode(&bytes))
                .map(Arc::new);
            row.preview = child(&folder, "preview.png", false)
                .ok()
                .and_then(|path| super::store::installed_preview(&path));
            if package.contribution.is_ok() {
                row.settings = package.settings;
                row.shortcuts = package.shortcuts;
            }
            row.status = if !package.compatible {
                Some(Status::Incompatible)
            } else {
                match package.contribution {
                    Ok(Contribution::DockSection { executable }) if child(&folder, &executable, false).is_err() => {
                        Some(Status::CouldNotStart)
                    }
                    Ok(_) => None,
                    Err(_) => Some(Status::InvalidPackage),
                }
            };
        }
        packages.insert(id, row);
    }
    packages
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn manifest_versions_are_optional_and_compare_as_numbers() {
        let id = Id::parse("media@wisp").unwrap();
        let base = "id = 'media@wisp'\napi = '0.1'\nextension = 'tray-flyout'\npresentation = 'list'\n";
        assert!(parse(base, id).unwrap().version.is_none());
        for version in ["0", "0.2", "0.2.0", "10.2.100"] {
            let package = parse(&format!("{base}version = '{version}'"), id).unwrap();
            assert_eq!(package.version.as_deref(), Some(version));
        }
        for invalid in [
            "''",
            "'1..2'",
            "'1.2.3.4'",
            "'+1'",
            "'v1.0'",
            "'1-beta'",
            "'1+build'",
            "'18446744073709551616'",
            "1",
        ] {
            assert!(parse(&format!("{base}version = {invalid}"), id).is_err(), "{invalid}");
        }
        assert!(version_number("1.10") > version_number("1.9.9"));
        assert_eq!(version_number("1.2"), version_number("1.2.0"));
    }

    #[test]
    fn installed_plugin_ignores_invalid_icons() {
        let data = tempfile::tempdir().unwrap();
        let id = "media@wisp";
        let plugins = create_plugins_dir(data.path()).unwrap();
        let folder = plugins.join(id);
        fs::create_dir(&folder).unwrap();
        let manifest = "id = 'media@wisp'\napi = '0.1'\nextension = 'tray-flyout'\npresentation = 'list'\n";
        let png = include_bytes!("../../tests/fixtures/plugins/media-icon.png");
        fs::write(folder.join("icon.png"), png).unwrap();
        let read_icon = |declaration| {
            fs::write(folder.join("plugin.toml"), format!("{manifest}{declaration}")).unwrap();
            let mut packages = installed(data.path());
            let package = packages.remove(id).unwrap();
            assert_eq!(package.status, None, "{declaration}");
            package.icon
        };
        let valid = read_icon("icon = 'icon.png'").unwrap();
        assert_eq!((valid.width, valid.height), (48, 48));

        fs::write(plugins.join("icon.png"), png).unwrap();
        fs::create_dir(folder.join("nested")).unwrap();
        fs::write(folder.join("nested/icon.png"), png).unwrap();
        fs::write(folder.join("icon.jpg"), png).unwrap();
        fs::write(folder.join("fake.png"), b"GIF89a").unwrap();
        fs::write(folder.join("truncated.png"), &png[..24]).unwrap();
        let mut large = png.to_vec();
        large.resize(icon::MAX_BYTES + 1, 0);
        fs::write(folder.join("large.png"), large).unwrap();
        for declaration in [
            "",
            "icon = 1",
            "icon = '../icon.png'",
            "icon = 'nested/icon.png'",
            "icon = 'C:\\icon.png'",
            "icon = 'icon.png:stream'",
            "icon = 'icon.jpg'",
            "icon = 'missing.png'",
            "icon = 'fake.png'",
            "icon = 'truncated.png'",
            "icon = 'large.png'",
        ] {
            assert!(read_icon(declaration).is_none(), "{declaration}");
        }
    }

    #[test]
    fn installed_plugin_shows_its_own_picture() {
        let data = tempfile::tempdir().unwrap();
        let id = "media@wisp";
        let folder = create_plugins_dir(data.path()).unwrap().join(id);
        fs::create_dir(&folder).unwrap();
        fs::write(
            folder.join("plugin.toml"),
            "id = 'media@wisp'\napi = '0.1'\nextension = 'tray-flyout'\npresentation = 'list'\n",
        )
        .unwrap();
        let preview = || installed(data.path()).remove(id).unwrap().preview;
        assert!(preview().is_none());

        // An icon has the wrong shape for the picture.
        let icon = include_bytes!("../../tests/fixtures/plugins/media-icon.png");
        fs::write(folder.join("preview.png"), icon).unwrap();
        assert!(preview().is_none());

        let png = include_bytes!("../../tests/fixtures/plugins/store/media-preview.png");
        fs::write(folder.join("preview.png"), png).unwrap();
        let pixels = crate::plugins::store::fetch_preview(&preview().unwrap(), data.path()).unwrap();
        assert_eq!((pixels.width, pixels.height), (840, 300));
    }

    fn contribution_from_text(text: &str, id: Id) -> Result<Contribution, String> {
        parse(text, id)?.contribution
    }

    const SETTINGS: &str = r#"
[[setting]]
key = "show-title"
label = "Show title"
type = "toggle"
default = true

[[setting]]
key = "width"
label = "Width"
type = "number"
default = 200
min = 100
max = 300
step = 10
unit = "px"

[[setting]]
key = "size"
label = "Size"
type = "choice"
default = "small"
choices = [{ value = "small", label = "Small" }, { value = "large", label = "Large" }]

[[setting]]
key = "caption"
label = "Caption"
type = "text"
default = ""
max-length = 32
"#;

    #[test]
    fn validates_section_names_and_preserves_manifest_order() {
        let id = Id::parse("stats@wisp").unwrap();
        let base = "id = 'stats@wisp'\napi = '0.1'\nextension = 'dock-section'\nexecutable = 'stats.exe'";
        let cpu = "\n[[section]]\nid = 'cpu'\nname = 'CPU'";
        let memory = "\n[[section]]\nid = 'ram'\nname = 'Memory'";
        let package = parse(&format!("{base}{memory}{cpu}"), id).unwrap();
        assert!(package.contribution.is_ok());
        assert_eq!(
            package
                .sections
                .iter()
                .map(|section| section.id.as_str())
                .collect::<Vec<_>>(),
            ["ram", "cpu"]
        );
        assert_eq!(package.sections[1].name, "CPU");
        for invalid in [
            format!("{base}{cpu}{cpu}"),
            format!("{base}{}", cpu.replace("cpu", "Cpu")),
            format!("{base}{}", cpu.replace("CPU", " ")),
            format!(
                "{base}{}",
                (0..=wisp_plugin_api::MAX_SECTIONS)
                    .map(|n| cpu.replace("cpu", &format!("cpu-{n}")))
                    .collect::<String>()
            ),
        ] {
            assert!(parse(&invalid, id).unwrap().contribution.is_err());
        }
    }

    #[test]
    fn only_executable_plugins_can_declare_the_clock() {
        let id = Id::parse("stats@wisp").unwrap();
        let base = "id = 'stats@wisp'\napi = '0.1'\n";
        let executable = format!("{base}extension = 'dock-section'\nexecutable = 'stats.exe'\n");
        let package = parse(&format!("{executable}[clock]"), id).unwrap();
        assert!(package.clock && package.contribution.is_ok());
        assert!(!parse(&executable, id).unwrap().clock);
        assert!(parse(&format!("{executable}[clock]\nunknown = true"), id).is_err());

        let declarative = format!("{base}extension = 'tray-flyout'\npresentation = 'list'\n[clock]");
        assert!(parse(&declarative, id).unwrap().contribution.is_err());
        let missing_executable = format!("{base}extension = 'dock-section'\n[clock]");
        assert!(parse(&missing_executable, id).unwrap().contribution.is_err());
    }

    #[test]
    fn open_apps_are_bounded_and_resolve_to_safe_targets() {
        let id = Id::parse("sys@wisp").unwrap();
        let base = "id = 'sys@wisp'\napi = '0.1'\nextension = 'dock-section'\nexecutable = 'sys.exe'";
        let open = |entries: &str| parse(&format!("{base}\n{entries}"), id);

        let package = open("[[open]]\nname = 'Task Manager'\ntarget = 'taskmgr.exe'").unwrap();
        assert_eq!(package.open.len(), 1);
        assert_eq!(package.open[0].name, "Task Manager");
        assert!(package.open[0].target.ends_with(r"\System32\taskmgr.exe"));
        assert!(Path::new(&package.open[0].target).is_file());

        let settings = open("[[open]]\nname = 'Microphone'\ntarget = 'ms-settings:privacy-microphone'").unwrap();
        assert_eq!(settings.open[0].target, "ms-settings:privacy-microphone");

        for invalid in [
            "[[open]]\nname = ''\ntarget = 'taskmgr.exe'",
            "[[open]]\nname = 'X'\ntarget = 'missing.exe'",
            "[[open]]\nname = 'X'\ntarget = 'C:\\Windows\\System32\\taskmgr.exe'",
            "[[open]]\nname = 'X'\ntarget = 'System32\\taskmgr.exe'",
            "[[open]]\nname = 'X'\ntarget = 'taskmgr.exe /x'",
            "[[open]]\nname = 'X'\ntarget = 'taskmgr'",
            "[[open]]\nname = 'X'\ntarget = 'cmd.com'",
            "[[open]]\nname = 'X'\ntarget = 'ms-settings:'",
            "[[open]]\nname = 'X'\ntarget = 'https://example.com'",
            "[[open]]\nname = 'X'\ntarget = 'ms-settings:privacy microphone'",
        ] {
            assert!(open(invalid).is_err(), "{invalid}");
        }
        let five = "[[open]]\nname = 'X'\ntarget = 'ms-settings:a'\n".repeat(MAX_OPEN + 1);
        assert!(open(&five).is_err());
    }

    #[test]
    fn validates_now_tile_declarations() {
        let id = Id::parse("stats@wisp").unwrap();
        let base = "id = 'stats@wisp'\napi = '0.1'\nextension = 'dock-section'\nexecutable = 'stats.exe'";
        let tile = "\n[[tile]]\nid = 'cpu'\nname = 'CPU'";
        let package = parse(&format!("{base}{tile}"), id).unwrap();
        assert!(package.contribution.is_ok());
        assert_eq!(package.tiles.len(), 1);
        for invalid in [
            format!("{base}{tile}{tile}"),
            format!("{base}{}", tile.replace("cpu", "Cpu")),
            format!("{base}{}", tile.replace("CPU", " ")),
            format!(
                "{base}{}",
                (0..=wisp_plugin_api::MAX_TILES)
                    .map(|n| tile.replace("cpu", &format!("cpu-{n}")))
                    .collect::<String>()
            ),
        ] {
            assert!(parse(&invalid, id).unwrap().contribution.is_err());
        }
        let tray = Id::parse("tray@wisp").unwrap();
        let presenter = "id = 'tray@wisp'\napi = '0.1'\nextension = 'tray-flyout'\npresentation = 'list'";
        assert!(
            parse(&format!("{presenter}{tile}"), tray)
                .unwrap()
                .contribution
                .is_err()
        );
    }

    #[test]
    fn validates_every_setting_type_and_uses_defaults_for_bad_config() {
        use settings::Value::{Number, Text, Toggle};
        let id = Id::parse("test@wisp").unwrap();
        let base = "id = 'test@wisp'
api = '0.1'
extension = 'dock-section'
executable = 'test.exe'
";
        let text = format!("{base}{SETTINGS}");
        let package = parse(&text, id).unwrap();
        let config = crate::config::Config::parse(
            r#"
[plugin-settings]
"broken@wisp" = false
[plugin-settings."test@wisp"]
show-title = "true"
width = 320
size = "huge"
caption = ["hello"]
unknown = "ignored"
"#,
        )
        .unwrap();
        let saved = config.plugin_settings.get(id.as_str());
        assert!(!config.plugin_settings.contains_key("broken@wisp"));
        assert!(crate::config::Config::parse("plugin-settings = 42").is_ok());
        assert_eq!(
            package
                .settings
                .iter()
                .map(|setting| setting.value(saved).clone())
                .collect::<Vec<_>>(),
            [Toggle(true), Number(200), Text("small".into()), Text(String::new())],
        );
        assert_eq!(settings::snapshot(&package.settings, saved).unwrap().iter().len(), 4);
        assert!(settings::snapshot(&[], saved).is_none());
    }

    const RICH_SETTINGS: &str = r##"
[[setting]]
key = "volume"
label = "Volume"
type = "slider"
default = 50
min = 0
max = 100
step = 5
unit = "%"

[[setting]]
key = "accent"
label = "Accent"
type = "color"
default = "#112233"

[[setting]]
key = "save-to"
label = "Save to"
type = "path"
default = ""
folder = true

[[setting]]
key = "token"
label = "Token"
type = "secret"
default = ""
"##;

    #[test]
    fn validates_sliders_colors_paths_and_secrets() {
        use crate::plugins::secret;
        use settings::Value::{Number, Text};
        let id = Id::parse("test@wisp").unwrap();
        let base = "id = 'test@wisp'\napi = '0.1'\nextension = 'dock-section'\nexecutable = 'test.exe'\n";
        let package = parse(&format!("{base}{RICH_SETTINGS}"), id).unwrap();
        let token = secret::protect("hunter2").unwrap();
        let config = crate::config::Config::parse(&format!(
            r##"
[plugin-settings."test@wisp"]
volume = 80
accent = "#445566"
save-to = "C:\\Temp"
token = "{token}"
"##
        ))
        .unwrap();
        let saved = config.plugin_settings.get(id.as_str());
        let values: Vec<_> = package
            .settings
            .iter()
            .map(|setting| setting.value(saved).clone())
            .collect();
        assert_eq!(
            values,
            [
                Number(80),
                Text("#445566".into()),
                Text("C:\\Temp".into()),
                Text(token.clone())
            ]
        );
        let wire: Vec<_> = package
            .settings
            .iter()
            .filter_map(|setting| setting.wire(saved))
            .collect();
        assert_eq!(
            wire,
            [
                wisp_plugin_api::SettingValue::Number(80),
                wisp_plugin_api::SettingValue::color("#445566").unwrap(),
                wisp_plugin_api::SettingValue::path("C:\\Temp").unwrap(),
                wisp_plugin_api::SettingValue::secret("hunter2").unwrap(),
            ]
        );
        for (from, to) in [
            (
                "type = \"slider\"\ndefault = 50",
                "type = \"slider\"\ndefault = 50\nstep = 0",
            ),
            ("min = 0", ""),
            ("default = \"#112233\"", "default = \"112233\""),
            ("default = \"#112233\"", "default = \"#11223\""),
            ("folder = true", "folder = true\nmax-length = 3"),
        ] {
            assert!(
                parse(&format!("{base}{}", RICH_SETTINGS.replace(from, to)), id).is_err(),
                "{to}"
            );
        }
        let plain = crate::config::Config::parse(
            r#"
[plugin-settings."test@wisp"]
token = "hunter2"
"#,
        )
        .unwrap();
        let token_setting = package.settings.last().unwrap();
        assert_eq!(
            token_setting.value(plain.plugin_settings.get(id.as_str())),
            &Text(String::new())
        );
    }

    #[test]
    fn malformed_settings_invalidate_the_package() {
        let id = Id::parse("test@wisp").unwrap();
        let text = format!(
            "id = 'test@wisp'
api = '0.1'
extension = 'dock-section'
executable = 'test.exe'
{SETTINGS}"
        );
        for (old, invalid) in [
            ("toggle", "mystery"),
            ("show-title", "Show_title"),
            ("show-title", ""),
            ("show-title", "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"),
            (r#"key = "size""#, r#"key = "width""#),
            ("Show title", ""),
            ("Show title", "abcdefghijklmnopqrstuvwxyzabcdefghijklmno"),
            ("Show title", r"Two\nlines"),
            ("Show title", r"Two\u2028lines"),
            ("default = true", "default = 1"),
            ("default = true", "default = true\nmax-length = 4"),
            ("default = true", "default = true\nextra = 1"),
            ("default = 200", "default = 301"),
            ("default = 200", "default = 99"),
            ("default = 200", "default = 200.0"),
            ("min = 100", ""),
            ("max = 300", ""),
            ("min = 100", "min = 400"),
            ("step = 10", "step = 0"),
            ("step = 10", "step = -1"),
            (r#"unit = "px""#, "unit = 1"),
            (r#"unit = "px""#, r#"unit = "abcdefghijklmnopq""#),
            (r#"default = "small""#, r#"default = "huge""#),
            (r#", { value = "large", label = "Large" }"#, ""),
            (r#"value = "large""#, r#"value = "small""#),
            (r#"value = "large""#, r#"value = """#),
            (r#"label = "Large""#, r#"label = """#),
            (r#"label = "Large""#, r#"label = "Large", extra = 1"#),
            (r#"default = """#, "default = false"),
            (r#"default = """#, r#"default = "abcdefghijklmnopqrstuvwxyzabcdefg""#),
            ("max-length = 32", ""),
            ("max-length = 32", "max-length = 257"),
        ] {
            assert!(text.contains(old));
            assert!(parse(&text.replace(old, invalid), id).is_err(), "accepted {invalid:?}");
        }
        let mut too_many = text;
        for i in 0..9 {
            too_many.push_str(&format!(
                "
[[setting]]
key = 'x{i}'
label = 'X'
type = 'toggle'
default = true
"
            ));
        }
        assert!(parse(&too_many, id).is_err());
    }

    #[test]
    fn display_text_is_optional_single_line_and_byte_limited() {
        let id = Id::parse("tray-list@wisp").unwrap();
        let base = "id = 'tray-list@wisp'\napi = '0.1'\nextension = 'tray-flyout'\npresentation = 'list'";
        let package = parse(base, id).unwrap();
        assert_eq!(package.name, None);
        assert_eq!(package.description, None);
        let name = "\u{e9}".repeat(20);
        let description = "\u{e9}".repeat(60);
        let package = parse(&format!("{base}\nname = '{name}'\ndescription = '{description}'"), id).unwrap();
        assert_eq!(package.name.as_deref(), Some(name.as_str()));
        assert_eq!(package.description.as_deref(), Some(description.as_str()));
        for (field, value) in [
            ("name", format!("{name}x")),
            ("description", format!("{description}x")),
            ("name", r"a\tb".into()),
            ("description", r"a\nb".into()),
            ("name", r"a\u0085b".into()),
            ("description", r"a\u2028b".into()),
        ] {
            assert!(
                parse(
                    &format!(
                        r#"{base}
{field} = "{value}""#
                    ),
                    id
                )
                .is_err(),
                "{field}: {value}"
            );
        }
    }

    #[test]
    fn rejects_manifests_larger_than_the_limit() {
        let data = tempfile::tempdir().unwrap();
        let folder = data.path().join("plugins/tray@wisp");
        fs::create_dir_all(&folder).unwrap();
        let id = Id::parse("tray@wisp").unwrap();
        let base = "id = 'tray@wisp'\napi = '0.1'\nextension = 'tray-flyout'\npresentation = 'list'\n#";
        let mut manifest = format!("{base}{}", "x".repeat(MAX_MANIFEST as usize - base.len()));
        let path = folder.join("plugin.toml");
        fs::write(&path, &manifest).unwrap();
        assert_eq!(
            package(data.path(), id).and_then(|package| package.contribution),
            Ok(Contribution::TrayList)
        );
        manifest.push('x');
        fs::write(&path, &manifest).unwrap();
        assert!(
            package(data.path(), id)
                .and_then(|package| package.contribution)
                .is_err()
        );
    }

    #[test]
    fn launcher_tables_need_a_name_and_a_way_to_be_asked() {
        let id = Id::parse("clip@wisp").unwrap();
        let base = "id = 'clip@wisp'\napi = '0.1'\nextension = 'dock-section'\nexecutable = 'clip.exe'";
        let launcher = |extra: &str| parse(&format!("{base}\n[launcher]\n{extra}"), id).unwrap().launcher;
        assert_eq!(
            launcher("name = 'Clipboard'\nkeyword = 'cb'"),
            Some(LauncherPlugin {
                id,
                name: "Clipboard".into(),
                keyword: Some("cb".into()),
                global: false,
            })
        );
        assert_eq!(
            launcher("name = 'Notes'\nglobal = true"),
            Some(LauncherPlugin {
                id,
                name: "Notes".into(),
                keyword: None,
                global: true,
            })
        );
        let both = launcher("name = 'Both'\nkeyword = 'b'\nglobal = true").unwrap();
        assert_eq!((both.keyword.as_deref(), both.global), (Some("b"), true));
        for invalid in [
            "name = ''",
            "name = 'X'",
            "global = true",
            "name = 'X'\nkeyword = 'CB'",
            "name = 'X'\nkeyword = ''",
            "name = 'X'\nkeyword = 'a b'",
            "name = 'X'\nkeyword = 'k'\nextra = 1",
            "name = 'X'\nglobal = true\nglobal = false",
        ] {
            let rejected = match parse(&format!("{base}\n[launcher]\n{invalid}"), id) {
                Err(_) => true,
                Ok(package) => package.contribution.is_err() && package.launcher.is_none(),
            };
            assert!(rejected, "{invalid}");
        }
        let tray = "id = 'tray@wisp'\napi = '0.1'\nextension = 'tray-flyout'\npresentation = 'list'";
        let package = parse(
            &format!("{tray}\n[launcher]\nname = 'X'\nglobal = true"),
            Id::parse("tray@wisp").unwrap(),
        )
        .unwrap();
        assert!(package.contribution.is_err() && package.launcher.is_none());
    }

    #[test]
    fn only_launcher_only_companions_skip_the_first_view() {
        let id = Id::parse("clip@wisp").unwrap();
        let base = "id = 'clip@wisp'\napi = '0.1'\nextension = 'dock-section'\nexecutable = 'clip.exe'";
        let launcher = "\n[launcher]\nname = 'Clipboard'\nkeyword = 'cb'";
        // A launcher with no dock section, Now tile or clock never sends a view.
        assert!(!parse(&format!("{base}{launcher}"), id).unwrap().expects_view);
        // Without the launcher the default dock section still expects one.
        assert!(parse(base, id).unwrap().expects_view);
        for declared in [
            "\n[[section]]\nid = 'main'\nname = 'Main'",
            "\n[[tile]]\nid = 'cpu'\nname = 'CPU'",
            "\n[clock]",
        ] {
            assert!(
                parse(&format!("{base}{declared}{launcher}"), id).unwrap().expects_view,
                "{declared}"
            );
        }
    }

    #[test]
    fn validates_package_identity_api_extension_and_entry_point() {
        let id = Id::parse("media@wisp").unwrap();
        let valid = "id = 'media@wisp'\napi = '0.1'\nextension = 'dock-section'\nexecutable = 'wisp-media.exe'";
        assert_eq!(
            contribution_from_text(valid, id),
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
            assert!(contribution_from_text(&valid.replace(from, to), id).is_err(), "{to}");
        }
        assert!(contribution_from_text(&format!("{valid}\nextra = true"), id).is_err());
        assert!(contribution_from_text(&format!("{valid}\npresentation = 'list'"), id).is_err());
    }

    #[test]
    fn presenters_declare_a_presentation_and_no_process() {
        let tray = Id::parse("tray-list@wisp").unwrap();
        let list = "id = 'tray-list@wisp'\napi = '0.1'\nextension = 'tray-flyout'\npresentation = 'list'";
        assert_eq!(contribution_from_text(list, tray), Ok(Contribution::TrayList));
        assert!(contribution_from_text(&list.replace("'list'", "'grid'"), tray).is_err());
        assert!(contribution_from_text(&format!("{list}\nexecutable = 'x.exe'"), tray).is_err());
        assert!(contribution_from_text(&format!("{list}\nmax-width = 100"), tray).is_err());

        let apps = Id::parse("labelled-icons@wisp").unwrap();
        let labelled = "id = 'labelled-icons@wisp'\napi = '0.1'\nextension = 'dock-apps'\npresentation = 'labelled'";
        assert_eq!(
            contribution_from_text(labelled, apps),
            Ok(Contribution::LabelledIcons { max_width: None })
        );
        assert_eq!(
            contribution_from_text(&format!("{labelled}\nmax-width = 140"), apps),
            Ok(Contribution::LabelledIcons { max_width: Some(140) })
        );
        assert!(contribution_from_text(&format!("{labelled}\nexecutable = 'x.exe'"), apps).is_err());
        assert!(contribution_from_text(&format!("{labelled}\nmax-width = -1"), apps).is_err());
    }
}
