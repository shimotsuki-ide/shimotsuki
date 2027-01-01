//! Workspace root resolution and recursive file enumeration (NAV-01 FP-1).
//!
//! The enumeration is a read-only walk over `std::fs::read_dir` (no `walkdir`
//! dependency): it collects `{relative_path, absolute_path, size}` of every
//! text file below the root, skipping the design-frozen ignore list, the
//! binary extension blacklist and oversized files. It never writes and never
//! follows symlink loops (canonical-directory set + depth limit).
//!
//! Zero-write red line: this file must not contain any write-style file API
//! (the exact needles are pinned in `lib.rs::search_isolation_tests`, which
//! scans this directory, so they must not be spelled out here).
//!
//! Symlink semantics (R2 design freeze): a symbolic link that points to a
//! file — as opposed to a directory — is skipped as a whole class: it never
//! enters the file set, its content is never read and it never reaches the
//! parser (same canonical-treatment source as the directory loop guard; see
//! the special-file branch of `walk` and its pinned unit test).

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

use super::{IndexedFile, SearchError, SkippedStats};

/// Upper bound of indexed files; enumeration stops and sets the truncated
/// flag beyond it.
pub const DEFAULT_MAX_FILES: usize = 50_000;
/// Files larger than this are skipped (not indexed, not parsed). Deliberately
/// independent of the edit-side `LARGE_FILE_THRESHOLD_BYTES` (10 MiB).
pub const DEFAULT_MAX_FILE_BYTES: u64 = 1_048_576;
/// Recursion depth limit; deeper levels are skipped (loop protection second
/// line of defense behind the canonical-directory set).
pub const MAX_SCAN_DEPTH: usize = 64;

/// The design-frozen directory ignore list (exact, case-insensitive match on
/// the directory name). Covers VCS metadata, build outputs, IDE metadata and
/// NuGet packages.
pub const IGNORED_DIRECTORIES: &[&str] = &[
    ".git", ".svn", ".hg", "node_modules", "target", "bin", "obj", "packages", "dist", ".vs",
    ".idea", ".vscode",
];

/// The design-frozen extension blacklist (case-insensitive, without the dot).
/// Files without an extension are kept: their paths still match queries.
pub const SKIPPED_EXTENSIONS: &[&str] = &[
    "exe", "dll", "pdb", "mdf", "ldf", "bin", "so", "dylib", "a", "lib", "png", "jpg", "jpeg",
    "gif", "ico", "bmp", "webp", "mp3", "mp4", "wav", "wmv", "avi", "zip", "7z", "gz", "tar",
    "rar", "ttf", "otf", "woff", "woff2", "eot", "pdf", "doc", "docx", "xls", "xlsx", "ppt",
    "pptx", "dat", "cache",
];

/// The result of one enumeration pass.
pub struct FileEnumeration {
    pub files: Vec<IndexedFile>,
    pub truncated_files: bool,
    pub skipped: SkippedStats,
}

/// Resolve the workspace root from the optional inputs (design-frozen
/// three-level contract):
///
/// 1. an explicit root that exists and is a directory wins;
/// 2. otherwise the parent directory of the opened file, if it exists and is
///    a directory;
/// 3. otherwise `None` (the frontend shows the empty state).
pub fn resolve_root(explicit_root: Option<&Path>, opened_file: Option<&Path>) -> Option<PathBuf> {
    if let Some(root) = explicit_root {
        return if root.is_dir() { Some(root.to_path_buf()) } else { None };
    }
    let opened = opened_file?;
    let parent = opened.parent()?;
    if parent.is_dir() {
        Some(parent.to_path_buf())
    } else {
        None
    }
}

fn is_ignored_directory(name: &str) -> bool {
    let lowered = name.to_lowercase();
    IGNORED_DIRECTORIES.iter().any(|ignored| *ignored == lowered)
}

