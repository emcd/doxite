//! Portable Windows-safe destination namespace validation, verbatim path
//! normalization, and host-enforced directory/file materialization guards.

use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, OpenOptions},
    io::{ErrorKind, Write},
    path::{Component, Path, PathBuf},
};

use crate::error::{DoxiteError, DoxiteResult};

/// Kind of filesystem entry registered in [`NamespacePreflight`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EntryKind {
    /// Directory node (explicit or implicit ancestor).
    Directory,
    /// Regular file node.
    File,
}

/// Result of inspecting whether a parent directory contains an exact child
/// entry versus an unexpected host alias (such as a Windows 8.3 short name or
/// case-folded alias).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExactChildStatus {
    /// No directory entry or aliased lookup exists at the candidate path.
    Absent,
    /// `read_dir(parent)` contains an entry whose exact `file_name()` matches.
    ExactMatch,
    /// A probe found an entry at `parent/name`, but `read_dir(parent)` has no
    /// entry with exact `file_name() == name`.
    Aliased,
}

/// Filesystem primitives used by host-enforced directory/file materialization
/// guards, abstracted so tests can pin volume-specific aliasing behavior
/// (such as Windows 8.3 short names) deterministically on every OS.
pub trait DirHostOps {
    /// Creates a single new directory exclusively (failing with
    /// [`ErrorKind::AlreadyExists`] if any entry or host alias already exists).
    ///
    /// # Errors
    ///
    /// Returns [`std::io::Error`] if creation fails or the directory already
    /// exists.
    fn create_dir(&self, path: &Path) -> std::io::Result<()>;

    /// Lists exact child entry names directly inside `dir`.
    ///
    /// # Errors
    ///
    /// Returns [`std::io::Error`] if `dir` cannot be read.
    fn read_dir_names(&self, dir: &Path) -> std::io::Result<Vec<String>>;

    /// Probes whether `path` resolves to any existing entry via `lstat`.
    ///
    /// # Errors
    ///
    /// Returns [`std::io::Error`] if metadata inspection fails (including
    /// [`ErrorKind::NotFound`] when genuinely absent).
    fn symlink_metadata(&self, path: &Path) -> std::io::Result<HostMeta>;

    /// Recursively removes a verified exact-spelling directory.
    ///
    /// # Errors
    ///
    /// Returns [`std::io::Error`] if removal fails.
    fn remove_dir_all(&self, path: &Path) -> std::io::Result<()>;

    /// Creates a new regular file exclusively (`create_new(true)`) with
    /// `bytes`, failing closed if the file or a host alias already exists.
    ///
    /// # Errors
    ///
    /// Returns [`std::io::Error`] if creation or writing fails.
    fn write_new_file(&self, path: &Path, bytes: &[u8])
    -> std::io::Result<()>;
}

/// Minimal metadata summary returned by [`DirHostOps::symlink_metadata`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HostMeta {
    /// True when the entry is a directory (and not a symlink/reparse link).
    pub is_dir: bool,
    /// True when the entry is a symlink or Windows junction/reparse link.
    pub is_link: bool,
}

/// Default [`DirHostOps`] backed directly by `std::fs`.
#[derive(Clone, Copy, Debug, Default)]
pub struct FsDirHostOps;

impl DirHostOps for FsDirHostOps {
    fn create_dir(&self, path: &Path) -> std::io::Result<()> {
        fs::create_dir(path)
    }

    fn read_dir_names(&self, dir: &Path) -> std::io::Result<Vec<String>> {
        let mut names = Vec::new();
        for entry in fs::read_dir(dir)? {
            let entry = entry?;
            names.push(entry.file_name().to_string_lossy().into_owned());
        }
        Ok(names)
    }

    fn symlink_metadata(&self, path: &Path) -> std::io::Result<HostMeta> {
        let meta = fs::symlink_metadata(path)?;
        let is_link = is_symlink_or_reparse_link(path, &meta);
        Ok(HostMeta {
            is_dir: !is_link && meta.is_dir(),
            is_link,
        })
    }

    fn remove_dir_all(&self, path: &Path) -> std::io::Result<()> {
        fs::remove_dir_all(path)
    }

    fn write_new_file(
        &self,
        path: &Path,
        bytes: &[u8],
    ) -> std::io::Result<()> {
        let mut file =
            OpenOptions::new().write(true).create_new(true).open(path)?;
        file.write_all(bytes)
    }
}

