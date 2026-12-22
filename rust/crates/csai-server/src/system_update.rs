use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::{Value, json};
use tokio::process::Command;

pub const PREVIOUS_BINARY_SUFFIX: &str = ".previous";
pub const PREVIOUS_METADATA_SUFFIX: &str = ".previous.json";
pub const ROLLED_BACK_SUFFIX: &str = ".rolled-back";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstallReceipt {
    pub target: PathBuf,
    pub candidate: PathBuf,
    pub previous: Option<PathBuf>,
}

pub fn update_binary_target() -> Result<PathBuf, String> {
    if let Ok(configured) = std::env::var("CSAI_UPDATE_BINARY") {
        let configured = configured.trim();
        if !configured.is_empty() {
            return Ok(PathBuf::from(configured));
        }
    }
    std::env::current_exe()
        .map_err(|error| format!("failed to resolve current executable: {error}"))
}

pub fn previous_binary_path(target: &Path) -> PathBuf {
    with_suffix(target, PREVIOUS_BINARY_SUFFIX)
}

pub fn previous_metadata_path(target: &Path) -> PathBuf {
    with_suffix(target, PREVIOUS_METADATA_SUFFIX)
}

pub fn install_binary(candidate: &Path, target: &Path) -> Result<InstallReceipt, String> {
    if !candidate.is_file() {
        return Err(format!(
            "built binary does not exist: {}",
            candidate.display()
        ));
    }
    let parent = target
        .parent()
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    std::fs::create_dir_all(parent)
        .map_err(|error| format!("failed to create {}: {error}", parent.display()))?;

    let previous = if target.is_file() {
        let backup = previous_binary_path(target);
        copy_atomic(target, &backup)?;
        Some(backup)
    } else {
        None
    };
    let staged = with_suffix(target, &format!(".next-{}", uuid::Uuid::new_v4().simple()));
    copy_file(candidate, &staged)?;
    if let Err(error) = replace_staged(&staged, target, previous.as_deref()) {
        let _ = std::fs::remove_file(&staged);
        return Err(format!(
            "failed to replace {} with {}: {error}",
            target.display(),
            candidate.display()
        ));
    }
    Ok(InstallReceipt {
        target: target.to_path_buf(),
        candidate: candidate.to_path_buf(),
        previous,
    })
}

pub fn restore_previous_binary(target: &Path) -> Result<Option<PathBuf>, String> {
    let previous = previous_binary_path(target);
    if !previous.is_file() {
        return Ok(None);
    }
    if target.is_file() {
        copy_atomic(target, &with_suffix(target, ROLLED_BACK_SUFFIX))?;
    }
    let staged = with_suffix(
        target,
        &format!(".rollback-{}", uuid::Uuid::new_v4().simple()),
    );
    copy_file(&previous, &staged)?;
    replace_staged(&staged, target, Some(&previous))
        .map_err(|error| format!("failed to restore {}: {error}", target.display()))?;
    let _ = std::fs::remove_file(&previous);
    Ok(Some(target.to_path_buf()))
}

pub fn write_previous_metadata(target: &Path, metadata: &Value) -> Result<(), String> {
    let path = previous_metadata_path(target);
    let bytes = serde_json::to_vec_pretty(metadata)
        .map_err(|error| format!("failed to serialize update metadata: {error}"))?;
    crate::atomic_fs::write_atomic(&path, &bytes, false)
        .map_err(|error| format!("failed to publish {}: {error}", path.display()))
}

pub fn read_previous_metadata(target: &Path) -> Option<Value> {
    let bytes = std::fs::read(previous_metadata_path(target)).ok()?;
    serde_json::from_slice(&bytes).ok()
}

pub fn remove_previous_metadata(target: &Path) {
    let _ = std::fs::remove_file(previous_metadata_path(target));
}

pub async fn build_release_binary(repository_root: &Path) -> Result<(PathBuf, String), String> {
    let manifest = repository_root.join("rust").join("Cargo.toml");
    if !manifest.is_file() {
        return Err(format!(
            "Rust workspace manifest was not found: {}",
            manifest.display()
        ));
    }
    let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".into());
    let output = tokio::time::timeout(
        Duration::from_secs(30 * 60),
        Command::new(&cargo)
            .arg("build")
            .arg("--release")
            .arg("--manifest-path")
            .arg(&manifest)
            .arg("-p")
            .arg("csai-server")
            .env("CARGO_TERM_COLOR", "never")
            .output(),
    )
    .await
    .map_err(|_| "Rust release build timed out after 30 minutes".to_owned())?
    .map_err(|error| format!("failed to execute {cargo}: {error}"))?;
    let stdout = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    let stderr = String::from_utf8_lossy(&output.stderr).trim().to_owned();
    if !output.status.success() {
        return Err(format!(
            "Rust release build failed (status {}): {}",
            output.status,
            if stderr.is_empty() { &stdout } else { &stderr }
        ));
    }
    let binary_name = if cfg!(windows) {
        "csai-server.exe"
    } else {
        "csai-server"
    };
    let binary = repository_root
        .join("rust")
        .join("target")
        .join("release")
        .join(binary_name);
    if !binary.is_file() {
        return Err(format!(
            "cargo build completed but the binary was not found at {}",
            binary.display()
        ));
    }
    let summary = if stderr.is_empty() { stdout } else { stderr };
    Ok((binary, summary))
}