fn is_skipped_extension(name: &str) -> bool {
    let (_, extension) = match name.rsplit_once('.') {
        Some(pair) => pair,
        // No extension at all (dot files included): keep the file.
        None => return false,
    };
    let lowered = extension.to_lowercase();
    SKIPPED_EXTENSIONS.iter().any(|skipped| *skipped == lowered)
}

/// The `/`-normalised relative path shape every consumer (fuzzy, display,
/// protocol) sees. UTF-8 lossy on non-Unicode names; never contains a `\`.
fn normalise_relative(directory_relative: &str, file_name: &str) -> String {
    if directory_relative.is_empty() {
        file_name.to_string()
    } else {
        format!("{directory_relative}/{file_name}")
    }
}

fn walk(
    directory: &Path,
    relative: &str,
    depth: usize,
    seen_directories: &mut HashSet<PathBuf>,
    limits: &Limits,
    state: &mut FileEnumeration,
) {
    if state.files.len() >= limits.max_files {
        state.truncated_files = true;
        return;
    }
    if depth > MAX_SCAN_DEPTH {
        return;
    }
    let Ok(entries) = fs::read_dir(directory) else {
        state.skipped.unreadable += 1;
        return;
    };
    for entry in entries.flatten() {
        if state.files.len() >= limits.max_files {
            state.truncated_files = true;
            return;
        }
        let path = entry.path();
        let Ok(file_type) = entry.file_type() else {
            state.skipped.unreadable += 1;
            continue;
        };
        let name = entry.file_name().to_string_lossy().into_owned();
        if file_type.is_dir() {
            if is_ignored_directory(&name) {
                continue;
            }
            // Loop protection: canonicalise the directory and skip it when it
            // was already visited (Windows junctions and Unix symlinks).
            let canonical = match fs::canonicalize(&path) {
                Ok(canonical) => canonical,
                Err(_) => {
                    state.skipped.unreadable += 1;
                    continue;
                }
            };
            if !seen_directories.insert(canonical) {
                continue;
            }
            let child_relative = normalise_relative(relative, &name);
            walk(
                &path,
                &child_relative,
                depth + 1,
                seen_directories,
                limits,
                state,
            );
            continue;
        }
        if !file_type.is_file() {
            // Symlinks to files and other specials are not indexed.
            continue;
        }
        if is_skipped_extension(&name) {
            continue;
        }
        let size_bytes = match entry.metadata() {
            Ok(metadata) => metadata.len(),
            Err(_) => {
                state.skipped.unreadable += 1;
                continue;
            }
        };
        if size_bytes > limits.max_file_bytes {
            continue;
        }
        state.files.push(IndexedFile {
            relative_path: normalise_relative(relative, &name),
            absolute_path: path,
            size_bytes,
        });
    }
}

/// The tunable limits of one enumeration (tests inject small values).
#[derive(Clone, Copy)]
struct Limits {
    max_files: usize,
    max_file_bytes: u64,
}

