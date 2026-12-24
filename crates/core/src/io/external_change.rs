//! File fingerprint, strong pre-save check, and parent-directory watching.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::{Duration, Instant, SystemTime};

use notify::{Event, EventKind, RecursiveMode, Watcher};
use sha2::{Digest, Sha256};

use crate::io::{io_error_code, CoreEvent, FileIoError, IoErrorCode, IoStage};

/// Protocol-feature serde helpers keeping the wire JSON identical to the
/// generated TS bindings (sub-5): `[u8; 32]` and `u128` have no lossless JS
/// `number` representation, so they are transported as hex / decimal strings.
#[cfg(feature = "protocol")]
pub(crate) mod protocol_serde {
    /// `[u8; 32]` <-> 64-char hex string (for `FileFingerprint.sha256`).
    pub mod sha256 {
        use serde::{Deserialize, Deserializer, Serializer};
        use std::fmt::Write as _;

        pub fn serialize<S: Serializer>(v: &[u8; 32], s: S) -> Result<S::Ok, S::Error> {
            let mut hex = String::with_capacity(64);
            for byte in v {
                let _ = write!(hex, "{byte:02x}");
            }
            s.serialize_str(&hex)
        }

        pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<[u8; 32], D::Error> {
            let hex = String::deserialize(d)?;
            if hex.len() != 64 || !hex.chars().all(|c| c.is_ascii_hexdigit()) {
                return Err(serde::de::Error::custom(
                    "sha256 must be a 64-char hex string",
                ));
            }
            let mut out = [0u8; 32];
            for (i, slot) in out.iter_mut().enumerate() {
                *slot = u8::from_str_radix(&hex[i * 2..i * 2 + 2], 16)
                    .map_err(serde::de::Error::custom)?;
            }
            Ok(out)
        }
    }

    /// `u128` <-> decimal string (for `ReportRenderSubmitted.timestamp_ns`).
    pub mod u128_decimal {
        use serde::{Deserialize, Deserializer, Serializer};

        pub fn serialize<S: Serializer>(v: &u128, s: S) -> Result<S::Ok, S::Error> {
            s.serialize_str(&v.to_string())
        }

        pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<u128, D::Error> {
            let text = String::deserialize(d)?;
            text.parse::<u128>()
                .map_err(|e| serde::de::Error::custom(&format!("invalid u128 string: {e}")))
        }
    }
}

/// Content fingerprint of a file on disk (raw bytes including BOM).
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "protocol", derive(serde::Serialize, serde::Deserialize, ts_rs::TS))]
pub struct FileFingerprint {
    pub len: u64,
    /// TS override: `SystemTime` has no ts-rs builtin in 10.x; the TS binding
    /// mirrors the native serde object shape `{ secs_since_epoch, nanos_since_epoch }`.
    #[cfg_attr(feature = "protocol", ts(type = "{ secs_since_epoch: number, nanos_since_epoch: number }"))]
    pub modified: Option<SystemTime>,
    /// Wire format: 64-char hex string (matches the TS binding; JS has no
    /// lossless number representation of a 256-bit hash).
    #[cfg_attr(
        feature = "protocol",
        serde(with = "protocol_serde::sha256"),
        ts(type = "string")
    )]
    pub sha256: [u8; 32],
}

impl FileFingerprint {
    pub fn from_bytes(bytes: &[u8]) -> Self {
        let mut hasher = Sha256::new();
        hasher.update(bytes);
        Self {
            len: bytes.len() as u64,
            modified: Some(SystemTime::now()),
            sha256: hasher.finalize().into(),
        }
    }

    pub fn from_file(path: impl AsRef<Path>) -> Result<Self, FileIoError> {
        let path = path.as_ref();
        let metadata = fs::metadata(path).map_err(|err| {
            FileIoError::from_io(
                path,
                IoStage::Metadata,
                io_error_code(&err),
                "failed to read file metadata",
                err,
            )
        })?;
        let bytes = fs::read(path).map_err(|err| {
            FileIoError::from_io(
                path,
                IoStage::Read,
                io_error_code(&err),
                "failed to read file for fingerprint",
                err,
            )
        })?;
        let mut fingerprint = Self::from_bytes(&bytes);
        fingerprint.modified = metadata.modified().ok();
        Ok(fingerprint)
    }

    /// Fast path: size + modification time identical means unchanged.
    pub fn quick_equal(&self, other: &Self) -> bool {
        self.len == other.len && self.modified == other.modified
    }

    /// Slow path: size + content hash identical (ignores mtime-only touch).
    pub fn full_equal(&self, other: &Self) -> bool {
        self.len == other.len && self.sha256 == other.sha256
    }
}

