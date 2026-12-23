//! The plugin store: the public index in SumirSeth/wisp-plugins, and
//! installing, updating, and removing packages from it.
//!
//! Every function that touches the network or disk blocks, so callers run it
//! on a worker thread.

use std::{fs, io::Write, path::Path};

use serde::Deserialize;
use windows::Win32::Globalization::{CSTR_EQUAL, CompareStringOrdinal};

use super::{Id, icon, manifest};
use crate::download;

mod package;

const MAX_INDEX_BYTES: usize = 1024 * 1024;
const MAX_LISTINGS: usize = 500;
const MAX_FILES: usize = 16;
const MAX_FILE_BYTES: usize = 32 * 1024 * 1024;
const OFFICIAL_RELEASES: &str = "https://github.com/SumirSeth/wisp-plugins/releases/download/";

/// Where the index is read from. Plain HTTPS, no sign-in.
pub(crate) const INDEX_URL: &str = "https://raw.githubusercontent.com/SumirSeth/wisp-plugins/main/index.toml";

/// Who stands behind a listing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Channel {
    /// Made by Wisp: the ID ends in `@wisp` and every file is downloaded from
    /// SumirSeth/wisp-plugins releases. Anything else is unofficial,
    /// whatever the index says.
    Official,
    /// Listed by its author. Wisp checks the files match the index, not what
    /// the plugin does.
    Unofficial,
}

/// One plugin in the index.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Listing {
    pub id: Id,
    pub name: String,
    pub description: String,
    pub author: String,
    pub version: String,
    pub channel: Channel,
    /// The plugin API version the package was built for. A listing whose
    /// API differs from `wisp_plugin_api::API` cannot be installed.
    pub api: String,
    pub homepage: Option<String>,
    pub icon: Option<IconSource>,
    pub preview: Option<IconSource>,
    files: Vec<File>,
}

impl Listing {
    pub fn compatible(&self) -> bool {
        self.api == wisp_plugin_api::API
    }
}

