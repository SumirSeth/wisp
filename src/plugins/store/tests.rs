use super::*;
use std::{
    fs::{self, OpenOptions},
    path::Path,
    process::Command,
};

const HASH: &str = "0123456789ABCDEF0123456789ABCDEF0123456789ABCDEF0123456789ABCDEF";
const SOURCE: &str = "https://example.invalid/releases";
const ID: &str = "media@wisp";
const MANIFEST: &[u8] = b"id = 'media@wisp'\napi = '0.1'\nextension = 'tray-flyout'\npresentation = 'list'\n";
const ASSET: &[u8] = b"package data";

fn header(id: &str) -> String {
    format!(
        "[[plugin]]\nid = '{id}'\nname = 'Media'\ndescription = 'Dock controls'\nauthor = 'Wisp'\nversion = '1.0'\napi = '{}'\n",
        wisp_plugin_api::API
    )
}

fn asset(name: &str, url: &str, hash: &str) -> String {
    format!("[[plugin.file]]\nname = '{name}'\nurl = '{url}'\nsha256 = '{hash}'\n")
}

fn entry(id: &str) -> String {
    format!(
        "{}{}",
        header(id),
        asset("plugin.toml", &format!("{SOURCE}/plugin.toml"), HASH)
    )
}

fn parse(entries: &str) -> Vec<Listing> {
    parse_index(format!("schema = 1\n{entries}").as_bytes()).unwrap()
}

fn ids(listings: &[Listing]) -> Vec<&str> {
    listings.iter().map(|listing| listing.id.as_str()).collect()
}

#[test]
fn index_accepts_optional_icons_and_keeps_listings_with_bad_icons() {
    let with_icon = |id, url, hash| format!("{}\n[plugin.icon]\nurl = '{url}'\nsha256 = '{hash}'\n", entry(id));
    let listings = parse(&format!(
        "{}{}{}{}",
        entry(ID),
        with_icon("valid@wisp", "https://example.invalid/icon.png", HASH),
        with_icon("http@wisp", "http://example.invalid/icon.png", HASH),
        with_icon("bad-hash@wisp", "https://example.invalid/icon.png", "abc"),
    ));
    assert_eq!(ids(&listings), [ID, "valid@wisp", "http@wisp", "bad-hash@wisp"]);
    assert_eq!(listings[0].icon, None);
    let icon = listings[1].icon.as_ref().unwrap();
    assert_eq!(icon.url, "https://example.invalid/icon.png");
    assert_eq!(icon.sha256, parse_hash(HASH).unwrap());
    assert_eq!(listings[1].files.len(), 1);
    assert!(listings[2..].iter().all(|listing| listing.icon.is_none()));
}

#[test]
fn store_icons_require_a_valid_digest_and_reuse_cached_content() {
    let data = tempfile::tempdir().unwrap();
    let png = include_bytes!("../../../tests/fixtures/plugins/media-icon.png");
    let mut source = IconSource {
        url: format!("{SOURCE}/icon.png"),
        sha256: download::sha256(png),
    };
    assert!(
        fetch_image_with(
            ImageKind::Icon,
            &source,
            data.path(),
            |_, _| Ok(b"wrong bytes".to_vec())
        )
        .is_none()
    );
    let icon = fetch_image_with(ImageKind::Icon, &source, data.path(), |url, max| {
        assert_eq!(url, source.url);
        assert_eq!(max, 64 * 1024);
        Ok(png.to_vec())
    })
    .unwrap();
    source.url = format!("{SOURCE}/mirror.png");
    let cached = fetch_image_with(ImageKind::Icon, &source, data.path(), |_, _| {
        panic!("same SHA-256 should hit the cache")
    })
    .unwrap();
    assert_eq!(icon.bgra, cached.bgra);

    let bad_image = b"matching digest but invalid PNG";
    source.sha256 = download::sha256(bad_image);
    assert!(fetch_image_with(ImageKind::Icon, &source, data.path(), |_, _| Ok(bad_image.to_vec())).is_none());
}

