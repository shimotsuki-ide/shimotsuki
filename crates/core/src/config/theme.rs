//! Persisted user theme preference (ED-04 sub-2).
//!
//! Only `theme` (`ThemeMode`) and `version` are stored, in
//! `<user config dir>/shimotsuki/theme.json` (or `SHIMOTSUKI_CONFIG_DIR`).
//! No file paths, keys or tokens are ever written. Writes are atomic via a
//! same-directory temporary file + `fs::rename`; reads fall back to
//! `ThemeMode::Light` on any anomaly so startup is never blocked.
//!
//! The JSON codec is hand-written byte-by-byte: `shimotsuki-core` has no
//! external JSON crate and the core-wide isolation tests forbid calling
//! the standard string parser outside the highlight module.

use std::fs::{self, File, OpenOptions};
use std::io::{BufWriter, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::Duration;

use thiserror::Error;

use crate::highlight::theme::ThemeMode;

/// Schema version of `theme.json`.
pub const CONFIG_VERSION: u32 = 1;
/// File name of the persisted theme preference inside the config directory.
pub const CONFIG_FILE_NAME: &str = "theme.json";

/// The minimal persisted theme preference.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ThemeConfig {
    pub theme: ThemeMode,
    pub version: u32,
}

/// Observable failure of reading or writing the theme preference.
#[derive(Debug, Error)]
pub enum ThemeConfigError {
    #[error("cannot resolve user configuration directory")]
    NoConfigDir,
    #[error("configuration directory is inside the source tree: {0}")]
    SourceTreeForbidden(PathBuf),
    #[error("invalid theme configuration at {0}")]
    InvalidConfig(PathBuf),
    #[error("{stage} failed for '{path}': {source}")]
    Io {
        path: PathBuf,
        stage: &'static str,
        #[source]
        source: std::io::Error,
    },
}

impl ThemeConfigError {
    /// Path associated with this failure, for diagnostics and `FileIoError`.
    pub fn path(&self) -> &Path {
        match self {
            Self::NoConfigDir => Path::new(""),
            Self::SourceTreeForbidden(path)
            | Self::InvalidConfig(path)
            | Self::Io { path, .. } => path.as_path(),
        }
    }
}

/// Lexically normalize `.` / `..` without requiring the path to exist.
fn normalize_lexically(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                if matches!(out.components().next_back(), Some(Component::Normal(_))) {
                    out.pop();
                } else {
                    out.push(component);
                }
            }
            other => out.push(other),
        }
    }
    out
}

fn absolute_path(path: &Path) -> PathBuf {
    if path.is_absolute() {
        normalize_lexically(path)
    } else {
        match std::env::current_dir() {
            Ok(cwd) => normalize_lexically(&cwd.join(path)),
            Err(_) => normalize_lexically(path),
        }
    }
}

/// Whether `dir` is the workspace source tree (`shimotsuki/`) or inside it.
fn is_source_tree(dir: &Path) -> bool {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let Ok(root) = fs::canonicalize(root) else {
        return false;
    };
    let candidate = if dir.exists() {
        fs::canonicalize(dir).unwrap_or_else(|_| absolute_path(dir))
    } else {
        absolute_path(dir)
    };
    candidate.starts_with(root)
}

// Test-only thread-local override must be declared before `config_dir()`'s docs.
#[cfg(test)]
thread_local! {
    static CONFIG_DIR_OVERRIDE: std::cell::RefCell<Option<PathBuf>> =
        std::cell::RefCell::new(None);
}

/// Scope `config_dir()` to `dir` on the current test thread, avoiding global
/// environment-variable races with parallel core/frontend tests.
#[cfg(test)]
pub(crate) fn with_config_dir_override<R>(dir: &Path, f: impl FnOnce() -> R) -> R {
    CONFIG_DIR_OVERRIDE.with(|slot| {
        let previous = slot.replace(Some(dir.to_path_buf()));
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(f));
        slot.replace(previous);
        match result {
            Ok(value) => value,
            Err(payload) => std::panic::resume_unwind(payload),
        }
    })
}

