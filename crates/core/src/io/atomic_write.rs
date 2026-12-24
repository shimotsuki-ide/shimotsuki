//! Read-only detection and atomic same-directory write with permission preservation.

use std::fs::{self, File, OpenOptions, Permissions};
use std::io::{self, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::Duration;

use crate::io::external_change::{check_unchanged, FileFingerprint};
use crate::io::{io_error_code, is_sharing_violation, FileIoError, IoErrorCode, IoStage};

static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

/// Why a write was rejected as read-only / locked.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "protocol", derive(serde::Serialize, serde::Deserialize, ts_rs::TS))]
pub enum ReadOnlyReason {
    /// Windows `FILE_ATTRIBUTE_READONLY` or Unix write permission bits.
    Attribute,
    /// ACL / permission denial on the write probe.
    AclOrLock,
    /// Exclusive lock held by another process (`ERROR_SHARING_VIOLATION`).
    FileLocked,
    /// Buffer was opened read-only.
    BufferReadOnly,
}

impl std::fmt::Display for ReadOnlyReason {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Attribute => f.write_str("FILE_ATTRIBUTE_READONLY"),
            Self::AclOrLock => f.write_str("ACL or permission denied"),
            Self::FileLocked => f.write_str("file locked by another process"),
            Self::BufferReadOnly => f.write_str("buffer opened read-only"),
        }
    }
}

/// Dual-layer read-only check: attribute/permission bits + write probe.
pub fn ensure_writable(path: &Path) -> Result<(), FileIoError> {
    let metadata = fs::metadata(path).map_err(|err| {
        FileIoError::from_io(
            path,
            IoStage::Metadata,
            io_error_code(&err),
            "failed to read file metadata",
            err,
        )
    })?;
    if metadata.permissions().readonly() {
        return Err(FileIoError::read_only(path, ReadOnlyReason::Attribute));
    }
    match OpenOptions::new().write(true).open(path) {
        Ok(_) => Ok(()),
        Err(err) if err.raw_os_error() == Some(32) => Err(FileIoError::from_io(
            path,
            IoStage::OpenWriteProbe,
            IoErrorCode::FileLocked,
            "file is locked by another process",
            err,
        )),
        Err(err) => Err(FileIoError::from_io(
            path,
            IoStage::OpenWriteProbe,
            IoErrorCode::PermissionDenied,
            "write permission probe failed",
            err,
        )),
    }
}

/// RAII cleanup guard for the temporary file; disarmed only after rename succeeds.
struct TempFileGuard {
    path: Option<PathBuf>,
}

impl TempFileGuard {
    fn new(path: PathBuf) -> Self {
        Self { path: Some(path) }
    }

    fn disarm(&mut self) {
        self.path = None;
    }
}

impl Drop for TempFileGuard {
    fn drop(&mut self) {
        if let Some(path) = &self.path {
            let _ = fs::remove_file(path);
        }
    }
}

/// Same-directory atomic writer: temp -> write -> flush/fsync -> permissions -> rename.
pub struct AtomicFileWriter {
    path: PathBuf,
    expected_fingerprint: FileFingerprint,
    #[cfg(test)]
    inject_rename_failure: bool,
}

impl AtomicFileWriter {
    pub fn new(path: impl Into<PathBuf>, expected_fingerprint: FileFingerprint) -> Self {
        Self {
            path: path.into(),
            expected_fingerprint,
            #[cfg(test)]
            inject_rename_failure: false,
        }
    }

    #[cfg(test)]
    pub(crate) fn with_injected_rename_failure(mut self) -> Self {
        self.inject_rename_failure = true;
        self
    }

    fn should_inject_rename_failure(&self) -> bool {
        #[cfg(test)]
        {
            self.inject_rename_failure
        }
        #[cfg(not(test))]
        {
            false
        }
    }