#[test]
fn index_parses_fields_and_derives_the_official_channel() {
    let official = entry(ID).replace(&format!("{SOURCE}/"), OFFICIAL_RELEASES);
    let other_author = official.replace("media@wisp", "media@other");
    let spoofed = entry("spoofed@wisp").replace(
        "version = '1.0'\n",
        "version = '1.0'\nchannel = 'official'\nhomepage = 'https://example.invalid'\n",
    );
    let mixed = format!(
        "{}{}",
        official.replace("media@wisp", "mixed@wisp"),
        asset("icon.png", &format!("{SOURCE}/icon.png"), HASH)
    );
    let entries = parse(&format!("{official}{other_author}{spoofed}{mixed}"));
    assert_eq!(ids(&entries), [ID, "media@other", "spoofed@wisp", "mixed@wisp"]);
    assert_eq!(entries[0].name, "Media");
    assert_eq!(entries[0].description, "Dock controls");
    assert_eq!(entries[0].author, "Wisp");
    assert_eq!(entries[0].version, "1.0");
    assert_eq!(entries[0].homepage, None);
    assert_eq!(entries[0].files[0].sha256[..8], [1, 35, 69, 103, 137, 171, 205, 239]);
    assert!(entries[0].compatible());
    assert_eq!(entries[2].homepage.as_deref(), Some("https://example.invalid"));
    assert_eq!(
        entries.iter().map(|listing| listing.channel).collect::<Vec<_>>(),
        [
            Channel::Official,
            Channel::Unofficial,
            Channel::Unofficial,
            Channel::Unofficial
        ]
    );
}