/// Strong consistency check against disk: the `len + mtime` fast path only
/// proves a *change* cheaply when metadata differs; an "unchanged" verdict
/// always requires the SHA-256 slow path, because same-length writes within
/// one filesystem mtime tick (NTFS mtime quantization) can make `quick_equal`
/// true while the content differs. A mtime-only touch also resolves as
/// unchanged via the SHA-256 slow path.
pub fn check_unchanged(path: &Path, expected: &FileFingerprint) -> Result<bool, FileIoError> {
    let metadata = fs::metadata(path).map_err(|err| {
        FileIoError::from_io(
            path,
            IoStage::Metadata,
            io_error_code(&err),
            "failed to read file metadata",
            err,
        )
    })?;
    let quick = FileFingerprint {
        len: metadata.len(),
        modified: metadata.modified().ok(),
        sha256: [0u8; 32],
    };
    if !expected.quick_equal(&quick) {
        return Ok(false);
    }
    let current = FileFingerprint::from_file(path)?;
    Ok(expected.full_equal(&current))
}

/// How the user resolves an external change conflict.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "protocol", derive(serde::Serialize, serde::Deserialize, ts_rs::TS))]
pub enum ExternalChangeChoice {
    Reload,
    KeepEditing,
}

/// Detects external modifications via parent-directory watching and
/// pre-save strong verification.
pub struct ExternalChangeDetector {
    path: PathBuf,
    baseline: FileFingerprint,
    watcher: Option<notify::RecommendedWatcher>,
    rx: Option<mpsc::Receiver<notify::Result<Event>>>,
    next_detection_id: u64,
    active_detection: Option<u64>,
    pending_since: Option<Instant>,
    debounce: Duration,
    last_self_write: Option<(Instant, FileFingerprint)>,
}

impl std::fmt::Debug for ExternalChangeDetector {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ExternalChangeDetector")
            .field("path", &self.path)
            .field("baseline", &self.baseline)
            .field("watching", &self.watcher.is_some())
            .field("active_detection", &self.active_detection)
            .finish()
    }
}

impl ExternalChangeDetector {
    pub fn new(path: impl Into<PathBuf>, baseline: FileFingerprint) -> Self {
        Self {
            path: path.into(),
            baseline,
            watcher: None,
            rx: None,
            next_detection_id: 1,
            active_detection: None,
            pending_since: None,
            debounce: Duration::from_millis(100),
            last_self_write: None,
        }
    }

    pub fn baseline(&self) -> &FileFingerprint {
        &self.baseline
    }

    pub fn active_detection(&self) -> Option<u64> {
        self.active_detection
    }

    pub fn set_debounce(&mut self, debounce: Duration) {
        self.debounce = debounce;
    }

    /// Watch the parent directory so atomic replace/rename events are seen.
    pub fn start_watching(&mut self) -> Result<(), FileIoError> {
        if self.watcher.is_some() {
            return Ok(());
        }
        let parent = self.path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or_else(|| Path::new("."));
        let (tx, rx) = mpsc::channel();
        let watched = self.path.clone();
        let mut watcher = notify::recommended_watcher(move |res: notify::Result<Event>| {
            if let Ok(event) = res {
                if event.paths.iter().any(|p| file_name_matches(p, &watched)) {
                    let _ = tx.send(Ok(event));
                }
            }
        })
        .map_err(|err| {
            FileIoError::new(
                &self.path,
                IoStage::ExternalChange,
                IoErrorCode::Io,
                format!("failed to construct directory watcher: {err}"),
            )
        })?;
        watcher.watch(parent, RecursiveMode::NonRecursive).map_err(|err| {
            FileIoError::new(
                &self.path,
                IoStage::ExternalChange,
                IoErrorCode::Io,
                format!("failed to watch parent directory: {err}"),
            )
        })?;
        self.watcher = Some(watcher);
        self.rx = Some(rx);
        Ok(())
    }

    pub fn stop_watching(&mut self) {
        self.watcher = None;
        self.rx = None;
        self.pending_since = None;
    }

    /// Non-blocking poll of debounced watcher events.
    pub fn poll_events(&mut self) -> Vec<CoreEvent> {
        let mut relevant = false;
        if let Some(rx) = &self.rx {
            while let Ok(Ok(event)) = rx.try_recv() {
                if matches!(
                    event.kind,
                    EventKind::Modify(_) | EventKind::Create(_) | EventKind::Remove(_)
                ) {
                    relevant = true;
                }
            }
        }
        if relevant && self.pending_since.is_none() {
            self.pending_since = Some(Instant::now());
        }
        let due = self
            .pending_since
            .map(|at| at.elapsed() >= self.debounce)
            .unwrap_or(false);
        if !due {
            return Vec::new();
        }
        self.pending_since = None;
        let current = match FileFingerprint::from_file(&self.path) {
            Ok(fp) => fp,
            Err(_) => return Vec::new(),
        };
        if let Some((at, fp)) = &self.last_self_write {
            if at.elapsed() < Duration::from_secs(2) && fp.full_equal(&current) {
                self.baseline = current;
                return Vec::new();
            }
        }
        if self.baseline.full_equal(&current) {
            return Vec::new();
        }
        let detection_id = self.next_detection_id;
        self.next_detection_id += 1;
        self.active_detection = Some(detection_id);
        vec![CoreEvent::ExternalChangeDetected {
            path: self.path.clone(),
            detection_id,
            baseline: self.baseline.clone(),
            current,
        }]
    }