    pub fn write<F>(&self, write_content: F) -> Result<FileFingerprint, FileIoError>
    where
        F: FnOnce(&mut dyn Write) -> io::Result<()>,
    {
        let path = self.path.as_path();
        // 1. Re-check read-only right before any temporary file is created.
        ensure_writable(path)?;
        // 2. Strong external-change check against the expected on-disk fingerprint.
        if !check_unchanged(path, &self.expected_fingerprint).map_err(|err| {
            FileIoError::new(
                path,
                IoStage::ExternalChange,
                err.code(),
                "failed to verify external changes before save",
            )
        })? {
            return Err(FileIoError::new(
                path,
                IoStage::ExternalChange,
                IoErrorCode::ExternalChange,
                "file was modified externally since it was loaded or saved",
            ));
        }
        // 3. Read original permissions.
        let permissions: Permissions = fs::metadata(path)
            .map_err(|err| {
                FileIoError::from_io(
                    path,
                    IoStage::Metadata,
                    io_error_code(&err),
                    "failed to read original permissions",
                    err,
                )
            })?
            .permissions();
        // 4. Create unique temp file in the target's directory.
        let (mut file, temp_path) = create_temp_file(path)?;
        let mut guard = TempFileGuard::new(temp_path.clone());
        // 5. Chunked write + flush + fsync.
        {
            let mut writer = BufWriter::new(&mut file);
            write_content(&mut writer).map_err(|err| {
                FileIoError::from_io(
                    path,
                    IoStage::Write,
                    io_error_code(&err),
                    "failed to write content to temporary file",
                    err,
                )
            })?;
            writer.flush().map_err(|err| {
                FileIoError::from_io(
                    path,
                    IoStage::Write,
                    io_error_code(&err),
                    "failed to flush temporary file",
                    err,
                )
            })?;
        }
        file.sync_all().map_err(|err| {
            FileIoError::from_io(
                path,
                IoStage::Sync,
                io_error_code(&err),
                "failed to fsync temporary file",
                err,
            )
        })?;
        // 6. Preserve original permission bits.
        file.set_permissions(permissions).map_err(|err| {
            FileIoError::from_io(
                path,
                IoStage::SetPermissions,
                io_error_code(&err),
                "failed to set permissions on temporary file",
                err,
            )
        })?;
        drop(file);
        // 7. Rename over target (never delete target first).
        rename_with_retry(&temp_path, path, self.should_inject_rename_failure())?;
        guard.disarm();
        // 8. Best-effort parent directory fsync on Unix.
        #[cfg(unix)]
        if let Some(parent) = path.parent() {
            if let Ok(dir) = File::open(parent) {
                let _ = dir.sync_all();
            }
        }
        // 9. Return fresh fingerprint of the saved file.
        FileFingerprint::from_file(path)
    }
}

/// Convenience entry point matching design.md signature.
pub fn write_atomic<F>(
    path: &Path,
    expected_fingerprint: &FileFingerprint,
    write_content: F,
) -> Result<FileFingerprint, FileIoError>
where
    F: FnOnce(&mut dyn Write) -> io::Result<()>,
{
    AtomicFileWriter::new(path, expected_fingerprint.clone()).write(write_content)
}

fn create_temp_file(target: &Path) -> Result<(File, PathBuf), FileIoError> {
    let parent = target.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or_else(|| Path::new("."));
    let file_name = target.file_name().and_then(|n| n.to_str()).unwrap_or("file");
    let pid = std::process::id();
    for _ in 0..32 {
        let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let temp_path = parent.join(format!(".{file_name}.shimotsuki-{pid}-{seq}.tmp"));
        match OpenOptions::new().write(true).create_new(true).open(&temp_path) {
            Ok(file) => return Ok((file, temp_path)),
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(err) => {
                return Err(FileIoError::from_io(
                    target,
                    IoStage::CreateTemp,
                    io_error_code(&err),
                    "failed to create temporary file in target directory",
                    err,
                ))
            }
        }
    }
    Err(FileIoError::new(
        target,
        IoStage::CreateTemp,
        IoErrorCode::Io,
        "exhausted temporary file name attempts",
    ))
}