/// Windows `FILE_ATTRIBUTE_REPARSE_POINT` flag (`0x0400`).
pub const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;

/// Reports whether a Windows `dwFileAttributes` bitmask has
/// [`FILE_ATTRIBUTE_REPARSE_POINT`] set.
#[must_use]
pub const fn is_windows_reparse_attribute(file_attributes: u32) -> bool {
    (file_attributes & FILE_ATTRIBUTE_REPARSE_POINT) != 0
}

/// Reports whether `meta` (from `fs::symlink_metadata`) represents a symbolic
/// link or ANY Windows reparse point, regardless of whether `read_link` can
/// decode the reparse tag.
///
/// Used at the live checkpoint boundary so an undecodable Windows reparse
/// point can never become eligible for permission clearance or replacement.
#[must_use]
pub fn is_symlink_or_reparse_point(meta: &fs::Metadata) -> bool {
    if meta.file_type().is_symlink() {
        return true;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if is_windows_reparse_attribute(meta.file_attributes()) {
            return true;
        }
    }
    false
}

/// Reports whether `meta` (from `fs::symlink_metadata(path)`) is a symbolic
/// link or (on Windows) an NTFS junction / mount-point reparse link.
#[must_use]
pub fn is_symlink_or_reparse_link(path: &Path, meta: &fs::Metadata) -> bool {
    if meta.file_type().is_symlink() {
        return true;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if is_windows_reparse_attribute(meta.file_attributes())
            && fs::read_link(path).is_ok()
        {
            return true;
        }
    }
    #[cfg(not(windows))]
    let _ = path;
    false
}

