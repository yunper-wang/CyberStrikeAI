use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use uuid::Uuid;

fn temporary_path(path: &Path) -> io::Result<PathBuf> {
    let parent = path.parent().filter(|parent| !parent.as_os_str().is_empty());
    let parent = parent.unwrap_or_else(|| Path::new("."));
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "path has no file name"))?;
    Ok(parent.join(format!(
        ".{name}.{}.tmp",
        Uuid::new_v4().simple()
    )))
}

pub fn write_atomic(path: &Path, contents: &[u8], private: bool) -> io::Result<()> {
    let temporary = temporary_path(path)?;
    let result = (|| {
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        if private {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options.open(&temporary)?;
        file.write_all(contents)?;
        file.sync_all()?;
        #[cfg(unix)]
        if private {
            use std::os::unix::fs::PermissionsExt;
            file.set_permissions(fs::Permissions::from_mode(0o600))?;
        }
        drop(file);
        fs::rename(&temporary, path)?;
        #[cfg(unix)]
        if let Some(parent) = path.parent()
            && let Ok(directory) = File::open(parent)
        {
            let _ = directory.sync_all();
        }
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    result
}

pub async fn write_atomic_async(
    path: PathBuf,
    contents: Vec<u8>,
    private: bool,
) -> io::Result<()> {
    tokio::task::spawn_blocking(move || write_atomic(&path, &contents, private))
        .await
        .map_err(|error| io::Error::other(format!("atomic write task failed: {error}")))?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn atomic_write_preserves_existing_file_until_rename() {
        let directory = tempfile::tempdir().expect("tempdir");
        let path = directory.path().join("settings.json");
        write_atomic(&path, b"old", true).expect("seed");
        write_atomic(&path, b"new", true).expect("replace");
        assert_eq!(fs::read(&path).expect("read"), b"new");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&path).expect("metadata").permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }
    }

    #[tokio::test]
    async fn async_atomic_write_replaces_existing_file() {
        let directory = tempfile::tempdir().expect("tempdir");
        let path = directory.path().join("artifact.bin");
        write_atomic_async(path.clone(), b"first".to_vec(), false)
            .await
            .expect("first");
        write_atomic_async(path.clone(), b"second".to_vec(), false)
            .await
            .expect("second");
        assert_eq!(fs::read(path).expect("read"), b"second");
    }
}