/// Resolve the user configuration directory without ever touching the source tree.
///
/// Priority: `SHIMOTSUKI_CONFIG_DIR` > `%APPDATA%\shimotsuki\` (Windows) or
/// `$HOME/.config/shimotsuki/` (Unix).
pub fn config_dir() -> Result<PathBuf, ThemeConfigError> {
    #[cfg(test)]
    if let Some(dir) = CONFIG_DIR_OVERRIDE.with(|slot| slot.borrow().clone()) {
        if is_source_tree(&dir) {
            return Err(ThemeConfigError::SourceTreeForbidden(dir));
        }
        return Ok(dir);
    }
    let dir = if let Some(raw) = std::env::var_os("SHIMOTSUKI_CONFIG_DIR") {
        if raw.is_empty() {
            return Err(ThemeConfigError::NoConfigDir);
        }
        let raw = PathBuf::from(raw);
        if raw.is_absolute() {
            normalize_lexically(&raw)
        } else {
            absolute_path(&raw)
        }
    } else {
        let base = if cfg!(windows) {
            std::env::var_os("APPDATA").map(PathBuf::from)
        } else {
            std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".config"))
        };
        let Some(base) = base else {
            return Err(ThemeConfigError::NoConfigDir);
        };
        absolute_path(&base).join("shimotsuki")
    };
    if is_source_tree(&dir) {
        return Err(ThemeConfigError::SourceTreeForbidden(dir));
    }
    Ok(dir)
}

/// Full path of the theme preference file (`<config_dir>/theme.json`).
pub fn config_path() -> Result<PathBuf, ThemeConfigError> {
    Ok(config_path_in(&config_dir()?))
}

fn config_path_in(dir: &Path) -> PathBuf {
    dir.join(CONFIG_FILE_NAME)
}

fn encode_config(cfg: &ThemeConfig) -> String {
    let theme = match cfg.theme {
        ThemeMode::Light => "Light",
        ThemeMode::Dark => "Dark",
    };
    format!("{{\"theme\":\"{theme}\",\"version\":{}}}\n", cfg.version)
}

/// Minimal strict JSON cursor: no standard-library string parsing, no escapes
/// beyond JSON literals.
struct Cursor<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> Cursor<'a> {
    fn new(input: &'a str) -> Self {
        Self {
            bytes: input.as_bytes(),
            pos: 0,
        }
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn skip_ws(&mut self) {
        while let Some(b) = self.peek() {
            if matches!(b, b' ' | b'\t' | b'\r' | b'\n') {
                self.pos += 1;
            } else {
                break;
            }
        }
    }

    fn eat(&mut self, ch: u8) -> bool {
        if self.peek() == Some(ch) {
            self.pos += 1;
            true
        } else {
            false
        }
    }

    fn hex4(&mut self) -> Option<u32> {
        let mut value = 0u32;
        for _ in 0..4 {
            let b = self.peek()?;
            let digit = match b {
                b'0'..=b'9' => u32::from(b - b'0'),
                b'a'..=b'f' => u32::from(b - b'a' + 10),
                b'A'..=b'F' => u32::from(b - b'A' + 10),
                _ => return None,
            };
            self.pos += 1;
            value = value * 16 + digit;
        }
        Some(value)
    }

    fn decode_string(&mut self) -> Option<String> {
        if !self.eat(b'"') {
            return None;
        }
        let mut out = String::new();
        loop {
            let b = self.peek()?;
            self.pos += 1;
            match b {
                b'"' => return Some(out),
                b'\\' => {
                    let esc = self.peek()?;
                    self.pos += 1;
                    match esc {
                        b'"' => out.push('"'),
                        b'\\' => out.push('\\'),
                        b'/' => out.push('/'),
                        b'b' => out.push('\u{0008}'),
                        b'f' => out.push('\u{000C}'),
                        b'n' => out.push('\n'),
                        b'r' => out.push('\r'),
                        b't' => out.push('\t'),
                        b'u' => {
                            let code = self.hex4()?;
                            // Surrogates and non-scalar values are rejected;
                            // valid config keys/values are ASCII only.
                            out.push(char::from_u32(code)?);
                        }
                        _ => return None,
                    }
                }
                0x00..=0x1F => return None,
                _ => out.push(b as char),
            }
        }
    }

    /// Strict unsigned decimal integer (no sign, no leading zeros).
    fn decode_uint(&mut self) -> Option<u32> {
        let first = self.peek()?;
        if !first.is_ascii_digit() {
            return None;
        }
        if first == b'0' {
            self.pos += 1;
            if matches!(self.peek(), Some(b'0'..=b'9')) {
                return None;
            }
            return Some(0);
        }
        let mut value = 0u32;
        while let Some(b) = self.peek() {
            if !b.is_ascii_digit() {
                break;
            }
            self.pos += 1;
            value = value.checked_mul(10)?.checked_add(u32::from(b - b'0'))?;
        }
        Some(value)
    }
}