/// Normalizes a Windows verbatim extended-length path (`\\?\C:\...` or
/// `\\?\UNC\server\share\...`) into a standard Win32 path when safe.
///
/// Returns `Some(simplified)` only when `raw` starts with `\\?\`, names a
/// drive-letter or `UNC\server\share` path, has fewer than 260 UTF-16 code
/// units, and contains no `.`, `..`, trailing-space, trailing-dot, or reserved
/// DOS device-name segments.
#[must_use]
pub fn normalize_windows_verbatim_path(raw: &str) -> Option<String> {
    let rest = raw.strip_prefix(r"\\?\")?;
    let (candidate, tail) = if rest.len() >= 4
        && rest.is_char_boundary(4)
        && rest[..4].eq_ignore_ascii_case(r"UNC\")
    {
        let unc_tail = &rest[4..];
        let mut parts = unc_tail.splitn(3, '\\');
        let server = parts.next()?;
        let share = parts.next()?;
        if server.is_empty() || share.is_empty() {
            return None;
        }
        let remainder = parts.next().unwrap_or("");
        (format!(r"\\{unc_tail}"), remainder)
    } else {
        let bytes = rest.as_bytes();
        if bytes.len() < 3
            || !bytes[0].is_ascii_alphabetic()
            || bytes[1] != b':'
            || bytes[2] != b'\\'
        {
            return None;
        }
        (rest.to_string(), &rest[3..])
    };

    if candidate.encode_utf16().count() >= 260 {
        return None;
    }
    if !tail.is_empty() {
        for segment in tail.split('\\') {
            if segment.is_empty()
                || segment == "."
                || segment == ".."
                || segment.ends_with(' ')
                || segment.ends_with('.')
                || is_reserved_dos_device_name(segment)
            {
                return None;
            }
        }
    }
    Some(candidate)
}

/// Applies [`normalize_windows_verbatim_path`] on Windows; no-op elsewhere.
#[must_use]
pub fn normalize_canonical_path(path: PathBuf) -> PathBuf {
    #[cfg(windows)]
    {
        if let Some(raw) = path.to_str()
            && let Some(simplified) = normalize_windows_verbatim_path(raw)
        {
            return PathBuf::from(simplified);
        }
    }
    path
}

/// Reports whether `segment` matches a Win32 reserved DOS device name (bare or
/// with any extension), including Unicode superscript serial/parallel ports
/// `COM¹`–`COM³` and `LPT¹`–`LPT³`.
#[must_use]
pub fn is_reserved_dos_device_name(segment: &str) -> bool {
    let stem = segment
        .split('.')
        .next()
        .unwrap_or(segment)
        .trim_end_matches(' ');
    if stem.len() < 3 {
        return false;
    }
    if stem.eq_ignore_ascii_case("CON")
        || stem.eq_ignore_ascii_case("PRN")
        || stem.eq_ignore_ascii_case("AUX")
        || stem.eq_ignore_ascii_case("NUL")
    {
        return true;
    }
    if stem.len() >= 4
        && stem.is_char_boundary(3)
        && (stem[..3].eq_ignore_ascii_case("COM")
            || stem[..3].eq_ignore_ascii_case("LPT"))
    {
        let mut suffix_chars = stem[3..].chars();
        if let (Some(ch), None) = (suffix_chars.next(), suffix_chars.next()) {
            return matches!(
                ch,
                '1'..='9' | '\u{00B9}' | '\u{00B2}' | '\u{00B3}'
            );
        }
    }
    false
}

/// Validates a single relative path segment against portable Windows-safe
/// naming rules on all operating systems.
///
/// Rejects empty, `.`, `..`, `:`, `< > " | ? *`, `/` or `\`, ASCII control
/// bytes (`0x00..=0x1F`), trailing `.` or `' '` (while permitting leading-dot
/// names like `.nojekyll` and `.buildinfo`), and Win32 reserved DOS device
/// names (`CON`, `PRN`, `AUX`, `NUL`, `COM1`–`COM9`, `COM¹`–`COM³`,
/// `LPT1`–`LPT9`, `LPT¹`–`LPT³`, bare or with any extension).
///
/// # Errors
///
/// Returns a concise human-readable reason string if `segment` is invalid.
pub fn validate_windows_safe_segment(segment: &str) -> Result<(), String> {
    if segment.is_empty() || segment == "." || segment == ".." {
        return Err("empty or traversal path segment rejected".to_string());
    }
    for ch in segment.chars() {
        if ch == ':' {
            return Err(format!(
                "colon in segment '{segment}' rejected (Windows drive prefix \
                 or NTFS alternate data stream)"
            ));
        }
        if matches!(ch, '<' | '>' | '"' | '/' | '\\' | '|' | '?' | '*')
            || (ch as u32) <= 0x1F
        {
            return Err(format!(
                "Win32-forbidden character or control byte in segment \
                 '{segment}' rejected"
            ));
        }
    }
    if segment.ends_with('.') || segment.ends_with(' ') {
        return Err(format!(
            "trailing dot or space in segment '{segment}' rejected"
        ));
    }
    if is_reserved_dos_device_name(segment) {
        return Err(format!(
            "reserved Windows device name '{segment}' rejected"
        ));
    }
    Ok(())
}

/// Validates every `/`-separated segment of a normalized relative path.
///
/// # Errors
///
/// Returns a concise reason string on the first invalid segment.
pub fn validate_windows_safe_relative_path(
    relative: &str,
) -> Result<(), String> {
    if relative.is_empty() {
        return Err("empty relative path rejected".to_string());
    }
    for segment in relative.split('/') {
        validate_windows_safe_segment(segment)?;
    }
    Ok(())
}

/// Joins a validated `/`-separated relative path onto `root`, verifying that
/// every pushed segment parses strictly as [`Component::Normal`].
///
/// # Errors
///
/// Returns a reason string if any segment fails Windows-safe validation or
/// fails to parse as a single [`Component::Normal`].
pub fn join_validated_relative(
    root: &Path,
    relative: &str,
) -> Result<PathBuf, String> {
    let mut path = root.to_path_buf();
    for segment in relative.split('/') {
        validate_windows_safe_segment(segment)?;
        let mut comps = Path::new(segment).components();
        match (comps.next(), comps.next()) {
            (Some(Component::Normal(normal)), None) => path.push(normal),
            _ => {
                return Err(format!(
                    "non-normal path component '{segment}' rejected"
                ));
            },
        }
    }
    Ok(path)
}

#[derive(Debug, Default)]
struct DirSlot {
    exact: BTreeMap<String, EntryKind>,
    by_upper: BTreeMap<String, String>,
    by_lower: BTreeMap<String, String>,
}

/// Pure in-memory ancestor-aware Windows-safe destination namespace preflight.
///
/// Registers every explicit path AND every implicit ancestor directory,
/// rejecting non-ordinary Windows names, file-vs-directory conflicts, duplicate
/// files, and distinct sibling names `a != b` in the same parent directory
/// whenever `a.to_uppercase() == b.to_uppercase()` OR
/// `a.to_lowercase() == b.to_lowercase()`.
#[derive(Debug, Default)]
pub struct NamespacePreflight {
    dirs: BTreeMap<String, DirSlot>,
}

impl NamespacePreflight {
    /// Creates an empty preflight table.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers a relative path (file or directory) and all implicit ancestor
    /// directories.
    ///
    /// # Errors
    ///
    /// Returns a concise collision or invalidity description on the first
    /// violating segment.
    pub fn register(
        &mut self,
        relative: &str,
        kind: EntryKind,
    ) -> Result<(), String> {
        validate_windows_safe_relative_path(relative)?;
        let segments: Vec<&str> = relative.split('/').collect();
        let mut parent = String::new();
        for (idx, segment) in segments.iter().enumerate() {
            let is_last = idx + 1 == segments.len();
            let seg_kind = if is_last { kind } else { EntryKind::Directory };
            self.register_in_parent(&parent, segment, seg_kind)?;
            if !parent.is_empty() {
                parent.push('/');
            }
            parent.push_str(segment);
        }
        Ok(())
    }

    fn register_in_parent(
        &mut self,
        parent: &str,
        segment: &str,
        kind: EntryKind,
    ) -> Result<(), String> {
        let slot = self.dirs.entry(parent.to_string()).or_default();
        let upper = segment.to_uppercase();
        let lower = segment.to_lowercase();

        if let Some(existing) = slot.by_upper.get(&upper)
            && existing != segment
        {
            return Err(format_collision(parent, existing, segment));
        }
        if let Some(existing) = slot.by_lower.get(&lower)
            && existing != segment
        {
            return Err(format_collision(parent, existing, segment));
        }

        if let Some(existing_kind) = slot.exact.get(segment) {
            if *existing_kind != kind {
                let loc = format_child_path(parent, segment);
                return Err(format!(
                    "file-vs-directory collision at '{loc}' rejected"
                ));
            }
            if kind == EntryKind::File {
                let loc = format_child_path(parent, segment);
                return Err(format!(
                    "duplicate file destination '{loc}' rejected"
                ));
            }
            return Ok(());
        }

        slot.exact.insert(segment.to_string(), kind);
        slot.by_upper.insert(upper, segment.to_string());
        slot.by_lower.insert(lower, segment.to_string());
        Ok(())
    }
}

fn format_child_path(parent: &str, segment: &str) -> String {
    if parent.is_empty() {
        segment.to_string()
    } else {
        format!("{parent}/{segment}")
    }
}

fn format_collision(parent: &str, existing: &str, incoming: &str) -> String {
    let a = format_child_path(parent, existing);
    let b = format_child_path(parent, incoming);
    format!("case-equivalent Windows path collision between '{a}' and '{b}'")
}

/// Inspects `parent` via `ops` to distinguish genuine absence, exact-spelling
/// child presence, and an unexpected host alias (such as a Windows 8.3 short
/// name or case-folded entry).
///
/// # Errors
///
/// Returns [`DoxiteError::Io`] on unexpected directory read or metadata errors.
pub fn inspect_exact_child_with(
    ops: &dyn DirHostOps,
    parent: &Path,
    expected_name: &str,
) -> DoxiteResult<ExactChildStatus> {
    let names = match ops.read_dir_names(parent) {
        Ok(names) => names,
        Err(error) if error.kind() == ErrorKind::NotFound => {
            return Ok(ExactChildStatus::Absent);
        },
        Err(source) => {
            return Err(DoxiteError::Io {
                path: parent.to_path_buf(),
                source,
            });
        },
    };
    if names.iter().any(|name| name == expected_name) {
        return Ok(ExactChildStatus::ExactMatch);
    }
    let candidate = parent.join(expected_name);
    match ops.symlink_metadata(&candidate) {
        Ok(_) => Ok(ExactChildStatus::Aliased),
        Err(error) if error.kind() == ErrorKind::NotFound => {
            Ok(ExactChildStatus::Absent)
        },
        Err(source) => Err(DoxiteError::Io {
            path: candidate,
            source,
        }),
    }
}

/// Ensures `parent/name` exists as a verified non-symlink directory, reusing an
/// existing directory only when `read_dir(parent)` confirms its exact spelling.
///
/// Refuses unexpected host aliases and symlinks/junctions fail-closed.
///
/// # Errors
///
/// Returns [`DoxiteError::PublicationSourceInvalidity`] on host alias,
/// symlink/reparse link, or non-directory conflict, or [`DoxiteError::Io`] on
/// filesystem errors.
pub fn ensure_exact_directory_with(
    ops: &dyn DirHostOps,
    parent: &Path,
    name: &str,
) -> DoxiteResult<PathBuf> {
    validate_windows_safe_segment(name).map_err(|reason| {
        DoxiteError::PublicationSourceInvalidity {
            target: name.to_string(),
            reason,
        }
    })?;
    let target = parent.join(name);
    match inspect_exact_child_with(ops, parent, name)? {
        ExactChildStatus::Absent => {
            ops.create_dir(&target).map_err(|source| {
                if source.kind() == ErrorKind::AlreadyExists {
                    DoxiteError::PublicationSourceInvalidity {
                        target: target.display().to_string(),
                        reason: "host directory alias or collision rejected \
                                 during directory creation"
                            .to_string(),
                    }
                } else {
                    DoxiteError::Io {
                        path: target.clone(),
                        source,
                    }
                }
            })?;
            Ok(target)
        },
        ExactChildStatus::ExactMatch => {
            let meta = ops.symlink_metadata(&target).map_err(|source| {
                DoxiteError::Io {
                    path: target.clone(),
                    source,
                }
            })?;
            if meta.is_link {
                return Err(DoxiteError::PublicationSourceInvalidity {
                    target: target.display().to_string(),
                    reason:
                        "symlink or reparse point rejected at destination \
                             directory"
                            .to_string(),
                });
            }
            if !meta.is_dir {
                return Err(DoxiteError::PublicationSourceInvalidity {
                    target: target.display().to_string(),
                    reason: "non-directory at destination directory"
                        .to_string(),
                });
            }
            Ok(target)
        },
        ExactChildStatus::Aliased => {
            Err(DoxiteError::PublicationSourceInvalidity {
                target: target.display().to_string(),
                reason: format!(
                    "unexpected host directory alias for '{name}' rejected \
                     before reuse"
                ),
            })
        },
    }
}

/// Removes an existing directory at `parent/name` only after confirming via
/// `read_dir(parent)` that `name` exists with exact spelling and is not a
/// symlink/reparse point.
///
/// Refuses unexpected host aliases without deleting the aliased target.
///
/// # Errors
///
/// Returns [`DoxiteError::PublicationSourceInvalidity`] on host alias or
/// symlink/reparse target, or [`DoxiteError::Io`] on removal failure.
pub fn remove_exact_directory_with(
    ops: &dyn DirHostOps,
    parent: &Path,
    name: &str,
) -> DoxiteResult<()> {
    validate_windows_safe_segment(name).map_err(|reason| {
        DoxiteError::PublicationSourceInvalidity {
            target: name.to_string(),
            reason,
        }
    })?;
    let target = parent.join(name);
    match inspect_exact_child_with(ops, parent, name)? {
        ExactChildStatus::Absent => Ok(()),
        ExactChildStatus::Aliased => {
            Err(DoxiteError::PublicationSourceInvalidity {
                target: target.display().to_string(),
                reason: format!(
                    "unexpected host directory alias for '{name}' rejected \
                     before removal"
                ),
            })
        },
        ExactChildStatus::ExactMatch => {
            let meta = ops.symlink_metadata(&target).map_err(|source| {
                DoxiteError::Io {
                    path: target.clone(),
                    source,
                }
            })?;
            if meta.is_link {
                return Err(DoxiteError::PublicationSourceInvalidity {
                    target: target.display().to_string(),
                    reason: "symlink or reparse point rejected before removal"
                        .to_string(),
                });
            }
            if !meta.is_dir {
                return Err(DoxiteError::PublicationSourceInvalidity {
                    target: target.display().to_string(),
                    reason: "non-directory rejected before directory removal"
                        .to_string(),
                });
            }
            ops.remove_dir_all(&target)
                .map_err(|source| DoxiteError::Io {
                    path: target,
                    source,
                })
        },
    }
}

/// Tracks exclusively created directories beneath a root so fresh planned
/// directories never merge into unexpected host aliases (such as Windows 8.3
/// short names) even when child filenames differ.
pub struct ExclusiveTreeWriter<'a> {
    root: PathBuf,
    ops: &'a dyn DirHostOps,
    created_dirs: BTreeSet<String>,
}

impl<'a> ExclusiveTreeWriter<'a> {
    /// Creates a new writer rooted at `root`.
    #[must_use]
    pub fn new(root: PathBuf, ops: &'a dyn DirHostOps) -> Self {
        Self {
            root,
            ops,
            created_dirs: BTreeSet::new(),
        }
    }

    /// Creates every uncreated directory segment along `relative_dir`
    /// exclusively with `create_dir`, failing closed if any fresh segment
    /// resolves to an already-existing host directory or alias.
    ///
    /// # Errors
    ///
    /// Returns [`DoxiteError::ArchiveInvalidity`] (when `archive_error` is
    /// true) or [`DoxiteError::PublicationSourceInvalidity`] on invalid
    /// segments or `AlreadyExists` host alias collisions, or [`DoxiteError::Io`]
    /// on other filesystem errors.
    pub fn ensure_fresh_dir(
        &mut self,
        relative_dir: &str,
        archive_error: bool,
    ) -> DoxiteResult<PathBuf> {
        let mut current_rel = String::new();
        let mut current_path = self.root.clone();
        for segment in relative_dir.split('/') {
            validate_windows_safe_segment(segment).map_err(|reason| {
                invalidity_error(archive_error, relative_dir, reason)
            })?;
            if !current_rel.is_empty() {
                current_rel.push('/');
            }
            current_rel.push_str(segment);
            current_path = join_validated_relative(&current_path, segment)
                .map_err(|reason| {
                    invalidity_error(archive_error, &current_rel, reason)
                })?;
            if self.created_dirs.contains(&current_rel) {
                continue;
            }
            if let Err(source) = self.ops.create_dir(&current_path) {
                if source.kind() == ErrorKind::AlreadyExists {
                    return Err(invalidity_error(
                        archive_error,
                        &current_rel,
                        "host directory alias or collision rejected during \
                         exclusive directory creation"
                            .to_string(),
                    ));
                }
                return Err(DoxiteError::Io {
                    path: current_path,
                    source,
                });
            }
            self.created_dirs.insert(current_rel.clone());
        }
        Ok(current_path)
    }

    /// Ensures all ancestor directories of `relative_file` exist exclusively
    /// and writes `bytes` using exclusive file creation (`create_new(true)`).
    ///
    /// # Errors
    ///
    /// Returns [`DoxiteError::ArchiveInvalidity`] or
    /// [`DoxiteError::PublicationSourceInvalidity`] on host alias/collision or
    /// invalid segment, or [`DoxiteError::Io`] on other I/O errors.
    pub fn write_fresh_file(
        &mut self,
        relative_file: &str,
        bytes: &[u8],
        archive_error: bool,
    ) -> DoxiteResult<PathBuf> {
        validate_windows_safe_relative_path(relative_file).map_err(
            |reason| invalidity_error(archive_error, relative_file, reason),
        )?;
        if let Some((parent_rel, _)) = relative_file.rsplit_once('/') {
            self.ensure_fresh_dir(parent_rel, archive_error)?;
        }
        let target = join_validated_relative(&self.root, relative_file)
            .map_err(|reason| {
                invalidity_error(archive_error, relative_file, reason)
            })?;
        if let Err(source) = self.ops.write_new_file(&target, bytes) {
            if source.kind() == ErrorKind::AlreadyExists {
                return Err(invalidity_error(
                    archive_error,
                    relative_file,
                    "host file alias or duplicate file rejected during \
                     exclusive file creation"
                        .to_string(),
                ));
            }
            return Err(DoxiteError::Io {
                path: target,
                source,
            });
        }
        Ok(target)
    }
}

fn invalidity_error(
    archive_error: bool,
    target: &str,
    reason: String,
) -> DoxiteError {
    if archive_error {
        DoxiteError::ArchiveInvalidity {
            target: target.to_string(),
            reason,
        }
    } else {
        DoxiteError::PublicationSourceInvalidity {
            target: target.to_string(),
            reason,
        }
    }
}