pub fn install_metadata(previous_commit: &str, applied_commit: &str, candidate: &Path) -> Value {
    json!({
        "previousCommit": previous_commit,
        "appliedCommit": applied_commit,
        "candidate": candidate.to_string_lossy(),
        "installedAt": chrono::Utc::now().to_rfc3339(),
    })
}

fn with_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut value: OsString = path.as_os_str().to_os_string();
    value.push(suffix);
    PathBuf::from(value)
}

fn copy_atomic(source: &Path, destination: &Path) -> Result<(), String> {
    let temporary = with_suffix(
        destination,
        &format!(".tmp-{}", uuid::Uuid::new_v4().simple()),
    );
    copy_file(source, &temporary)?;
    if cfg!(windows) && destination.exists() {
        std::fs::remove_file(destination).map_err(|error| {
            let _ = std::fs::remove_file(&temporary);
            format!(
                "failed to replace destination {}: {error}",
                destination.display()
            )
        })?;
    }
    std::fs::rename(&temporary, destination).map_err(|error| {
        let _ = std::fs::remove_file(&temporary);
        format!(
            "failed to publish {} from {}: {error}",
            destination.display(),
            source.display()
        )
    })
}

fn copy_file(source: &Path, destination: &Path) -> Result<(), String> {
    std::fs::copy(source, destination).map_err(|error| {
        format!(
            "failed to copy {} to {}: {error}",
            source.display(),
            destination.display()
        )
    })?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let permissions = std::fs::metadata(source)
            .map(|metadata| metadata.permissions().mode())
            .unwrap_or(0o755);
        std::fs::set_permissions(
            destination,
            std::fs::Permissions::from_mode(permissions | 0o700),
        )
        .map_err(|error| {
            format!(
                "failed to set executable permissions on {}: {error}",
                destination.display()
            )
        })?;
    }
    std::fs::File::open(destination)
        .and_then(|file| file.sync_all())
        .map_err(|error| {
            format!(
                "failed to flush {}: {error}",
                destination.display()
            )
        })?;
    Ok(())
}

fn replace_staged(
    staged: &Path,
    target: &Path,
    fallback: Option<&Path>,
) -> Result<(), std::io::Error> {
    if cfg!(windows) && target.exists() {
        std::fs::remove_file(target)?;
    }
    match std::fs::rename(staged, target) {
        Ok(()) => Ok(()),
        Err(error) => {
            if cfg!(windows)
                && let Some(fallback) = fallback
                && fallback.is_file()
            {
                let _ = copy_atomic(fallback, target);
            }
            Err(error)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn install_preserves_previous_binary_for_restore() {
        let directory = tempfile::tempdir().unwrap();
        let target = directory.path().join("csai-server");
        let candidate = directory.path().join("candidate");
        std::fs::write(&target, b"old-binary").unwrap();
        std::fs::write(&candidate, b"new-binary").unwrap();

        let receipt = install_binary(&candidate, &target).unwrap();
        assert!(receipt.previous.is_some());
        assert_eq!(std::fs::read(&target).unwrap(), b"new-binary");
        assert_eq!(
            std::fs::read(previous_binary_path(&target)).unwrap(),
            b"old-binary"
        );

        let restored = restore_previous_binary(&target).unwrap();
        assert_eq!(restored.as_deref(), Some(target.as_path()));
        assert_eq!(std::fs::read(&target).unwrap(), b"old-binary");
        assert!(!previous_binary_path(&target).exists());
        assert_eq!(
            std::fs::read(with_suffix(&target, ROLLED_BACK_SUFFIX)).unwrap(),
            b"new-binary"
        );
    }

    #[test]
    fn missing_candidate_does_not_touch_target() {
        let directory = tempfile::tempdir().unwrap();
        let target = directory.path().join("csai-server");
        std::fs::write(&target, b"old-binary").unwrap();
        assert!(install_binary(&directory.path().join("missing"), &target).is_err());
        assert_eq!(std::fs::read(&target).unwrap(), b"old-binary");
    }

    #[test]
    fn previous_metadata_round_trips() {
        let directory = tempfile::tempdir().unwrap();
        let target = directory.path().join("csai-server");
        let metadata = install_metadata("old-commit", "new-commit", Path::new("/tmp/new"));
        write_previous_metadata(&target, &metadata).unwrap();
        assert_eq!(read_previous_metadata(&target).unwrap(), metadata);
        remove_previous_metadata(&target);
        assert!(read_previous_metadata(&target).is_none());
    }
}
