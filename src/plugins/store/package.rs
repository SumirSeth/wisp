use std::{
    fs::{self, OpenOptions},
    io::{self, Read, Write},
    os::windows::{
        fs::{MetadataExt, OpenOptionsExt},
        io::AsRawHandle,
    },
    path::Path,
    thread,
    time::{Duration, Instant},
};

use windows::{
    Win32::{
        Foundation::{ERROR_LOCK_VIOLATION, ERROR_SHARING_VIOLATION, HANDLE},
        Storage::FileSystem::{
            DELETE, FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_REPARSE_POINT, FILE_DISPOSITION_FLAG_DELETE,
            FILE_DISPOSITION_FLAG_IGNORE_READONLY_ATTRIBUTE, FILE_DISPOSITION_FLAG_POSIX_SEMANTICS,
            FILE_DISPOSITION_INFO_EX, FILE_DISPOSITION_INFO_EX_FLAGS, FILE_FLAG_BACKUP_SEMANTICS,
            FILE_FLAG_OPEN_REPARSE_POINT, FILE_GENERIC_READ, FILE_LIST_DIRECTORY, FILE_READ_ATTRIBUTES,
            FILE_SHARE_READ, FILE_SHARE_WRITE, FileDispositionInfoEx, MOVE_FILE_FLAGS, MoveFileExW,
            SetFileInformationByHandle,
        },
    },
    core::HSTRING,
};

use super::{Id, Listing, MAX_FILE_BYTES, download, manifest, same_file_name};
use crate::plugins::supervisor;

pub(super) fn outdated(listing: &Listing, data: &Path) -> io::Result<bool> {
    if !listing.compatible() {
        return Ok(false);
    }
    let Some(data) = existing(fs::canonicalize(data))? else {
        return Ok(false);
    };
    let root = data.join("plugins");
    let Some(_root_guard) = existing(open_plugins_root(&root, FILE_SHARE_READ.0))? else {
        return Ok(false);
    };
    let package = root.join(listing.id.as_str());
    let Some(_package_guard) = existing(open_plugins_root(&package, FILE_SHARE_READ.0))? else {
        return Ok(false);
    };
    if let Some(installed) = version_in(&package)? {
        return Ok(manifest::version_number(&listing.version).is_some_and(|version| version > installed));
    }

    let mut matched = 0u32;
    for entry in fs::read_dir(&package)? {
        let entry = entry?;
        let name = entry.file_name();
        let Some(i) = name
            .to_str()
            .and_then(|name| listing.files.iter().position(|file| same_file_name(&file.name, name)))
        else {
            return Ok(true);
        };
        let bit = 1 << i;
        if matched & bit != 0 {
            return Ok(true);
        }
        let file = open_without_following(&entry.path(), FILE_GENERIC_READ.0, FILE_SHARE_READ.0)?;
        let metadata = file.metadata()?;
        if metadata.file_attributes() & (FILE_ATTRIBUTE_DIRECTORY.0 | FILE_ATTRIBUTE_REPARSE_POINT.0) != 0
            || metadata.len() > MAX_FILE_BYTES as u64
        {
            return Ok(true);
        }
        let mut bytes = Vec::new();
        file.take(MAX_FILE_BYTES as u64).read_to_end(&mut bytes)?;
        if download::sha256(&bytes) != listing.files[i].sha256 {
            return Ok(true);
        }
        matched |= bit;
    }
    Ok(matched.count_ones() as usize != listing.files.len())
}

fn version_in(package: &Path) -> io::Result<Option<[u64; 3]>> {
    let Some(file) = existing(open_without_following(
        &package.join("plugin.toml"),
        FILE_GENERIC_READ.0,
        FILE_SHARE_READ.0,
    ))?
    else {
        return Ok(None);
    };
    if file.metadata()?.file_attributes() & (FILE_ATTRIBUTE_DIRECTORY.0 | FILE_ATTRIBUTE_REPARSE_POINT.0) != 0 {
        return Err(io::Error::other("The plugin manifest must be a regular file."));
    }
    manifest::read_version(file).map_err(io::Error::other)
}