/// Strictly decode a `theme.json` document: exactly `theme` and `version`,
/// no duplicate/unknown keys, no trailing content.
fn decode_config(input: &str) -> Option<ThemeConfig> {
    let mut c = Cursor::new(input);
    c.skip_ws();
    if !c.eat(b'{') {
        return None;
    }
    let mut theme: Option<ThemeMode> = None;
    let mut version: Option<u32> = None;
    loop {
        c.skip_ws();
        let key = c.decode_string()?;
        c.skip_ws();
        if !c.eat(b':') {
            return None;
        }
        c.skip_ws();
        match key.as_str() {
            "theme" => {
                if theme.is_some() {
                    return None;
                }
                let value = c.decode_string()?;
                theme = Some(match value.as_str() {
                    "Light" => ThemeMode::Light,
                    "Dark" => ThemeMode::Dark,
                    _ => return None,
                });
            }
            "version" => {
                if version.is_some() {
                    return None;
                }
                version = Some(c.decode_uint()?);
            }
            _ => return None,
        }
        c.skip_ws();
        if c.eat(b',') {
            continue;
        }
        if c.eat(b'}') {
            break;
        }
        return None;
    }
    c.skip_ws();
    if c.pos != c.bytes.len() {
        return None;
    }
    match (theme, version) {
        (Some(theme), Some(version)) if version == CONFIG_VERSION => {
            Some(ThemeConfig { theme, version })
        }
        _ => None,
    }
}

/// Detailed load from an explicit directory (path-parameterized for tests).
pub fn load_theme_config_from(dir: &Path) -> Result<ThemeConfig, ThemeConfigError> {
    if is_source_tree(dir) {
        return Err(ThemeConfigError::SourceTreeForbidden(dir.to_path_buf()));
    }
    let path = config_path_in(dir);
    let text = fs::read_to_string(&path).map_err(|source| ThemeConfigError::Io {
        path: path.clone(),
        stage: "read",
        source,
    })?;
    decode_config(&text).ok_or(ThemeConfigError::InvalidConfig(path))
}

/// Detailed load from the resolved user configuration directory.
pub fn load_theme_config() -> Result<ThemeConfig, ThemeConfigError> {
    load_theme_config_from(&config_dir()?)
}

/// Load the persisted theme mode, falling back to `Light` on any anomaly.
pub fn load_theme_mode() -> ThemeMode {
    load_theme_config()
        .map(|cfg| cfg.theme)
        .unwrap_or(ThemeMode::Light)
}

/// Load from an explicit directory, falling back to `Light` on any anomaly.
pub fn load_theme_mode_from(dir: &Path) -> ThemeMode {
    load_theme_config_from(dir)
        .map(|cfg| cfg.theme)
        .unwrap_or(ThemeMode::Light)
}

static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

/// RAII cleanup of a temporary config file until the atomic rename succeeds.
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

#[cfg(test)]
thread_local! {
    static INJECTED_FAILURE: std::cell::RefCell<Option<&'static str>> =
        std::cell::RefCell::new(None);
}

/// Run `f` with an injected failure stage (`"write"` or `"rename"`), scoped to
/// the current test thread so parallel tests are unaffected.
#[cfg(test)]
pub(crate) fn with_injected_failure<R>(stage: Option<&'static str>, f: impl FnOnce() -> R) -> R {
    INJECTED_FAILURE.with(|slot| {
        let previous = slot.replace(stage);
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(f));
        slot.replace(previous);
        match result {
            Ok(value) => value,
            Err(payload) => std::panic::resume_unwind(payload),
        }
    })
}

