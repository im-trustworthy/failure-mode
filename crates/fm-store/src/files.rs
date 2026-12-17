//! File permissions for what FailureMode keeps on disk.
//!
//! The database and everything under `~/.failuremode` hold scrubbed traces, feedback and
//! settings. Only the account that runs FailureMode may read them: folders are created
//! `0700`, files `0600`, and anything found wider is narrowed when the store opens.

use std::io;
use std::path::{Path, PathBuf};

/// The name of FailureMode's own data folder. Only a folder with this name has everything
/// in it narrowed; a database kept elsewhere has just its own files narrowed.
const DATA_DIR_NAME: &str = ".failuremode";

/// How deep [`secure_data_dir`] and [`find_loose_permissions`] go below the data folder.
const MAX_DEPTH: usize = 4;

/// Creates `dir` and any missing parents. On Unix the folders created here are `0700`.
pub fn create_private_dir_all(dir: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        std::fs::DirBuilder::new().recursive(true).mode(0o700).create(dir)
    }
    #[cfg(not(unix))]
    {
        std::fs::create_dir_all(dir)
    }
}

/// Creates the database file `0600` if it does not exist yet, so SQLite never makes it with
/// the process umask (SQLite gives its `-wal` and `-shm` files the same mode as the database).
/// Then narrows the database files that already exist, and the data folder when the database
/// is in it.
pub(crate) fn make_database_private(path: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        if !path.exists() {
            std::fs::OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(false)
                .mode(0o600)
                .open(path)?;
        }
        for suffix in ["", "-wal", "-shm", "-journal"] {
            let mut name = path.as_os_str().to_owned();
            name.push(suffix);
            let _ = narrow(Path::new(&name));
        }
        if let Some(parent) = path.parent() {
            if parent.file_name().is_some_and(|name| name == DATA_DIR_NAME) {
                let _ = secure_data_dir(parent);
            }
        }
    }
    #[cfg(not(unix))]
    {
        let _ = path;
    }
    Ok(())
}

/// Narrows `dir` to `0700` and everything in it to `0700` (folders) or `0600` (files).
/// Symbolic links are left alone and not followed. Returns how many entries were changed.
pub fn secure_data_dir(dir: &Path) -> io::Result<usize> {
    let mut changed = 0usize;
    for entry in walk(dir) {
        if narrow(&entry)? {
            changed += 1;
        }
    }
    Ok(changed)
}

/// Every folder or file under `dir` (and `dir` itself) that anyone other than its owner can
/// read, write or enter, with its mode. Symbolic links are not followed. Empty when `dir` does
/// not exist, and always empty on systems without Unix permissions.
pub fn find_loose_permissions(dir: &Path) -> Vec<(PathBuf, u32)> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        walk(dir)
            .into_iter()
            .filter_map(|path| {
                let mode = std::fs::symlink_metadata(&path).ok()?.permissions().mode() & 0o777;
                (mode & 0o077 != 0).then_some((path, mode))
            })
            .collect()
    }
    #[cfg(not(unix))]
    {
        let _ = dir;
        Vec::new()
    }
}

/// `dir` and the folders and files below it, without following symbolic links.
fn walk(dir: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let Ok(meta) = std::fs::symlink_metadata(dir) else {
        return found;
    };
    if !meta.is_dir() {
        return found;
    }
    found.push(dir.to_path_buf());
    let mut stack = vec![(dir.to_path_buf(), 0usize)];
    while let Some((current, depth)) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&current) else {
            continue;
        };
        for entry in entries.flatten() {
            let Ok(kind) = entry.file_type() else { continue };
            let path = entry.path();
            if kind.is_dir() {
                found.push(path.clone());
                if depth + 1 < MAX_DEPTH {
                    stack.push((path, depth + 1));
                }
            } else if kind.is_file() {
                found.push(path);
            }
        }
    }
    found
}

/// Narrows one folder to `0700` or one file to `0600` when it is wider. Returns whether it
/// changed anything.
fn narrow(path: &Path) -> io::Result<bool> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let meta = match std::fs::symlink_metadata(path) {
            Ok(meta) => meta,
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(false),
            Err(err) => return Err(err),
        };
        if meta.file_type().is_symlink() {
            return Ok(false);
        }
        let mode = meta.permissions().mode() & 0o777;
        if mode & 0o077 == 0 {
            return Ok(false);
        }
        let wanted = if meta.is_dir() { 0o700 } else { 0o600 };
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(wanted))?;
        Ok(true)
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        Ok(false)
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn mode(path: &Path) -> u32 {
        std::fs::metadata(path).unwrap().permissions().mode() & 0o777
    }

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("fm-store-files-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    #[tokio::test]
    async fn a_new_database_and_its_folder_are_private() {
        let root = scratch("new");
        let data = root.join(DATA_DIR_NAME);
        let db = data.join("state.db");
        let store = crate::SqliteStore::connect(db.to_str().unwrap()).await.unwrap();
        drop(store);
        assert_eq!(mode(&data), 0o700);
        assert_eq!(mode(&db), 0o600);
        let wal = data.join("state.db-wal");
        if wal.exists() {
            assert_eq!(mode(&wal), 0o600);
        }
        assert!(find_loose_permissions(&data).is_empty());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn files_left_readable_by_an_older_version_are_narrowed_on_start() {
        let root = scratch("old");
        let data = root.join(DATA_DIR_NAME);
        let kept = data.join("undelivered");
        std::fs::create_dir_all(&kept).unwrap();
        std::fs::set_permissions(&data, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::set_permissions(&kept, std::fs::Permissions::from_mode(0o755)).unwrap();
        let run = kept.join("run.json");
        std::fs::write(&run, "{}").unwrap();
        std::fs::set_permissions(&run, std::fs::Permissions::from_mode(0o644)).unwrap();
        let db = data.join("state.db");
        std::fs::write(&db, "").unwrap();
        std::fs::set_permissions(&db, std::fs::Permissions::from_mode(0o644)).unwrap();

        let loose = find_loose_permissions(&data);
        assert_eq!(loose.len(), 4, "{loose:?}");

        let store = crate::SqliteStore::connect(db.to_str().unwrap()).await.unwrap();
        drop(store);
        assert_eq!(mode(&data), 0o700);
        assert_eq!(mode(&kept), 0o700);
        assert_eq!(mode(&run), 0o600);
        assert_eq!(mode(&db), 0o600);
        assert!(find_loose_permissions(&data).is_empty());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_folder_that_is_not_the_data_folder_is_left_as_it_is() {
        let root = scratch("elsewhere");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o755)).unwrap();
        let db = root.join("team.db");
        make_database_private(&db).unwrap();
        assert_eq!(mode(&db), 0o600);
        assert_eq!(mode(&root), 0o755);
        let _ = std::fs::remove_dir_all(&root);
    }
}