fn rename_with_retry(
    temp: &Path,
    target: &Path,
    inject_failure: bool,
) -> Result<(), FileIoError> {
    let _ = inject_failure; // consumed only under #[cfg(test)]
    let mut last_err = None;
    for attempt in 0..3 {
        #[cfg(test)]
        if inject_failure {
            return Err(FileIoError::from_io(
                target,
                IoStage::Rename,
                IoErrorCode::FileLocked,
                "injected rename sharing violation",
                io::Error::from_raw_os_error(32),
            ));
        }
        match fs::rename(temp, target) {
            Ok(()) => return Ok(()),
            Err(err) => {
                let retryable = attempt < 2 && is_sharing_violation(&err);
                last_err = Some(err);
                if retryable {
                    thread::sleep(Duration::from_millis(20));
                    continue;
                }
                break;
            }
        }
    }
    let err = last_err.expect("rename failed without error");
    let code = if is_sharing_violation(&err) {
        IoErrorCode::FileLocked
    } else {
        io_error_code(&err)
    };
    Err(FileIoError::from_io(
        target,
        IoStage::Rename,
        code,
        "failed to atomically replace target file",
        err,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::io::CoreEvent;
    use crate::test_support::{set_readonly, TestDir};

    fn make_file(dir: &TestDir, name: &str, bytes: &[u8]) -> PathBuf {
        let path = dir.file(name);
        fs::write(&path, bytes).expect("write fixture");
        path
    }

    #[test]
    fn atomic_write_replaces_content_and_preserves_permissions() {
        let dir = TestDir::new("atomic-ok");
        let path = make_file(&dir, "sample.txt", b"old content");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&path, fs::Permissions::from_mode(0o751)).unwrap();
        }
        let fp = FileFingerprint::from_file(&path).unwrap();
        let new_fp = write_atomic(&path, &fp, |w| w.write_all(b"new content")).unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"new content");
        assert_ne!(fp, new_fp);
        assert_eq!(dir.tmp_count(), 0);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o751);
        }
    }

    #[test]
    fn write_failure_cleans_temp_and_keeps_target() {
        let dir = TestDir::new("atomic-write-err");
        let path = make_file(&dir, "sample.txt", b"unchanged");
        let fp = FileFingerprint::from_file(&path).unwrap();
        let err = write_atomic(&path, &fp, |w| {
            w.write_all(b"partial")?;
            Err(io::Error::other("injected write failure"))
        })
        .unwrap_err();
        assert_eq!(err.stage(), IoStage::Write);
        assert_eq!(fs::read(&path).unwrap(), b"unchanged");
        assert_eq!(dir.tmp_count(), 0);
    }

    #[test]
    fn rename_failure_cleans_temp_and_keeps_target() {
        let dir = TestDir::new("atomic-rename-err");
        let target = make_file(&dir, "target.txt", b"original");
        let fp = FileFingerprint::from_file(&target).unwrap();
        let err = AtomicFileWriter::new(&target, fp)
            .with_injected_rename_failure()
            .write(|w| w.write_all(b"payload"))
            .unwrap_err();
        assert_eq!(err.stage(), IoStage::Rename);
        assert_eq!(err.code(), IoErrorCode::FileLocked);
        assert_eq!(fs::read(&target).unwrap(), b"original");
        assert_eq!(dir.tmp_count(), 0);
    }

    #[test]
    fn readonly_file_rejected_before_temp_creation() {
        let dir = TestDir::new("atomic-ro");
        let path = make_file(&dir, "ro.txt", b"protected");
        set_readonly(&path, true);
        let fp = FileFingerprint::from_file(&path).unwrap();
        let err = write_atomic(&path, &fp, |w| w.write_all(b"hacked")).unwrap_err();
        assert_eq!(err.code(), IoErrorCode::ReadOnly);
        assert_eq!(err.to_event(), CoreEvent::ReadOnlyWriteRejected {
            path: path.clone(),
            reason: ReadOnlyReason::Attribute,
        });
        assert_eq!(fs::read(&path).unwrap(), b"protected");
        assert_eq!(dir.tmp_count(), 0);
        set_readonly(&path, false);
    }

    #[test]
    fn external_change_blocks_write() {
        let dir = TestDir::new("atomic-ext");
        let path = make_file(&dir, "ext.txt", b"v1");
        let fp = FileFingerprint::from_file(&path).unwrap();
        fs::write(&path, b"v2-external").unwrap();
        let err = write_atomic(&path, &fp, |w| w.write_all(b"v3")).unwrap_err();
        assert_eq!(err.stage(), IoStage::ExternalChange);
        assert_eq!(err.code(), IoErrorCode::ExternalChange);
        assert_eq!(fs::read(&path).unwrap(), b"v2-external");
        assert_eq!(dir.tmp_count(), 0);
    }
}