/// A file of a package, pinned by its SHA-256.
#[derive(Clone, Debug, PartialEq, Eq)]
struct File {
    /// A plain file name, such as `plugin.toml`; never a path.
    name: String,
    url: String,
    sha256: [u8; 32],
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct IconSource {
    pub url: String,
    pub sha256: [u8; 32],
}

pub(crate) fn fetch_icon(source: &IconSource, data: &Path) -> Option<crate::indexer::IconPixels> {
    fetch_image_with(ImageKind::Icon, source, data, download::get)
}

pub(crate) fn fetch_preview(source: &IconSource, data: &Path) -> Option<crate::indexer::IconPixels> {
    fetch_image_with(ImageKind::Preview, source, data, |url, limit| {
        if download::is_https_url(url) {
            return download::get(url, limit);
        }
        icon::read_bounded(Path::new(url), limit).map_err(|error| error.to_string())
    })
}

/// The picture inside an installed package. Its URL is a path, which the
/// index can't hold: every URL there must be HTTPS.
pub(super) fn installed_preview(path: &Path) -> Option<IconSource> {
    let bytes = icon::read_bounded(path, icon::PREVIEW_MAX_BYTES).ok()?;
    icon::is_preview(&bytes).then(|| IconSource {
        url: path.to_string_lossy().into_owned(),
        sha256: download::sha256(&bytes),
    })
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum ImageKind {
    Icon,
    Preview,
}

pub(crate) fn fetch_image_with(
    kind: ImageKind,
    source: &IconSource,
    data: &Path,
    get: impl FnOnce(&str, usize) -> Result<Vec<u8>, String>,
) -> Option<crate::indexer::IconPixels> {
    let (folder, slots, limit, decode_png): (_, _, _, fn(&[u8]) -> Option<_>) = match kind {
        ImageKind::Icon => ("icons", 256, icon::MAX_BYTES, icon::decode),
        ImageKind::Preview => ("previews", 64, icon::PREVIEW_MAX_BYTES, icon::decode_preview),
    };
    // One file per slot bounds each cache to 16 MiB. Check the full hash on every read.
    let dir = data.join("plugin-store-cache").join(folder);
    let path = dir.join(format!("{:02x}.png", usize::from(source.sha256[0]) % slots));
    let decode = |bytes: &[u8]| {
        (bytes.len() <= limit && download::sha256(bytes) == source.sha256)
            .then(|| decode_png(bytes))
            .flatten()
    };
    if let Some(pixels) = icon::read_bounded(&path, limit).ok().and_then(|bytes| decode(&bytes)) {
        return Some(pixels);
    }
    let bytes = get(&source.url, limit).ok()?;
    let pixels = decode(&bytes)?;
    // A cache write can fail without preventing these pixels from being shown.
    if fs::create_dir_all(&dir).is_ok()
        && let Ok(mut entry) = tempfile::NamedTempFile::new_in(&dir)
        && entry.write_all(&bytes).is_ok()
    {
        let _ = entry.persist(path);
    }
    Some(pixels)
}

/// Reads the index. Listings that fail validation are left out rather than
/// failing the whole index.
///
/// Without a connection it reads the last index that loaded. Every download
/// is checked against a hash, so an old index can't install a wrong file.
pub(crate) fn fetch(data: &Path) -> Result<Vec<Listing>, String> {
    fetch_with(data, || download::get(INDEX_URL, MAX_INDEX_BYTES))
}

fn fetch_with(data: &Path, get: impl Fn() -> Result<Vec<u8>, String>) -> Result<Vec<Listing>, String> {
    let dir = data.join("plugin-store-cache");
    let path = dir.join("index.toml");
    let load = || get().and_then(|bytes| Ok((parse_index(&bytes)?, bytes)));
    let (listings, bytes) = match load() {
        Ok(live) => live,
        Err(_) => match icon::read_bounded(&path, MAX_INDEX_BYTES).map(|bytes| parse_index(&bytes)) {
            Ok(Ok(last)) => return Ok(last),
            _ => load()?,
        },
    };
    if fs::create_dir_all(&dir).is_ok()
        && let Ok(mut entry) = tempfile::NamedTempFile::new_in(&dir)
        && entry.write_all(&bytes).is_ok()
    {
        let _ = entry.persist(path);
    }
    Ok(listings)
}

#[derive(Deserialize)]
struct Index {
    schema: u32,
    #[serde(default)]
    plugin: Vec<toml::Value>,
}

#[derive(Deserialize)]
struct IndexListing {
    id: String,
    name: String,
    description: String,
    author: String,
    version: String,
    api: String,
    homepage: Option<String>,
    icon: Option<toml::Value>,
    preview: Option<toml::Value>,
    file: Vec<IndexFile>,
}

#[derive(Deserialize)]
struct IndexFile {
    name: String,
    url: String,
    sha256: String,
}

#[derive(Deserialize)]
struct IndexImage {
    url: String,
    sha256: String,
}

impl IndexImage {
    fn validate(self) -> Option<IconSource> {
        download::is_https_url(&self.url).then_some(IconSource {
            url: self.url,
            sha256: parse_hash(&self.sha256)?,
        })
    }
}

fn parse_index(bytes: &[u8]) -> Result<Vec<Listing>, String> {
    if bytes.len() > MAX_INDEX_BYTES {
        return Err("The plugin index is too large.".into());
    }
    let text = std::str::from_utf8(bytes).map_err(|error| error.to_string())?;
    let index: Index = toml::from_str(text).map_err(|error| error.message().to_owned())?;
    if index.schema != 1 {
        return Err("Unsupported plugin index schema.".into());
    }
    if index.plugin.len() > MAX_LISTINGS {
        return Err("The plugin index has too many listings.".into());
    }
    // The first listing for an ID wins, so a later entry can't take its place.
    let mut seen = std::collections::HashSet::new();
    Ok(index
        .plugin
        .into_iter()
        .filter_map(|entry| entry.try_into::<IndexListing>().ok()?.validate())
        .filter(|listing| seen.insert(listing.id))
        .collect())
}

impl IndexListing {
    fn validate(self) -> Option<Listing> {
        let id = Id::parse(&self.id)?;
        for (value, limit) in [
            (&self.name, 40),
            (&self.description, 120),
            (&self.author, 40),
            (&self.version, 62),
        ] {
            if !manifest::valid_display_text(value, limit) {
                return None;
            }
        }
        if !(1..=MAX_FILES).contains(&self.file.len()) {
            return None;
        }
        let mut files: Vec<File> = Vec::with_capacity(self.file.len());
        for file in self.file {
            if !valid_file_name(&file.name)
                || files.iter().any(|other| same_file_name(&file.name, &other.name))
                || !download::is_https_url(&file.url)
            {
                return None;
            }
            files.push(File {
                name: file.name,
                url: file.url,
                sha256: parse_hash(&file.sha256)?,
            });
        }
        if !files.iter().any(|file| file.name == "plugin.toml") {
            return None;
        }
        let channel = if self.id.ends_with("@wisp") && files.iter().all(|file| file.url.starts_with(OFFICIAL_RELEASES))
        {
            Channel::Official
        } else {
            Channel::Unofficial
        };
        Some(Listing {
            id,
            name: self.name,
            description: self.description,
            author: self.author,
            version: self.version,
            channel,
            api: self.api,
            homepage: self.homepage,
            icon: self
                .icon
                .and_then(|icon| icon.try_into::<IndexImage>().ok()?.validate()),
            preview: self
                .preview
                .and_then(|preview| preview.try_into::<IndexImage>().ok()?.validate()),
            files,
        })
    }
}

fn parse_hash(hex: &str) -> Option<[u8; 32]> {
    if hex.len() != 64 || !hex.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return None;
    }
    let mut hash = [0; 32];
    for (i, byte) in hash.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&hex[2 * i..2 * i + 2], 16).ok()?;
    }
    Some(hash)
}