#[test]
fn invalid_listings_are_skipped_independently() {
    let good = entry(ID);
    let bad = entry("bad@wisp");
    let duplicate = asset("PLUGIN.toml", &format!("{SOURCE}/different"), HASH);
    let many = (0..MAX_FILES)
        .map(|n| asset(&format!("{n}.png"), &format!("{SOURCE}/{n}"), HASH))
        .collect::<String>();
    let long_name = "\u{e9}".repeat(21);
    let long_author = "\u{e9}".repeat(21);
    let long_description = "\u{e9}".repeat(61);
    for invalid in [
        bad.replace("bad@wisp", "../outside"),
        bad.replace("name = 'Media'", "name = 5"),
        bad.replace("name = 'Media'", &format!("name = '{long_name}'")),
        bad.replace(
            "description = 'Dock controls'",
            &format!("description = '{long_description}'"),
        ),
        bad.replace("author = 'Wisp'", &format!("author = '{long_author}'")),
        bad.replace("name = 'Media'", r#"name = "a\nb""#),
        bad.replace("description = 'Dock controls'", r#"description = "a\u2028b""#),
        bad.replace("author = 'Wisp'", r#"author = "a\rb""#),
        bad.replace("version = '1.0'\n", ""),
        header("bad@wisp"),
        format!("{bad}{many}"),
        format!("{bad}{duplicate}"),
        bad.replace("name = 'plugin.toml'", "name = 'PLUGIN.TOML'"),
        bad.replace("name = 'plugin.toml'", "name = 'nested/plugin.toml'"),
        format!("{bad}{}", asset("nul.png", &format!("{SOURCE}/x"), HASH)),
        bad.replace("https://", "http://"),
        bad.replace("https://", "file://"),
        bad.replace(&format!("{SOURCE}/plugin.toml"), "https://"),
        bad.replace(HASH, &HASH[..63]),
        bad.replace(HASH, &format!("+{}", &HASH[1..])),
        bad.replace(HASH, &format!("{}g", &HASH[..63])),
        bad.replace(HASH, &format!("{HASH}0")),
    ] {
        assert_eq!(ids(&parse(&format!("{invalid}{good}"))), [ID], "{invalid}");
    }
}

#[test]
fn index_accepts_boundary_fields_and_keeps_incompatible_entries() {
    let first = entry(ID)
        .replace("name = 'Media'", &format!("name = '{}'", "\u{e9}".repeat(20)))
        .replace("author = 'Wisp'", &format!("author = '{}'", "a".repeat(40)))
        .replace(
            "description = 'Dock controls'",
            &format!("description = '{}'", "d".repeat(120)),
        );
    let files = (1..MAX_FILES)
        .map(|n| asset(&format!("{n}.png"), &format!("{SOURCE}/{n}"), HASH))
        .collect::<String>();
    let incompatible = entry("old@wisp").replace(&format!("api = '{}'", wisp_plugin_api::API), "api = 'old'");
    let listings = parse(&format!("{first}{files}{incompatible}"));
    assert_eq!(ids(&listings), [ID, "old@wisp"]);
    assert_eq!(listings[0].files.len(), MAX_FILES);
    assert!(!listings[1].compatible());
}

#[test]
fn index_enforces_schema_list_count_and_byte_limit() {
    for invalid in [
        b"schema = 2".as_slice(),
        b"schema = '1'",
        b"",
        b"schema = 1\n[",
        b"\xff",
    ] {
        assert!(parse_index(invalid).is_err());
    }
    assert!(parse("").is_empty());
    let entries = (0..MAX_LISTINGS)
        .map(|n| entry(&format!("plugin-{n}@wisp")))
        .collect::<String>();
    assert_eq!(parse(&entries).len(), MAX_LISTINGS);
    assert!(parse_index(format!("schema = 1\n{entries}{}", entry(ID)).as_bytes()).is_err());

    let mut boundary = b"schema = 1\n#".to_vec();
    boundary.resize(MAX_INDEX_BYTES, b'a');
    assert!(parse_index(&boundary).unwrap().is_empty());
    boundary.push(b'a');
    assert!(parse_index(&boundary).is_err());
}

#[test]
fn file_names_exclude_windows_devices_paths_and_aliases() {
    for valid in [
        "plugin.toml",
        "Media.exe",
        "cover art.png",
        "COM10.png",
        ".theme",
        "\u{e9}.png",
    ] {
        assert!(valid_file_name(valid), "{valid}");
    }
    for invalid in [
        "",
        ".",
        "..",
        "a..b",
        "a.",
        "a ",
        "sub/file",
        r"sub\file",
        r"C:\a",
        "stream:data",
        "a?b",
        "a*b",
        "a|b",
        "a<b",
        "a>b",
        "a\"b",
        "a\nb",
        "nul.txt",
        "NuL .txt",
        "CON",
        "prn.png",
        "aux.png",
        "com1.exe",
        "lpt9.png",
        "LPT\u{b3}.png",
        "COM\u{b9}",
        "conin$",
        "CONOUT$.txt",
    ] {
        assert!(!valid_file_name(invalid), "{invalid}");
    }
    assert!(same_file_name("\u{e9}.PNG", "\u{c9}.png"));
    assert!(!same_file_name("media.exe", "media.png"));
}

#[test]
fn search_ranks_fields_and_requires_each_word() {
    let entries = [
        entry("description@other").replace("Dock controls", "Fast audio for a desk"),
        entry("author@other").replace("author = 'Wisp'", "author = 'Audio Lab'"),
        entry("fast-audio@other").replace("name = 'Media'", "name = 'Signal'"),
        entry("middle@other").replace("name = 'Media'", "name = 'Desk-Audio'"),
        entry("prefix@other").replace("name = 'Media'", "name = 'Audio Mixer'"),
        entry("official@wisp")
            .replace(&format!("{SOURCE}/"), OFFICIAL_RELEASES)
            .replace("name = 'Media'", "name = 'Zebra'"),
    ];
    let listings = parse(&entries.concat());
    let found = |query| {
        search(&listings, query)
            .into_iter()
            .map(|listing| listing.id.as_str())
            .collect::<Vec<_>>()
    };
    assert_eq!(
        found(" AuDiO "),
        [
            "prefix@other",
            "middle@other",
            "fast-audio@other",
            "author@other",
            "description@other"
        ]
    );
    assert_eq!(found("fast audio"), ["fast-audio@other", "description@other"]);
    assert_eq!(
        found("audio controls"),
        ["prefix@other", "middle@other", "fast-audio@other", "author@other"]
    );
    assert!(found("audio missing").is_empty());
    assert_eq!(
        found(" \t"),
        [
            "official@wisp",
            "prefix@other",
            "middle@other",
            "author@other",
            "description@other",
            "fast-audio@other"
        ]
    );
}

pub(super) fn install_listing(manifest: &[u8]) -> Listing {
    let mut listing = parse(&format!(
        "{}{}",
        entry(ID),
        asset("asset.dat", &format!("{SOURCE}/asset.dat"), HASH)
    ))
    .pop()
    .unwrap();
    listing.files[0].sha256 = download::sha256(manifest);
    listing.files[1].sha256 = download::sha256(ASSET);
    listing
}

fn install_fake(listing: &Listing, data: &Path, manifest: &[u8], asset: &[u8]) -> Result<(), String> {
    package::install_with(listing, data, |url, limit| {
        assert_eq!(limit, MAX_FILE_BYTES);
        match url.rsplit('/').next().unwrap() {
            "plugin.toml" => Ok(manifest.to_vec()),
            "asset.dat" => Ok(asset.to_vec()),
            url => panic!("Unexpected URL {url}"),
        }
    })
}

#[test]
fn install_moves_a_complete_package_and_preserves_an_existing_one() {
    let data = tempfile::tempdir().unwrap();
    let listing = install_listing(MANIFEST);
    install_fake(&listing, data.path(), MANIFEST, ASSET).unwrap();
    let root = data.path().join("plugins");
    let installed = root.join(ID);
    assert_eq!(fs::read(installed.join("plugin.toml")).unwrap(), MANIFEST);
    assert_eq!(fs::read(installed.join("asset.dat")).unwrap(), ASSET);
    assert_eq!(fs::read_dir(&root).unwrap().count(), 1);
    assert!(
        package::install_with(&listing, data.path(), |_, _| panic!(
            "Downloaded over an existing package"
        ))
        .is_err()
    );
    assert_eq!(fs::read(installed.join("asset.dat")).unwrap(), ASSET);
}

#[test]
fn unsuccessful_install_cleans_the_staging_directory() {
    let data = tempfile::tempdir().unwrap();
    let root = data.path().join("plugins");
    let listing = install_listing(MANIFEST);
    for (asset, expected) in [
        (b"wrong".as_slice(), "SHA-256"),
        (&vec![0; MAX_FILE_BYTES + 1], "exceeds"),
    ] {
        let error = install_fake(&listing, data.path(), MANIFEST, asset).unwrap_err();
        assert!(error.contains(expected), "{error}");
        assert_eq!(fs::read_dir(&root).unwrap().count(), 0);
    }
    let wrong_id = b"id = 'other@wisp'\napi = '0.1'\nextension = 'tray-flyout'\npresentation = 'list'\n";
    for manifest in [wrong_id.as_slice(), b"not valid TOML"] {
        assert!(install_fake(&install_listing(manifest), data.path(), manifest, ASSET).is_err());
        assert_eq!(fs::read_dir(&root).unwrap().count(), 0);
    }

    let mut incompatible = listing;
    incompatible.api = "old".into();
    assert!(
        package::install_with(&incompatible, data.path(), |_, _| panic!(
            "Downloaded incompatible plugin"
        ))
        .is_err()
    );
    assert_eq!(fs::read_dir(root).unwrap().count(), 0);
}

#[test]
fn outdated_compares_the_file_set_and_hashes_case_insensitively() {
    let data = tempfile::tempdir().unwrap();
    let mut listing = install_listing(MANIFEST);
    assert!(!outdated(&listing, data.path()).unwrap());
    install_fake(&listing, data.path(), MANIFEST, ASSET).unwrap();
    let installed = data.path().join("plugins").join(ID);
    listing.files[1].name = "ASSET.DAT".into();
    assert!(!outdated(&listing, data.path()).unwrap());

    let asset = installed.join("asset.dat");
    fs::write(&asset, b"changed").unwrap();
    assert!(outdated(&listing, data.path()).unwrap());
    fs::remove_file(&asset).unwrap();
    assert!(outdated(&listing, data.path()).unwrap());

    fs::write(&asset, ASSET).unwrap();
    OpenOptions::new()
        .write(true)
        .open(&asset)
        .unwrap()
        .set_len(MAX_FILE_BYTES as u64 + 1)
        .unwrap();
    assert!(outdated(&listing, data.path()).unwrap());
    fs::write(&asset, ASSET).unwrap();
    fs::write(installed.join("extra.dat"), b"extra").unwrap();
    assert!(outdated(&listing, data.path()).unwrap());

    listing.api = "incompatible".into();
    assert!(!outdated(&listing, data.path()).unwrap());
}

fn manifest_at(version: &str) -> Vec<u8> {
    format!("{}version = '{version}'\n", std::str::from_utf8(MANIFEST).unwrap()).into_bytes()
}

#[test]
fn outdated_prefers_manifest_version_when_present() {
    let data = tempfile::tempdir().unwrap();
    let mut listing = install_listing(MANIFEST);
    listing.version = "0.1.0".into();
    install_fake(&listing, data.path(), MANIFEST, ASSET).unwrap();
    let installed = data.path().join("plugins").join(ID);
    let manifest = installed.join("plugin.toml");
    fs::write(installed.join("asset.dat"), b"local build").unwrap();
    assert!(outdated(&listing, data.path()).unwrap());
    for (version, expected) in [("0.2.0", false), ("0.1", false), ("0.0.9", true)] {
        fs::write(&manifest, manifest_at(version)).unwrap();
        assert_eq!(outdated(&listing, data.path()).unwrap(), expected, "{version}");
    }
    listing.version = "unparseable".into();
    assert!(!outdated(&listing, data.path()).unwrap());
}

#[test]
fn update_checks_the_advertised_and_downloaded_versions() {
    let data = tempfile::tempdir().unwrap();
    let local = manifest_at("0.2.0");
    let installed = data.path().join("plugins").join(ID).join("plugin.toml");
    install_fake(&install_listing(&local), data.path(), &local, ASSET).unwrap();

    let older = manifest_at("0.1.0");
    let mut listing = install_listing(&older);
    listing.version = "0.1.0".into();
    assert!(package::update_with(&listing, data.path(), |_, _| panic!("tried to download a downgrade")).is_err());

    listing.version = "0.3.0".into();
    let error = package::update_with(&listing, data.path(), |url, _| {
        Ok(if url.ends_with("plugin.toml") { &older } else { ASSET }.to_vec())
    })
    .unwrap_err();
    assert!(error.contains("does not match"));
    assert_eq!(fs::read(&installed).unwrap(), local);

    let current = manifest_at("0.3.0");
    listing.files[0].sha256 = download::sha256(&current);
    let concurrent = manifest_at("0.4.0");
    let error = package::update_with(&listing, data.path(), |url, _| {
        if url.ends_with("plugin.toml") {
            fs::write(&installed, &concurrent).unwrap();
            Ok(current.clone())
        } else {
            Ok(ASSET.to_vec())
        }
    })
    .unwrap_err();
    assert!(error.contains("does not offer a newer version"));
    assert_eq!(fs::read(&installed).unwrap(), concurrent);

    fs::write(&installed, local).unwrap();
    package::update_with(&listing, data.path(), |url, _| {
        Ok(if url.ends_with("plugin.toml") { &current } else { ASSET }.to_vec())
    })
    .unwrap();
    assert_eq!(fs::read(&installed).unwrap(), current);
}

#[test]
fn update_keeps_config_and_replaces_the_complete_package_after_verification() {
    let data = tempfile::tempdir().unwrap();
    let root = data.path().join("plugins");
    let installed = root.join(ID);
    fs::create_dir_all(&installed).unwrap();
    fs::write(installed.join("plugin.toml"), MANIFEST).unwrap();
    fs::write(installed.join("old.dat"), b"old package").unwrap();
    let config = b"[plugins]\n'media@wisp' = false\n[plugin-settings.'media@wisp']\nshow = true\n";
    fs::write(data.path().join("config.toml"), config).unwrap();
    let listing = install_listing(MANIFEST);
    let note = manifest::create_plugin_data(data.path(), listing.id)
        .unwrap()
        .join("note.txt");
    fs::write(&note, "keep this note").unwrap();

    let error = package::update_with(&listing, data.path(), |url, _| {
        if url.ends_with("plugin.toml") {
            Ok(MANIFEST.to_vec())
        } else {
            Err("Offline.".into())
        }
    })
    .unwrap_err();
    assert!(error.contains("Offline."));
    assert_eq!(fs::read(installed.join("old.dat")).unwrap(), b"old package");
    assert_eq!(fs::read_dir(&root).unwrap().count(), 1);

    package::update_with(&listing, data.path(), |url, _| {
        assert_eq!(fs::read(installed.join("old.dat")).unwrap(), b"old package");
        Ok(if url.ends_with("plugin.toml") { MANIFEST } else { ASSET }.to_vec())
    })
    .unwrap();
    assert!(!outdated(&listing, data.path()).unwrap());
    assert_eq!(fs::read(installed.join("asset.dat")).unwrap(), ASSET);
    assert_eq!(fs::read_dir(&root).unwrap().count(), 1);
    assert_eq!(fs::read(data.path().join("config.toml")).unwrap(), config);
    assert_eq!(fs::read_to_string(note).unwrap(), "keep this note");
}

/// A built package on disk, offered as the store would offer it.
pub(in crate::plugins) struct LocalPackage {
    listing: Listing,
    files: std::collections::BTreeMap<String, Vec<u8>>,
}

impl LocalPackage {
    pub(in crate::plugins) fn read(folder: &Path, version: &str) -> Self {
        let id = folder.file_name().unwrap().to_str().unwrap();
        let mut files = std::collections::BTreeMap::new();
        for file in fs::read_dir(folder).unwrap() {
            let path = file.unwrap().path();
            let name = path.file_name().unwrap().to_str().unwrap().to_owned();
            let mut bytes = fs::read(&path).unwrap();
            if name == "plugin.toml" {
                let mut manifest: toml_edit::DocumentMut = String::from_utf8(bytes).unwrap().parse().unwrap();
                manifest["version"] = toml_edit::value(version);
                bytes = manifest.to_string().into_bytes();
            }
            files.insert(format!("{SOURCE}/{name}"), bytes);
        }
        let mut entry = header(id).replace("version = '1.0'", &format!("version = '{version}'"));
        for (url, bytes) in &files {
            let hash: String = download::sha256(bytes).iter().map(|b| format!("{b:02x}")).collect();
            entry += &asset(url.rsplit('/').next().unwrap(), url, &hash);
        }
        Self {
            listing: parse(&entry).remove(0),
            files,
        }
    }

    pub(in crate::plugins) fn id(&self) -> Id {
        self.listing.id
    }

    pub(in crate::plugins) fn install(&self, data: &Path) -> Result<(), String> {
        package::install_with(&self.listing, data, |url, _| Ok(self.files[url].clone()))
    }

    pub(in crate::plugins) fn update(&self, data: &Path) -> Result<(), String> {
        package::update_with(&self.listing, data, |url, _| Ok(self.files[url].clone()))
    }

    /// Loses the connection after the first file.
    pub(in crate::plugins) fn update_offline(&self, data: &Path) -> Result<(), String> {
        let mut first = true;
        package::update_with(&self.listing, data, |url, _| {
            if std::mem::take(&mut first) {
                Ok(self.files[url].clone())
            } else {
                Err("offline".into())
            }
        })
    }

    pub(in crate::plugins) fn install_offline(&self, data: &Path) -> Result<(), String> {
        package::install_with(&self.listing, data, |_, _| Err("offline".into()))
    }
}

pub(in crate::plugins) fn update_running_fixture(
    id: Id,
    data: &Path,
    during_download: impl FnOnce(),
) -> Result<(), String> {
    let manifest = format!(
        "id = '{}'\napi = '0.1'\nextension = 'tray-flyout'\npresentation = 'list'\n",
        id.as_str()
    );
    let mut listing = parse(&entry(id.as_str())).remove(0);
    listing.files[0].sha256 = download::sha256(manifest.as_bytes());
    let mut during_download = Some(during_download);
    package::update_with(&listing, data, |_, _| {
        during_download.take().unwrap()();
        Ok(manifest.as_bytes().to_vec())
    })
}

#[test]
fn uninstall_removes_a_package_with_read_only_files() {
    let data = tempfile::tempdir().unwrap();
    let listing = install_listing(MANIFEST);
    install_fake(&listing, data.path(), MANIFEST, ASSET).unwrap();
    let root = data.path().join("plugins");
    let asset = root.join(ID).join("asset.dat");
    let mut permissions = fs::metadata(&asset).unwrap().permissions();
    permissions.set_readonly(true);
    fs::set_permissions(&asset, permissions).unwrap();
    uninstall(listing.id, data.path()).unwrap();
    assert_eq!(fs::read_dir(root).unwrap().count(), 0);
}

fn junction(link: &Path, target: &Path) {
    let output = Command::new("cmd.exe")
        .args(["/d", "/c", "mklink", "/J"])
        .arg(link)
        .arg(target)
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
}

#[test]
fn plugin_data_rejects_junctions_at_both_levels() {
    let data = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    let id = Id::parse(ID).unwrap();
    let storage = data.path().join(manifest::PLUGIN_DATA);
    junction(&storage, outside.path());
    assert!(manifest::create_plugin_data(data.path(), id).is_err());
    assert!(!outside.path().join(ID).exists());

    fs::remove_dir(&storage).unwrap();
    fs::create_dir(&storage).unwrap();
    junction(&storage.join(ID), outside.path());
    assert!(manifest::create_plugin_data(data.path(), id).is_err());
}

#[test]
fn uninstall_removes_plugin_data_without_following_junctions() {
    let data = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    let listing = install_listing(MANIFEST);
    install_fake(&listing, data.path(), MANIFEST, ASSET).unwrap();
    let storage = manifest::create_plugin_data(data.path(), listing.id).unwrap();
    assert_eq!(
        storage,
        fs::canonicalize(data.path())
            .unwrap()
            .join(manifest::PLUGIN_DATA)
            .join(ID)
    );
    fs::write(storage.join("notes.txt"), "my notes").unwrap();
    let other = manifest::create_plugin_data(data.path(), Id::parse("other@wisp").unwrap()).unwrap();
    let sentinel = outside.path().join("keep.txt");
    fs::write(&sentinel, "keep").unwrap();
    junction(&storage.join("outside"), outside.path());
    uninstall(listing.id, data.path()).unwrap();
    assert!(!storage.exists());
    assert!(other.is_dir());
    assert_eq!(fs::read_to_string(sentinel).unwrap(), "keep");
}

#[test]
fn data_left_in_use_is_cleared_before_a_reinstall_starts() {
    use std::os::windows::fs::OpenOptionsExt;
    let data = tempfile::tempdir().unwrap();
    let listing = install_listing(MANIFEST);
    install_fake(&listing, data.path(), MANIFEST, ASSET).unwrap();
    let storage = manifest::create_plugin_data(data.path(), listing.id).unwrap();
    fs::write(storage.join("notes.txt"), "old").unwrap();
    // Another program holds the file open without delete sharing.
    let held = fs::OpenOptions::new()
        .read(true)
        .share_mode(windows::Win32::Storage::FileSystem::FILE_SHARE_READ.0)
        .open(storage.join("notes.txt"))
        .unwrap();
    uninstall(listing.id, data.path()).unwrap();
    assert!(storage.join(".wisp-removed").is_file());
    drop(held);
    install_fake(&listing, data.path(), MANIFEST, ASSET).unwrap();
    super::clear_removed_data(data.path(), listing.id).unwrap();
    assert!(!storage.exists());
    // Without a marker, data is the plugin's and stays.
    let storage = manifest::create_plugin_data(data.path(), listing.id).unwrap();
    fs::write(storage.join("notes.txt"), "new").unwrap();
    super::clear_removed_data(data.path(), listing.id).unwrap();
    assert_eq!(fs::read_to_string(storage.join("notes.txt")).unwrap(), "new");
}

#[test]
fn uninstall_refuses_a_redirected_root_and_unlinks_junctions_inside_it() {
    let data = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    let id = Id::parse(ID).unwrap();
    let outside_package = outside.path().join(ID);
    fs::create_dir(&outside_package).unwrap();
    let sentinel = outside_package.join("keep.txt");
    fs::write(&sentinel, "keep").unwrap();

    let root = data.path().join("plugins");
    junction(&root, outside.path());
    assert!(uninstall(id, data.path()).is_err());
    assert!(sentinel.is_file());
    fs::remove_dir(&root).unwrap();
    fs::create_dir(&root).unwrap();

    let package = root.join(ID);
    junction(&package, &outside_package);
    uninstall(id, data.path()).unwrap();
    assert!(sentinel.is_file());
    assert!(!package.exists());

    fs::create_dir(&package).unwrap();
    junction(&package.join("nested"), &outside_package);
    uninstall(id, data.path()).unwrap();
    assert!(sentinel.is_file());
    assert!(!package.exists());
}

#[test]
fn uninstall_requires_the_exact_id_and_a_directory() {
    let data = tempfile::tempdir().unwrap();
    let root = data.path().join("plugins");
    fs::create_dir(&root).unwrap();
    let wrong_case = root.join(ID.to_uppercase());
    fs::create_dir(&wrong_case).unwrap();
    let id = Id::parse(ID).unwrap();
    assert!(uninstall(id, data.path()).is_err());
    assert!(wrong_case.is_dir());
    fs::remove_dir(&wrong_case).unwrap();

    let file = root.join(ID);
    fs::write(&file, "keep").unwrap();
    assert!(uninstall(id, data.path()).is_err());
    assert_eq!(fs::read_to_string(file).unwrap(), "keep");
    assert!(Id::parse("../outside@wisp").is_none());
}

#[test]
fn the_last_index_stands_in_when_the_connection_drops() {
    let data = tempfile::tempdir().unwrap();
    let offline = || Err("offline".to_string());
    assert!(fetch_with(data.path(), offline).is_err());
    // One dropped connection is not the end of a first visit.
    let calls = std::cell::Cell::new(0);
    let live = || {
        calls.set(calls.get() + 1);
        match calls.get() {
            1 => Err("dropped".to_string()),
            _ => Ok(format!("schema = 1\n{}", entry(ID)).into_bytes()),
        }
    };
    assert_eq!(ids(&fetch_with(data.path(), live).unwrap()), [ID]);
    assert_eq!(ids(&fetch_with(data.path(), offline).unwrap()), [ID]);
}

#[test]
fn a_later_listing_cannot_replace_an_id() {
    let later = entry(ID).replace("name = 'Media'", "name = 'Impostor'");
    let entries = parse(&format!("{}{later}", entry(ID)));
    assert_eq!(ids(&entries), [ID]);
    assert_eq!(entries[0].name, "Media");
}

/// Reads the real index, then installs and removes a manifest-only package
/// from a pinned commit of the public plugins repo. Run with
/// `cargo test live_store -- --ignored`.
#[test]
#[ignore = "uses the network"]
fn live_store_reads_the_index_and_installs_a_real_package() {
    let cache = tempfile::tempdir().unwrap();
    fetch(cache.path()).expect("the public index should load");
    let url = "https://raw.githubusercontent.com/SumirSeth/wisp-plugins/69f03f5/plugins/tray-list/plugin.toml";
    let index = format!(
        "schema = 1\n[[plugin]]\nid = 'tray-list@wisp'\nname = 'Tray List'\ndescription = 'List'\n\
         author = 'Wisp'\nversion = '0.1.0'\napi = '{}'\n[[plugin.file]]\nname = 'plugin.toml'\n\
         url = '{url}'\nsha256 = '4611b276f1a650ecd10a7e4be65f78251452279c783ac39a2b5f17be995a9030'\n",
        wisp_plugin_api::API
    );
    let listing = parse_index(index.as_bytes()).unwrap().remove(0);
    assert_eq!(listing.channel, Channel::Unofficial);
    let data = tempfile::tempdir().unwrap();
    install(&listing, data.path()).unwrap();
    let package = data.path().join("plugins/tray-list@wisp");
    assert!(package.join("plugin.toml").is_file());
    assert!(
        install(&listing, data.path()).is_err(),
        "a second install must not replace the first"
    );
    uninstall(listing.id, data.path()).unwrap();
    assert!(!package.exists());
}