fn injected_failure() -> Option<&'static str> {
    #[cfg(test)]
    {
        INJECTED_FAILURE.with(|slot| *slot.borrow())
    }
    #[cfg(not(test))]
    {
        None
    }
}

fn create_temp(target: &Path) -> Result<(File, PathBuf), ThemeConfigError> {
    let pid = std::process::id();
    let stem = target
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or(CONFIG_FILE_NAME);
    for _ in 0..32 {
        let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let path = target.with_file_name(format!(".{stem}.shimotsuki-{pid}-{seq}.tmp"));
        match OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(file) => return Ok((file, path)),
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(source) => {
                return Err(ThemeConfigError::Io {
                    path,
                    stage: "create_temp",
                    source,
                })
            }
        }
    }
    Err(ThemeConfigError::Io {
        path: target.to_path_buf(),
        stage: "create_temp",
        source: std::io::Error::new(
            std::io::ErrorKind::AlreadyExists,
            "exhausted temporary file name attempts",
        ),
    })
}

/// Windows sharing violation (`ERROR_SHARING_VIOLATION`) needs a short retry.
fn is_sharing_violation(err: &std::io::Error) -> bool {
    err.raw_os_error() == Some(32)
}

fn rename_with_retry(temp: &Path, target: &Path) -> Result<(), ThemeConfigError> {
    let mut last_err = None;
    for attempt in 0..3 {
        if injected_failure() == Some("rename") {
            last_err = Some(std::io::Error::from_raw_os_error(32));
            return Err(ThemeConfigError::Io {
                path: target.to_path_buf(),
                stage: "rename",
                source: last_err.expect("injected error"),
            });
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
    Err(ThemeConfigError::Io {
        path: target.to_path_buf(),
        stage: "rename",
        source: last_err.unwrap_or_else(|| {
            std::io::Error::new(std::io::ErrorKind::Other, "rename failed without error")
        }),
    })
}

/// Persist `mode` to the resolved user configuration directory.
pub fn save_theme_mode(mode: ThemeMode) -> Result<(), ThemeConfigError> {
    let dir = config_dir()?;
    save_theme_mode_to(&dir, mode)
}

/// Persist `mode` to an explicit directory via same-directory atomic replace.
pub fn save_theme_mode_to(dir: &Path, mode: ThemeMode) -> Result<(), ThemeConfigError> {
    if is_source_tree(dir) {
        return Err(ThemeConfigError::SourceTreeForbidden(dir.to_path_buf()));
    }
    fs::create_dir_all(dir).map_err(|source| ThemeConfigError::Io {
        path: dir.to_path_buf(),
        stage: "create_dir",
        source,
    })?;
    let target = config_path_in(dir);
    let cfg = ThemeConfig {
        theme: mode,
        version: CONFIG_VERSION,
    };
    let bytes = encode_config(&cfg).into_bytes();
    let (mut file, temp_path) = create_temp(&target)?;
    let mut guard = TempFileGuard::new(temp_path.clone());
    {
        let mut writer = BufWriter::new(&mut file);
        writer
            .write_all(&bytes)
            .map_err(|source| ThemeConfigError::Io {
                path: temp_path.clone(),
                stage: "write",
                source,
            })?;
        if injected_failure() == Some("write") {
            return Err(ThemeConfigError::Io {
                path: temp_path.clone(),
                stage: "write",
                source: std::io::Error::new(
                    std::io::ErrorKind::Other,
                    "injected theme config write failure",
                ),
            });
        }
        writer.flush().map_err(|source| ThemeConfigError::Io {
            path: temp_path.clone(),
            stage: "flush",
            source,
        })?;
    }
    file.sync_all().map_err(|source| ThemeConfigError::Io {
        path: temp_path.clone(),
        stage: "sync",
        source,
    })?;
    drop(file);
    rename_with_retry(&temp_path, &target)?;
    guard.disarm();
    #[cfg(unix)]
    {
        if let Ok(dir_file) = File::open(dir) {
            let _ = dir_file.sync_all();
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::buffer::Document;
    use crate::io::CoreEvent;
    use crate::test_support::TestDir;
    use std::sync::Mutex;

    static ENV_LOCK: Mutex<()> = Mutex::new(());

    #[test]
    fn load_returns_light_when_config_missing_or_corrupt() {
        let dir = TestDir::new("theme-missing");
        assert_eq!(load_theme_mode_from(dir.path.as_path()), ThemeMode::Light);
        assert!(matches!(
            load_theme_config_from(dir.path.as_path()),
            Err(ThemeConfigError::Io { .. })
        ));

        let bad_payloads = [
            "",
            "{not json}",
            "{\"theme\":\"Sepia\",\"version\":1}\n",
            "{\"theme\":\"Dark\",\"version\":2}\n",
            "{\"theme\":\"Dark\",\"version\":\"1\"}\n",
            "{\"theme\":\"Dark\",\"version\":-1}\n",
            "{\"theme\":\"Dark\",\"version\":01}\n",
            "{\"theme\":\"Light\",\"theme\":\"Dark\",\"version\":1}\n",
            "{\"theme\":\"Light\",\"version\":1,\"extra\":true}\n",
            "{\"theme\":\"Light\",\"version\":1} trailing",
            "{\"theme\":\"Light\",\"version\":1,}\n",
            "[]\n",
        ];
        for payload in bad_payloads {
            let case = TestDir::new("theme-bad-case");
            fs::write(case.file(CONFIG_FILE_NAME), payload).unwrap();
            assert_eq!(
                load_theme_mode_from(case.path.as_path()),
                ThemeMode::Light,
                "payload must fall back to Light: {payload:?}"
            );
            assert!(
                matches!(
                    load_theme_config_from(case.path.as_path()),
                    Err(ThemeConfigError::InvalidConfig(_))
                ),
                "corrupt payload must be observable as InvalidConfig: {payload:?}"
            );
        }
    }

    #[test]
    fn save_then_load_round_trips_light_and_dark() {
        let dir = TestDir::new("theme-roundtrip");
        assert_eq!(load_theme_mode_from(dir.path.as_path()), ThemeMode::Light);
        save_theme_mode_to(dir.path.as_path(), ThemeMode::Dark).unwrap();
        assert_eq!(load_theme_mode_from(dir.path.as_path()), ThemeMode::Dark);
        assert_eq!(
            fs::read(dir.file(CONFIG_FILE_NAME)).unwrap(),
            b"{\"theme\":\"Dark\",\"version\":1}\n"
        );
        assert_eq!(dir.tmp_count(), 0);

        save_theme_mode_to(dir.path.as_path(), ThemeMode::Light).unwrap();
        assert_eq!(load_theme_mode_from(dir.path.as_path()), ThemeMode::Light);
        assert_eq!(
            fs::read(dir.file(CONFIG_FILE_NAME)).unwrap(),
            b"{\"theme\":\"Light\",\"version\":1}\n"
        );
        assert_eq!(dir.tmp_count(), 0);

        // Key order, whitespace and escapes are accepted by the strict decoder.
        let cfg = decode_config(" \n{ \"version\" : 1 , \t\"theme\" : \"Dark\" }\r\n").unwrap();
        assert_eq!(
            cfg,
            ThemeConfig {
                theme: ThemeMode::Dark,
                version: CONFIG_VERSION
            }
        );
        assert_eq!(
            decode_config("{\"theme\":\"\\u0044ark\",\"version\":1}").unwrap().theme,
            ThemeMode::Dark
        );
        assert_eq!(
            encode_config(&cfg),
            "{\"theme\":\"Dark\",\"version\":1}\n"
        );
    }

    #[test]
    fn atomic_write_preserves_existing_config_on_failure() {
        let dir = TestDir::new("theme-atomic");
        save_theme_mode_to(dir.path.as_path(), ThemeMode::Dark).unwrap();
        let target = dir.file(CONFIG_FILE_NAME);
        let before = fs::read(&target).unwrap();

        with_injected_failure(Some("write"), || {
            assert!(save_theme_mode_to(dir.path.as_path(), ThemeMode::Light).is_err());
        });
        assert_eq!(fs::read(&target).unwrap(), before);
        assert_eq!(dir.tmp_count(), 0);

        with_injected_failure(Some("rename"), || {
            assert!(save_theme_mode_to(dir.path.as_path(), ThemeMode::Light).is_err());
        });
        assert_eq!(fs::read(&target).unwrap(), before);
        assert_eq!(dir.tmp_count(), 0);

        for mode in [
            ThemeMode::Light,
            ThemeMode::Dark,
            ThemeMode::Light,
            ThemeMode::Dark,
            ThemeMode::Dark,
        ] {
            save_theme_mode_to(dir.path.as_path(), mode).unwrap();
            assert_eq!(load_theme_mode_from(dir.path.as_path()), mode);
        }
        assert_eq!(dir.tmp_count(), 0);
    }

    #[test]
    fn config_dir_respects_env_and_rejects_source_tree() {
        let _guard = ENV_LOCK.lock().unwrap();
        let previous = std::env::var_os("SHIMOTSUKI_CONFIG_DIR");
        let empty = TestDir::new("theme-env");
        std::env::set_var("SHIMOTSUKI_CONFIG_DIR", empty.path.as_path());
        let resolved = config_dir().unwrap();
        assert_eq!(
            fs::canonicalize(resolved).unwrap(),
            fs::canonicalize(empty.path.as_path()).unwrap()
        );
        assert_eq!(load_theme_mode(), ThemeMode::Light);
        // Never write Dark through the global env: parallel core/frontend
        // tests assume Light when no user preference exists.
        assert!(!empty.file(CONFIG_FILE_NAME).exists());

        let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
        let workspace = manifest.join("../..");
        for forbidden in [manifest, workspace.as_path()] {
            std::env::set_var("SHIMOTSUKI_CONFIG_DIR", forbidden);
            assert!(matches!(
                config_dir(),
                Err(ThemeConfigError::SourceTreeForbidden(_))
            ));
            assert!(matches!(
                save_theme_mode(ThemeMode::Light),
                Err(ThemeConfigError::SourceTreeForbidden(_))
            ));
            assert!(!forbidden.join(CONFIG_FILE_NAME).exists());
        }

        match previous {
            Some(value) => std::env::set_var("SHIMOTSUKI_CONFIG_DIR", value),
            None => std::env::remove_var("SHIMOTSUKI_CONFIG_DIR"),
        }
    }

    #[test]
    fn source_tree_is_rejected_by_path_api() {
        let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
        let workspace = manifest.join("../..");
        for forbidden in [manifest, workspace.as_path()] {
            assert!(matches!(
                save_theme_mode_to(forbidden, ThemeMode::Dark),
                Err(ThemeConfigError::SourceTreeForbidden(_))
            ));
            assert!(matches!(
                load_theme_config_from(forbidden),
                Err(ThemeConfigError::SourceTreeForbidden(_))
            ));
            assert!(!forbidden.join(CONFIG_FILE_NAME).exists());
        }
    }

    #[test]
    fn document_startup_uses_persisted_mode() {
        let dir = TestDir::new("theme-startup");
        let source = dir.file("sample.cs");
        fs::write(&source, "class C {}\n").unwrap();
        with_config_dir_override(dir.path.as_path(), || {
            let (doc, events) = Document::open_file(&source).unwrap();
            let expected = load_theme_mode();
            assert_eq!(doc.theme_mode(), expected);
            assert!(matches!(
                events.iter().find(|e| matches!(e, CoreEvent::ThemeChanged { .. })),
                Some(CoreEvent::ThemeChanged { theme, .. }) if *theme == expected
            ));
            save_theme_mode_to(dir.path.as_path(), ThemeMode::Dark).unwrap();
            let (doc, events) = Document::open_file(&source).unwrap();
            assert_eq!(doc.theme_mode(), ThemeMode::Dark);
            assert!(matches!(
                events.iter().find(|e| matches!(e, CoreEvent::ThemeChanged { .. })),
                Some(CoreEvent::ThemeChanged { theme: ThemeMode::Dark, .. })
            ));
        });
    }
}