/// Enumerate the text files below `root` (read-only, zero writes).
///
/// `SearchError` is only returned for an invalid root; every per-file failure
/// is counted best-effort in `SkippedStats` and never aborts the walk.
pub fn enumerate_files(
    root: &Path,
    max_files: usize,
    max_file_bytes: u64,
) -> Result<FileEnumeration, SearchError> {
    if !root.is_dir() {
        return Err(SearchError::invalid_root(root));
    }
    let mut state = FileEnumeration {
        files: Vec::new(),
        truncated_files: false,
        skipped: SkippedStats::default(),
    };
    let limits = Limits {
        max_files,
        max_file_bytes,
    };
    let mut seen_directories = HashSet::new();
    if let Ok(canonical) = fs::canonicalize(root) {
        seen_directories.insert(canonical);
    }
    walk(root, "", 0, &mut seen_directories, &limits, &mut state);
    state.files.sort_by(|a, b| a.relative_path.cmp(&b.relative_path));
    Ok(state)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::TestDir;

    /// One ignored directory with one file inside, per entry of the list.
    const ALL_IGNORED: &[&str] = &[
        ".git", ".svn", ".hg", "node_modules", "target", "bin", "obj", "packages", "dist", ".vs",
        ".idea", ".vscode",
    ];

    #[test]
    fn every_ignored_directory_is_filtered_case_insensitively() {
        for name in ALL_IGNORED {
            assert!(is_ignored_directory(name), "{name} must be ignored");
            assert!(is_ignored_directory(&name.to_uppercase()), "{name} upper must be ignored");
        }
        assert!(!is_ignored_directory("src"));
        assert!(!is_ignored_directory("targetx"));
    }

    #[test]
    fn ignored_directories_disappear_from_the_enumeration() {
        let dir = TestDir::new("nav01-ignored");
        for name in ALL_IGNORED {
            let path = dir.path.join(name);
            crate::test_support::write_file(&path.join("inner.txt"), "x");
        }
        crate::test_support::write_file(&dir.path.join("keep.txt"), "keep");
        let result = enumerate_files(&dir.path, DEFAULT_MAX_FILES, DEFAULT_MAX_FILE_BYTES)
            .expect("valid root");
        assert_eq!(result.files.len(), 1);
        assert_eq!(result.files[0].relative_path, "keep.txt");
        assert!(!result.truncated_files);
    }

    #[test]
    fn file_limit_truncates_and_sets_the_flag() {
        let dir = TestDir::new("nav01-limit");
        for index in 0..10 {
            crate::test_support::write_file(
                &dir.path.join(format!("file{index:02}.txt")),
                "x",
            );
        }
        let result =
            enumerate_files(&dir.path, 4, DEFAULT_MAX_FILE_BYTES).expect("valid root");
        assert_eq!(result.files.len(), 4);
        assert!(result.truncated_files);
    }

    #[test]
    fn exact_fit_of_the_limit_does_not_truncate() {
        let dir = TestDir::new("nav01-exact");
        for index in 0..4 {
            crate::test_support::write_file(
                &dir.path.join(format!("file{index}.txt")),
                "x",
            );
        }
        let result = enumerate_files(&dir.path, 4, DEFAULT_MAX_FILE_BYTES).expect("valid root");
        assert_eq!(result.files.len(), 4);
        assert!(!result.truncated_files);
    }

    #[test]
    fn blacklisted_extensions_are_skipped_and_extensionless_files_are_kept() {
        let dir = TestDir::new("nav01-ext");
        for name in ["app.exe", "lib.dll", "core.pdb", "logo.png", "sound.mp3", "data.bin"] {
            crate::test_support::write_file(&dir.path.join(name), "x");
        }
        crate::test_support::write_file(&dir.path.join("keep.txt"), "x");
        crate::test_support::write_file(&dir.path.join("keep.UPPER.TXT"), "x");
        crate::test_support::write_file(&dir.path.join("noextension"), "x");
        crate::test_support::write_file(&dir.path.join(".gitignore"), "x");
        let result = enumerate_files(&dir.path, DEFAULT_MAX_FILES, DEFAULT_MAX_FILE_BYTES)
            .expect("valid root");
        let paths: Vec<&str> = result
            .files
            .iter()
            .map(|file| file.relative_path.as_str())
            .collect();
        assert_eq!(paths, vec![".gitignore", "keep.UPPER.TXT", "keep.txt", "noextension"]);
    }

    #[test]
    fn oversized_files_are_skipped() {
        let dir = TestDir::new("nav01-size");
        crate::test_support::write_file(&dir.path.join("small.txt"), "abc");
        crate::test_support::write_file(&dir.path.join("big.txt"), "abcdefgh");
        let result = enumerate_files(&dir.path, DEFAULT_MAX_FILES, 4).expect("valid root");
        assert_eq!(result.files.len(), 1);
        assert_eq!(result.files[0].relative_path, "small.txt");
    }

    #[test]
    fn relative_paths_are_slash_normalised_and_sorted() {
        let dir = TestDir::new("nav01-rel");
        crate::test_support::write_file(&dir.path.join("b").join("z.txt"), "x");
        crate::test_support::write_file(&dir.path.join("a.txt"), "x");
        let result = enumerate_files(&dir.path, DEFAULT_MAX_FILES, DEFAULT_MAX_FILE_BYTES)
            .expect("valid root");
        let paths: Vec<&str> = result
            .files
            .iter()
            .map(|file| file.relative_path.as_str())
            .collect();
        assert_eq!(paths, vec!["a.txt", "b/z.txt"]);
        for file in &result.files {
            assert!(!file.relative_path.contains('\\'));
            assert!(file.absolute_path.is_absolute());
        }
    }

    #[test]
    fn an_invalid_root_is_an_error() {
        let missing = std::env::temp_dir().join("shimotsuki-nav01-missing-root");
        assert!(enumerate_files(&missing, DEFAULT_MAX_FILES, DEFAULT_MAX_FILE_BYTES).is_err());
        let file = TestDir::new("nav01-fileroot");
        crate::test_support::write_file(&file.path.join("plain.txt"), "x");
        assert!(enumerate_files(&file.path.join("plain.txt"), DEFAULT_MAX_FILES, DEFAULT_MAX_FILE_BYTES).is_err());
    }

    #[test]
    fn symlinks_to_files_are_never_indexed() {
        // R2 design freeze: a symlink that points to a file (not a directory)
        // is skipped as a whole class — it never enters the file set and its
        // content is never read. Creating a symlink on Windows needs a
        // developer-mode/admin right; when the platform does not grant it the
        // environment cannot express the scenario and the check is skipped.
        let dir = TestDir::new("nav01-symlink");
        crate::test_support::write_file(&dir.path.join("target.txt"), "real content");
        #[cfg(windows)]
        let created = std::os::windows::fs::symlink_file(
            &dir.path.join("target.txt"),
            &dir.path.join("link.txt"),
        )
        .is_ok();
        #[cfg(not(windows))]
        let created = std::os::unix::fs::symlink("target.txt", &dir.path.join("link.txt"))
            .is_ok();
        if !created {
            // The symlink could not be created (no privilege); nothing is
            // verified rather than a false pass — the enumeration of the
            // plain file is asserted anyway.
            let result =
                enumerate_files(&dir.path, DEFAULT_MAX_FILES, DEFAULT_MAX_FILE_BYTES)
                    .expect("valid root");
            assert_eq!(result.files.len(), 1);
            return;
        }
        let result = enumerate_files(&dir.path, DEFAULT_MAX_FILES, DEFAULT_MAX_FILE_BYTES)
            .expect("valid root");
        let paths: Vec<&str> = result
            .files
            .iter()
            .map(|file| file.relative_path.as_str())
            .collect();
        assert_eq!(
            paths,
            vec!["target.txt"],
            "a file symlink must not enter the file set"
        );
    }

    #[test]
    fn resolve_root_follows_the_three_level_contract() {
        let dir = TestDir::new("nav01-root");
        let opened = dir.path.join("doc.txt");
        crate::test_support::write_file(&opened, "x");
        // Level 1: an explicit, valid root wins over the opened file.
        assert_eq!(
            resolve_root(Some(&dir.path), Some(&opened)).as_deref(),
            Some(dir.path.as_path())
        );
        // Level 1 invalid: explicit root that does not exist or is a file.
        assert_eq!(resolve_root(Some(&opened), Some(&opened)), None);
        let missing = std::env::temp_dir().join("shimotsuki-nav01-missing-root");
        assert_eq!(resolve_root(Some(&missing), Some(&opened)), None);
        // Level 2: the parent of the opened file.
        assert_eq!(
            resolve_root(None, Some(&opened)).as_deref(),
            Some(dir.path.as_path())
        );
        // Level 3: nothing to resolve.
        assert_eq!(resolve_root(None, None), None);
    }
}
