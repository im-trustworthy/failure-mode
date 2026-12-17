//! Creates FailureMode's own folders and files so that only the owner can read them.
//!
//! The hook, the wrappers and `failuremode pause` can all run before the companion has ever
//! started, so they cannot rely on it to make the data folder private.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::Path;

/// Creates `dir` and any missing parents. On Unix the folders created here are `0700`.
pub fn create_private_dir_all(dir: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        fs::DirBuilder::new().recursive(true).mode(0o700).create(dir)
    }
    #[cfg(not(unix))]
    {
        fs::create_dir_all(dir)
    }
}

/// Opens `path` for appending, creating it `0600` on Unix when it does not exist yet.
pub fn open_private_append(path: &Path) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options.create(true).append(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options.open(path)
}

/// Writes `bytes` to `path`, replacing what was there. A file created here is `0600` on Unix.
pub fn write_private(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let mut options = OpenOptions::new();
    options.create(true).write(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(path)?;
    file.write_all(bytes)?;
    file.flush()
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn mode(path: &Path) -> u32 {
        fs::metadata(path).unwrap().permissions().mode() & 0o777
    }

    #[test]
    fn folders_and_files_made_here_are_for_the_owner_only() {
        let root = std::env::temp_dir().join(format!("fm-private-fs-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let nested = root.join("data").join("undelivered");
        create_private_dir_all(&nested).unwrap();
        assert_eq!(mode(&root.join("data")), 0o700);
        assert_eq!(mode(&nested), 0o700);

        let written = nested.join("run.json");
        write_private(&written, b"{}").unwrap();
        assert_eq!(mode(&written), 0o600);

        let appended = nested.join("session.jsonl");
        open_private_append(&appended).unwrap().write_all(b"{}\n").unwrap();
        assert_eq!(mode(&appended), 0o600);

        fs::remove_dir_all(&root).unwrap();
    }
}