fn newer_version(listing: &Listing, installed: [u64; 3]) -> io::Result<[u64; 3]> {
    manifest::version_number(&listing.version)
        .filter(|&version| version > installed)
        .ok_or_else(|| io::Error::other("The store does not offer a newer version of this plugin."))
}

fn existing<T>(result: io::Result<T>) -> io::Result<Option<T>> {
    match result {
        Ok(value) => Ok(Some(value)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

pub(super) fn install_with(
    listing: &Listing,
    data: &Path,
    fetch_bytes: impl FnMut(&str, usize) -> Result<Vec<u8>, String>,
) -> Result<(), String> {
    if !listing.compatible() {
        return Err("This plugin needs a different Wisp version.".into());
    }
    let root = manifest::create_plugins_dir(data)?;
    // Windows opens the destination's parent for writing during the move.
    let _root_guard =
        open_plugins_root(&root, FILE_SHARE_READ.0 | FILE_SHARE_WRITE.0).map_err(|error| error.to_string())?;
    let destination = root.join(listing.id.as_str());
    match fs::symlink_metadata(&destination) {
        Ok(_) => return Err("A folder for this plugin already exists.".into()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.to_string()),
    }
    let (stage, _) = stage_package(listing, &root, fetch_bytes)?;
    // Without MOVEFILE_REPLACE_EXISTING, another install can safely win this race.
    move_package(stage.path(), &destination).map_err(|error| error.to_string())?;
    let _ = stage.keep();
    Ok(())
}

fn stage_package(
    listing: &Listing,
    root: &Path,
    mut fetch_bytes: impl FnMut(&str, usize) -> Result<Vec<u8>, String>,
) -> Result<(tempfile::TempDir, Option<[u64; 3]>), String> {
    let stage = tempfile::Builder::new()
        .prefix(".install-")
        .tempdir_in(root)
        .map_err(|error| error.to_string())?;
    for file in &listing.files {
        let bytes = fetch_bytes(&file.url, MAX_FILE_BYTES)
            .map_err(|error| format!("Could not download {}: {error}", file.name))?;
        if bytes.len() > MAX_FILE_BYTES {
            return Err(format!("{} exceeds {MAX_FILE_BYTES} bytes.", file.name));
        }
        if download::sha256(&bytes) != file.sha256 {
            return Err(format!("The SHA-256 of {} does not match the index.", file.name));
        }
        OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(stage.path().join(&file.name))
            .and_then(|mut handle| handle.write_all(&bytes))
            .map_err(|error| format!("Could not write {}: {error}", file.name))?;
    }
    let version = manifest::validate_for_install(&stage.path().join("plugin.toml"), listing.id)?;
    Ok((stage, version))
}

pub(super) fn update_with(
    listing: &Listing,
    data: &Path,
    fetch_bytes: impl FnMut(&str, usize) -> Result<Vec<u8>, String>,
) -> Result<(), String> {
    if !listing.compatible() {
        return Err("This plugin needs a different Wisp version.".into());
    }
    let root = manifest::plugins_dir(data)?;
    let _root_guard =
        open_plugins_root(&root, FILE_SHARE_READ.0 | FILE_SHARE_WRITE.0).map_err(|error| error.to_string())?;
    let destination = root.join(listing.id.as_str());
    let offered = {
        let _package_guard = open_plugins_root(&destination, FILE_SHARE_READ.0).map_err(|error| error.to_string())?;
        version_in(&destination)
            .and_then(|installed| installed.map(|installed| newer_version(listing, installed)).transpose())
            .map_err(|error| error.to_string())?
    };
    let (stage, staged_version) = stage_package(listing, &root, fetch_bytes)?;
    if let Some(offered) = offered {
        check_staged_version(staged_version, offered).map_err(|error| error.to_string())?;
    }
    supervisor::remove_with_worker_stopped(&destination, || {
        // Keep the recovery copy under a unique sibling so neither the host
        // nor a concurrent install can mistake it for an installed package.
        let backup = tempfile::Builder::new()
            .prefix(".update-")
            .tempdir_in(&root)
            .map_err(|error| error.to_string())?;
        let previous = backup.path().to_owned();
        backup.close().map_err(|error| error.to_string())?;
        move_previous(&root, listing.id, &destination, &previous).map_err(|error| error.to_string())?;
        promote_package(listing, stage.path(), staged_version, &destination, &previous)?;
        let _ = stage.keep();
        Ok(())
    })
}

fn move_previous(root: &Path, id: Id, destination: &Path, previous: &Path) -> io::Result<()> {
    retry_sharing(|| {
        let guard = open_plugins_root(destination, FILE_SHARE_READ.0)?;
        check_package_name(root, id)?;
        drop(guard);
        move_package(destination, previous)
    })
}

fn check_staged_version(staged_version: Option<[u64; 3]>, offered: [u64; 3]) -> io::Result<()> {
    if staged_version != Some(offered) {
        return Err(io::Error::other(
            "The downloaded plugin version does not match the store listing.",
        ));
    }
    Ok(())
}

fn promote_package(
    listing: &Listing,
    stage: &Path,
    staged_version: Option<[u64; 3]>,
    destination: &Path,
    previous: &Path,
) -> Result<(), String> {
    // Open the old tree for deletion before committing to the swap. A locked
    // entry leaves the recovery copy intact, so we can restore it.
    let promote = || {
        // Check the displaced package itself in case it changed while the download was running.
        if let Some(installed) = version_in(previous)? {
            check_staged_version(staged_version, newer_version(listing, installed)?)?;
        }
        let entries = retry_sharing(|| {
            let mut entries = Vec::new();
            entries_for_removal(previous, &mut entries)?;
            Ok(entries)
        })?;
        move_package(stage, destination)?;
        // The new package is in place. Disposing of the old files is irreversible.
        for entry in entries {
            if let Err(error) = retry_sharing(|| delete_entry(&entry)) {
                eprintln!("Could not clean up plugin backup {}: {error}", previous.display());
            }
        }
        Ok::<(), io::Error>(())
    };
    if let Err(error) = promote() {
        retry_sharing(|| move_package(previous, destination)).map_err(|restore| {
            format!(
                "Could not update plugin: {error}. Could not restore {}: {restore}",
                previous.display()
            )
        })?;
        return Err(format!("Could not update plugin: {error}"));
    }
    Ok(())
}

fn move_package(source: &Path, destination: &Path) -> io::Result<()> {
    let source = HSTRING::from(source.as_os_str());
    let destination = HSTRING::from(destination.as_os_str());
    unsafe { MoveFileExW(&source, &destination, MOVE_FILE_FLAGS(0)) }.map_err(io::Error::from)
}

pub(super) fn uninstall(id: Id, data: &Path) -> Result<(), String> {
    let root = manifest::plugins_dir(data)?;
    let package = root.join(id.as_str());
    supervisor::remove_with_worker_stopped(&package, || {
        retry_sharing(|| {
            let _root_guard = open_plugins_root(&root, FILE_SHARE_READ.0)?;
            remove_package(&root, id, &package)
        })
        .map_err(|error| format!("Could not remove {}: {error}", id.as_str()))?;

        // Keep the worker stopped until both directories have been handled.
        // The package is gone either way; data still in use is marked so a
        // later install starts clean instead of inheriting it.
        let _ = remove_data(&root.with_file_name(manifest::PLUGIN_DATA), id);
        Ok(())
    })
}

/// Left in a data folder that uninstall could not fully delete.
const REMOVED_MARKER: &str = ".wisp-removed";

/// Deletes `<storage>/<id>`. On failure, marks what is left as removed.
fn remove_data(storage: &Path, id: Id) -> io::Result<()> {
    let folder = storage.join(id.as_str());
    let result = retry_sharing(|| {
        let _storage_guard = open_plugins_root(storage, FILE_SHARE_READ.0)?;
        remove_package(storage, id, &folder)
    });
    match result {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => {
            // Only write into a real directory, never through a junction.
            let real = fs::symlink_metadata(&folder)
                .is_ok_and(|meta| meta.is_dir() && meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 == 0);
            if real {
                let _ = fs::write(folder.join(REMOVED_MARKER), b"");
            }
            Err(error)
        }
        ok => ok,
    }
}

/// Finishes an uninstall that left data behind, before the plugin starts again.
pub(super) fn clear_removed_data(data: &Path, id: Id) -> Result<(), String> {
    let storage = manifest::plugins_dir(data)?.with_file_name(manifest::PLUGIN_DATA);
    if !fs::symlink_metadata(storage.join(id.as_str()).join(REMOVED_MARKER)).is_ok_and(|meta| meta.is_file()) {
        return Ok(());
    }
    remove_data(&storage, id).map_err(|error| format!("Could not clear old data for {}: {error}", id.as_str()))
}

fn retry_sharing<T>(mut action: impl FnMut() -> io::Result<T>) -> io::Result<T> {
    let deadline = Instant::now() + Duration::from_secs(1);
    loop {
        match action() {
            Err(error) if sharing_violation(&error) && Instant::now() < deadline => {
                thread::sleep(Duration::from_millis(50));
            }
            result => return result,
        }
    }
}

fn sharing_violation(error: &io::Error) -> bool {
    error
        .raw_os_error()
        .is_some_and(|code| code == ERROR_SHARING_VIOLATION.0 as i32 || code == ERROR_LOCK_VIOLATION.0 as i32)
}

fn open_plugins_root(path: &Path, share: u32) -> io::Result<fs::File> {
    // Attribute-only access does not enforce the share mode.
    let root = open_without_following(path, FILE_LIST_DIRECTORY.0 | FILE_READ_ATTRIBUTES.0, share)?;
    let attributes = root.metadata()?.file_attributes();
    if attributes & FILE_ATTRIBUTE_DIRECTORY.0 == 0 || attributes & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0 {
        return Err(io::Error::other("The plugins folder must be a regular directory."));
    }
    Ok(root)
}

fn open_without_following(path: &Path, access: u32, share: u32) -> io::Result<fs::File> {
    OpenOptions::new()
        .access_mode(access)
        .share_mode(share)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0 | FILE_FLAG_BACKUP_SEMANTICS.0)
        .open(path)
}

fn open_for_removal(path: &Path) -> io::Result<fs::File> {
    // Withhold write and delete sharing during removal to keep the entry
    // pinned and prevent it from becoming a reparse point during traversal.
    open_without_following(path, FILE_READ_ATTRIBUTES.0 | DELETE.0, FILE_SHARE_READ.0)
}

fn remove_package(root: &Path, id: Id, path: &Path) -> io::Result<()> {
    let package = open_for_removal(path)?;
    // A case-insensitive path lookup can open a differently named entry. Check
    // the actual child name while the handle prevents renaming that entry.
    if package.metadata()?.file_attributes() & FILE_ATTRIBUTE_DIRECTORY.0 == 0 {
        return Err(io::Error::other("The plugin path must be a directory."));
    }
    check_package_name(root, id)?;
    remove_entry(path, package)
}

fn check_package_name(root: &Path, id: Id) -> io::Result<()> {
    for entry in fs::read_dir(root)? {
        if entry?.file_name() == id.as_str() {
            return Ok(());
        }
    }
    Err(io::Error::other("The plugin folder must exactly match its ID."))
}

fn entries_for_removal(path: &Path, entries: &mut Vec<fs::File>) -> io::Result<()> {
    let entry = open_for_removal(path)?;
    if can_traverse(&entry)? {
        for child in fs::read_dir(path)? {
            entries_for_removal(&child?.path(), entries)?;
        }
    }
    entries.push(entry);
    Ok(())
}

fn can_traverse(entry: &fs::File) -> io::Result<bool> {
    let attributes = entry.metadata()?.file_attributes();
    Ok(attributes & FILE_ATTRIBUTE_DIRECTORY.0 != 0 && attributes & FILE_ATTRIBUTE_REPARSE_POINT.0 == 0)
}

fn remove_entry(path: &Path, entry: fs::File) -> io::Result<()> {
    if !can_traverse(&entry)? {
        return delete_entry(&entry);
    }
    // Plugin data can be deeply nested. Keep ancestors pinned while walking
    // the tree without putting one call frame per directory on the stack.
    let mut directories = vec![(entry, fs::read_dir(path)?)];
    while let Some((_, children)) = directories.last_mut() {
        if let Some(child) = children.next() {
            let path = child?.path();
            let entry = open_for_removal(&path)?;
            if can_traverse(&entry)? {
                directories.push((entry, fs::read_dir(path)?));
            } else {
                delete_entry(&entry)?;
            }
        } else if let Some((directory, children)) = directories.pop() {
            drop(children);
            delete_entry(&directory)?;
        }
    }
    Ok(())
}

fn delete_entry(entry: &fs::File) -> io::Result<()> {
    // Delete by handle, including reparse points and read-only files. No
    // attributes are changed on a file that might also have other hard links.
    let disposition = FILE_DISPOSITION_INFO_EX {
        Flags: FILE_DISPOSITION_INFO_EX_FLAGS(
            FILE_DISPOSITION_FLAG_DELETE.0
                | FILE_DISPOSITION_FLAG_POSIX_SEMANTICS.0
                | FILE_DISPOSITION_FLAG_IGNORE_READONLY_ATTRIBUTE.0,
        ),
    };
    unsafe {
        SetFileInformationByHandle(
            HANDLE(entry.as_raw_handle()),
            FileDispositionInfoEx,
            (&raw const disposition).cast(),
            size_of::<FILE_DISPOSITION_INFO_EX>() as u32,
        )
    }
    .map_err(io::Error::from)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn update_restores_the_original_if_promotion_fails() {
        let data = tempfile::tempdir().unwrap();
        let root = manifest::create_plugins_dir(data.path()).unwrap();
        let old_manifest = b"id = 'media@wisp'\napi = '0.1'\nextension = 'tray-flyout'\npresentation = 'list'\n";
        let listing = super::super::tests::install_listing(old_manifest);
        let installed = root.join(listing.id.as_str());
        fs::create_dir(&installed).unwrap();
        fs::write(installed.join("plugin.toml"), old_manifest).unwrap();
        fs::write(installed.join("original.dat"), b"old data").unwrap();

        let mut stage_guard = None;
        let error = update_with(&listing, data.path(), |url, _| {
            if url.ends_with("plugin.toml") {
                let stage = fs::read_dir(&root)
                    .unwrap()
                    .map(|entry| entry.unwrap())
                    .find(|entry| entry.file_name().to_string_lossy().starts_with(".install-"))
                    .unwrap();
                stage_guard = Some(open_plugins_root(&stage.path(), FILE_SHARE_READ.0 | FILE_SHARE_WRITE.0).unwrap());
                Ok(old_manifest.to_vec())
            } else {
                Ok(b"package data".to_vec())
            }
        })
        .unwrap_err();
        drop(stage_guard);
        assert!(error.starts_with("Could not update plugin:"), "{error}");
        assert_eq!(fs::read(installed.join("plugin.toml")).unwrap(), old_manifest);
        assert_eq!(fs::read(installed.join("original.dat")).unwrap(), b"old data");
        assert!(!installed.join("asset.dat").exists());
        assert!(
            !fs::read_dir(root).unwrap().any(|entry| entry
                .unwrap()
                .file_name()
                .to_string_lossy()
                .starts_with(".update-"))
        );
    }

    #[test]
    fn the_plugins_root_cannot_be_renamed_during_traversal() {
        let data = tempfile::tempdir().unwrap();
        let root = data.path().join("plugins");
        let renamed = data.path().join("renamed");
        fs::create_dir(&root).unwrap();

        for share in [FILE_SHARE_READ.0, FILE_SHARE_READ.0 | FILE_SHARE_WRITE.0] {
            let _guard = open_plugins_root(&root, share).unwrap();
            assert!(fs::rename(&root, &renamed).is_err());
        }
        fs::rename(&root, &renamed).unwrap();
    }
}