fn valid_file_name(name: &str) -> bool {
    if name.is_empty()
        || name.ends_with([' ', '.'])
        || name.contains("..")
        || name.chars().any(|c| c.is_control() || "<>:\"/\\|?*".contains(c))
    {
        return false;
    }
    let stem = name.split('.').next().unwrap_or_default().trim_end_matches(' ');
    let stem = stem.to_ascii_uppercase();
    !matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$")
        && !stem
            .strip_prefix("COM")
            .or_else(|| stem.strip_prefix("LPT"))
            .is_some_and(|suffix| {
                matches!(suffix.as_bytes(), [b'0'..=b'9']) || matches!(suffix, "\u{b9}" | "\u{b2}" | "\u{b3}")
            })
}

fn same_file_name(left: &str, right: &str) -> bool {
    let left: Vec<_> = left.encode_utf16().collect();
    let right: Vec<_> = right.encode_utf16().collect();
    unsafe { CompareStringOrdinal(&left, &right, true) == CSTR_EQUAL }
}

/// Listings matching `query` in name, ID, description or author, best first.
/// An empty query returns every listing: official before unofficial, then
/// by name.
pub(crate) fn search<'a>(listings: &'a [Listing], query: &str) -> Vec<&'a Listing> {
    let query = query.to_lowercase();
    let words: Vec<_> = query.split_whitespace().collect();
    let mut matches = Vec::new();
    for listing in listings {
        let name = listing.name.to_lowercase();
        let description = listing.description.to_lowercase();
        let author = listing.author.to_lowercase();
        let Some(mut ranks) = words
            .iter()
            .map(|word| rank(word, &name, listing.id.as_str(), &description, &author))
            .collect::<Option<Vec<_>>>()
        else {
            continue;
        };
        // Prefer the strongest weakest match when a query has several words.
        ranks.sort_unstable_by(|a, b| b.cmp(a));
        let unofficial = words.is_empty() && listing.channel == Channel::Unofficial;
        matches.push(((ranks, unofficial, name, listing.id), listing));
    }
    matches.sort_by(|(a, _), (b, _)| a.cmp(b));
    matches.into_iter().map(|(_, listing)| listing).collect()
}

fn rank(word: &str, name: &str, id: &str, description: &str, author: &str) -> Option<u8> {
    if name.starts_with(word) {
        Some(0)
    } else if name
        .split(|c: char| !c.is_alphanumeric())
        .any(|part| part.starts_with(word))
    {
        Some(1)
    } else if id.contains(word) {
        Some(2)
    } else if description.contains(word) || author.contains(word) {
        Some(3)
    } else {
        None
    }
}

/// Downloads every file, checks each against its SHA-256, and moves the
/// package into `<data>/plugins/<id>` in one step. Fails without leaving a
/// partial folder. Does not enable the plugin.
pub(crate) fn install(listing: &Listing, data: &Path) -> Result<(), String> {
    package::install_with(listing, data, download::get)
}

/// Checks the installed file names and hashes against a compatible listing.
pub(crate) fn outdated(listing: &Listing, data: &Path) -> Result<bool, String> {
    package::outdated(listing, data).map_err(|error| error.to_string())
}

/// Stages a verified replacement, stops the worker, and swaps packages.
/// The caller can then refresh the running host. Config is untouched.
pub(crate) fn update(listing: &Listing, data: &Path) -> Result<(), String> {
    package::update_with(listing, data, download::get)
}

/// Stops the plugin if it is running, waits for its process to exit, and
/// removes `<data>/plugins/<id>`, retrying briefly while its files are still
/// in use. The caller then drops the plugin's enable flag and settings from the config.
pub(crate) fn uninstall(id: Id, data: &Path) -> Result<(), String> {
    package::uninstall(id, data)
}

/// Deletes data an earlier uninstall could not, so a reinstalled plugin starts clean.
pub(crate) fn clear_removed_data(data: &Path, id: Id) -> Result<(), String> {
    package::clear_removed_data(data, id)
}

#[cfg(test)]
mod tests;
#[cfg(test)]
pub(super) use tests::LocalPackage;
#[cfg(test)]
pub(super) use tests::update_running_fixture;
