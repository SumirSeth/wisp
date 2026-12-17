use std::{
    fs::{self, OpenOptions},
    io::{self, Write},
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
            FILE_FLAG_OPEN_REPARSE_POINT, FILE_LIST_DIRECTORY, FILE_READ_ATTRIBUTES, FILE_SHARE_READ, FILE_SHARE_WRITE,
            FileDispositionInfoEx, MOVE_FILE_FLAGS, MoveFileExW, SetFileInformationByHandle,
        },
    },
    core::HSTRING,
};

use super::{Id, Listing, MAX_FILE_BYTES, download, manifest};
use crate::plugins::supervisor;

pub(super) fn install_with(
    listing: &Listing,
    data: &Path,
    mut fetch_bytes: impl FnMut(&str, usize) -> Result<Vec<u8>, String>,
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
    let stage = tempfile::Builder::new()
        .prefix(".install-")
        .tempdir_in(&root)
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
    manifest::validate_for_install(&stage.path().join("plugin.toml"), listing.id)?;

    // Without MOVEFILE_REPLACE_EXISTING, another install can safely win this race.
    let source = HSTRING::from(stage.path().as_os_str());
    let destination = HSTRING::from(destination.as_os_str());
    unsafe { MoveFileExW(&source, &destination, MOVE_FILE_FLAGS(0)) }.map_err(|error| error.to_string())?;
    let _ = stage.keep();
    Ok(())
}

pub(super) fn uninstall(id: Id, data: &Path) -> Result<(), String> {
    let root = manifest::plugins_dir(data)?;
    let package = root.join(id.as_str());
    supervisor::remove_with_worker_stopped(&package, || {
        let deadline = Instant::now() + Duration::from_secs(1);
        loop {
            let result =
                open_plugins_root(&root, FILE_SHARE_READ.0).and_then(|_root_guard| remove_package(&root, id, &package));
            match result {
                Ok(()) => return Ok(()),
                Err(error) if sharing_violation(&error) && Instant::now() < deadline => {
                    thread::sleep(Duration::from_millis(50));
                }
                Err(error) => return Err(format!("Could not remove {}: {error}", id.as_str())),
            }
        }
    })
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
    for entry in fs::read_dir(root)? {
        if entry?.file_name() == id.as_str() {
            return remove_entry(path, package);
        }
    }
    Err(io::Error::other("The plugin folder must exactly match its ID."))
}

fn remove_entry(path: &Path, entry: fs::File) -> io::Result<()> {
    let attributes = entry.metadata()?.file_attributes();
    if attributes & FILE_ATTRIBUTE_DIRECTORY.0 != 0 && attributes & FILE_ATTRIBUTE_REPARSE_POINT.0 == 0 {
        for child in fs::read_dir(path)? {
            let path = child?.path();
            remove_entry(&path, open_for_removal(&path)?)?;
        }
    }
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
