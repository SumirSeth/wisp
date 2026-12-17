//! The plugin store: the public index in SumirSeth/wisp-plugins, and
//! installing and removing packages from it.
//!
//! This file is the contract between the store's backend and the Settings
//! page. Types and signatures are fixed; bodies are filled in by the backend.
//! Every function that touches the network or disk blocks, so callers run it
//! on a worker thread.

#![allow(dead_code, unused_variables)]

use std::path::Path;

use super::Id;

/// Where the index is read from. Plain HTTPS, no sign-in.
pub(crate) const INDEX_URL: &str =
    "https://raw.githubusercontent.com/SumirSeth/wisp-plugins/main/index.toml";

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

/// Reads the index. Listings that fail validation are left out rather than
/// failing the whole index.
pub(crate) fn fetch() -> Result<Vec<Listing>, String> {
    todo!()
}

/// Listings matching `query` in name, ID, description or author, best first.
/// An empty query returns every listing: official before unofficial, then
/// by name.
pub(crate) fn search<'a>(listings: &'a [Listing], query: &str) -> Vec<&'a Listing> {
    todo!()
}

/// Downloads every file, checks each against its SHA-256, and moves the
/// package into `<data>/plugins/<id>` in one step. Fails without leaving a
/// partial folder. Does not enable the plugin.
pub(crate) fn install(listing: &Listing, data: &Path) -> Result<(), String> {
    todo!()
}

/// Stops the plugin if it is running, waits for its process to exit, and
/// removes `<data>/plugins/<id>`, retrying briefly while its files are still
/// in use. The caller then drops the plugin's entry from the config.
pub(crate) fn uninstall(id: Id, data: &Path) -> Result<(), String> {
    todo!()
}