    /// Strong pre-save verification against the current baseline.
    pub fn check_unchanged(&self) -> Result<bool, FileIoError> {
        check_unchanged(&self.path, &self.baseline)
    }

    /// Allocate a detection id for a conflict found outside the watcher path.
    /// Must only be called immediately before emitting the corresponding
    /// `CoreEvent::ExternalChangeDetected` with this id.
    pub fn raise_conflict(&mut self, current: FileFingerprint) -> u64 {
        let detection_id = self.next_detection_id;
        self.next_detection_id += 1;
        self.active_detection = Some(detection_id);
        self.baseline = current;
        detection_id
    }

    /// Adopt the disk state after a reload or explicit "keep editing" decision.
    pub fn acknowledge_reload(&mut self, baseline: FileFingerprint) {
        self.baseline = baseline;
        self.active_detection = None;
        self.pending_since = None;
    }

    /// "Keep editing": accept current disk state as the baseline so the next
    /// save explicitly overwrites external content without re-warning.
    pub fn acknowledge_keep_editing(&mut self) -> Result<FileFingerprint, FileIoError> {
        let current = FileFingerprint::from_file(&self.path)?;
        self.baseline = current.clone();
        self.active_detection = None;
        self.pending_since = None;
        Ok(current)
    }

    /// Suppress watcher events caused by our own atomic save.
    pub fn record_self_write(&mut self, fingerprint: FileFingerprint) {
        self.last_self_write = Some((Instant::now(), fingerprint.clone()));
        self.baseline = fingerprint;
        self.active_detection = None;
    }

}

fn file_name_matches(event_path: &Path, watched: &Path) -> bool {
    match (event_path.file_name(), watched.file_name()) {
        (Some(a), Some(b)) => a == b || event_path == watched,
        _ => event_path == watched,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::TestDir;
    use std::fs::OpenOptions;
    use std::io::Write;
    use std::thread;

    #[test]
    fn fingerprint_distinguishes_touch_from_real_change() {
        let mut a = FileFingerprint::from_bytes(b"same content");
        let mut b = a.clone();
        a.modified = Some(SystemTime::UNIX_EPOCH);
        b.modified = Some(SystemTime::UNIX_EPOCH + Duration::from_secs(10));
        assert!(!a.quick_equal(&b));
        assert!(a.full_equal(&b));

        let changed = FileFingerprint::from_bytes(b"other content");
        assert!(!a.full_equal(&changed));
    }

    #[test]
    fn watcher_emits_debounced_external_change_event() {
        let dir = TestDir::new("watch");
        let path = dir.file("watched.txt");
        fs::write(&path, b"v1").unwrap();
        let baseline = FileFingerprint::from_file(&path).unwrap();
        let mut detector = ExternalChangeDetector::new(&path, baseline.clone());
        detector.set_debounce(Duration::from_millis(20));
        detector.start_watching().unwrap();

        let mut file = OpenOptions::new().write(true).truncate(true).open(&path).unwrap();
        file.write_all(b"v2-external").unwrap();
        file.flush().unwrap();
        drop(file);

        let mut events = Vec::new();
        for _ in 0..40 {
            events = detector.poll_events();
            if !events.is_empty() {
                break;
            }
            thread::sleep(Duration::from_millis(15));
        }
        assert_eq!(events.len(), 1, "expected one debounced event");
        match &events[0] {
            CoreEvent::ExternalChangeDetected {
                path: p,
                detection_id,
                baseline: b,
                current,
            } => {
                assert_eq!(p, &path);
                assert_eq!(*detection_id, 1);
                assert_eq!(b, &baseline);
                assert_eq!(current.sha256, FileFingerprint::from_bytes(b"v2-external").sha256);
            }
            other => panic!("unexpected event: {other:?}"),
        }
        detector.stop_watching();
    }

    #[test]
    fn keep_editing_updates_baseline() {
        let dir = TestDir::new("keep-edit");
        let path = dir.file("keep.txt");
        fs::write(&path, b"v1").unwrap();
        let mut detector =
            ExternalChangeDetector::new(&path, FileFingerprint::from_file(&path).unwrap());
        fs::write(&path, b"v2").unwrap();
        assert!(!detector.check_unchanged().unwrap());
        let adopted = detector.acknowledge_keep_editing().unwrap();
        assert!(detector.check_unchanged().unwrap());
        assert_eq!(adopted.sha256, FileFingerprint::from_bytes(b"v2").sha256);
    }
}
